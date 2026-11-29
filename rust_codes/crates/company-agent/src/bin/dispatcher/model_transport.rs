//! Private HTTP transport for the v31 compatibility executor. Credentials and upstream origin
//! originate in the trusted WebUI model factory, never in the model's tools or conversation.
use anyhow::{ensure, Context, Result};
use reqwest::{header, Client, Url};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool,
};
use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::{Mutex, OnceCell, Semaphore},
    task::JoinHandle,
    time::timeout,
};
use uuid::Uuid;
use zeroize::Zeroizing;

const BODY_CAP: usize = 64 * 1024 * 1024;
const META_CAP: usize = 64 * 1024;
pub struct Transport {
    _directory: TempDir,
    pub path: PathBuf,
    pub token: String,
    task: JoinHandle<()>,
}
impl Drop for Transport {
    fn drop(&mut self) {
        self.task.abort();
    }
}
struct Upstream {
    url: Url,
    bearer: Zeroizing<String>,
}
struct State {
    token: String,
    model_slots: Option<Arc<Semaphore>>,
    upstream: OnceCell<Upstream>,
    pool: PgPool,
    users: Option<PgPool>,
    eip: OnceCell<company_netask::AccountStore>,
    analysis_clients: Vec<String>,
    clients: Mutex<HashMap<(u64, u64), Client>>,
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Header {
    Configure {
        token: String,
        base: String,
        key: String,
    },
    Request {
        token: String,
        owner: String,
        subject: String,
        job: String,
        url: String,
        headers: Vec<(String, String)>,
        read_ms: u64,
        connect_ms: u64,
    },
}

fn endpoint(base: &str) -> Result<Url> {
    let mut url = Url::parse(base)?;
    ensure!(
        url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && (url.scheme() == "https"
                || url.scheme() == "http"
                    && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))),
        "invalid upstream"
    );
    url.set_path(&format!(
        "{}/chat/completions",
        url.path().trim_end_matches('/')
    ));
    Ok(url)
}
impl Transport {
    pub async fn bind(opts: PgConnectOptions, model_slots: Option<Arc<Semaphore>>) -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("company-agent-model-")
            .tempdir()?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))?;
        std::fs::write(
            directory.path().join("model_transport.py"),
            include_bytes!("model_transport.py"),
        )?;
        std::fs::write(
            directory.path().join("role_handoff.py"),
            include_bytes!("role_handoff.py"),
        )?;
        std::fs::write(
            directory.path().join("text_history.sql"),
            include_bytes!("../../runtime/text_history.sql"),
        )?;
        let path = directory.path().join("transport.sock");
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        let token = Uuid::new_v4().simple().to_string();
        let users = std::env::var("DATABASE_URL")
            .ok()
            .filter(|s| s.starts_with("postgres://") || s.starts_with("postgresql://"))
            .map(|dsn| -> Result<PgPool> {
                let opts = dsn
                    .parse::<PgConnectOptions>()?
                    .options([("search_path", "public"), ("statement_timeout", "5000")]);
                Ok(PgPoolOptions::new()
                    .max_connections(8)
                    .connect_lazy_with(opts))
            })
            .transpose()?;
        let state = Arc::new(State {
            model_slots,
            token: token.clone(),
            users,
            eip: OnceCell::new(),
            analysis_clients: {
                let on = |key| {
                    std::env::var(key)
                        .is_ok_and(|v| ["true", "1"].contains(&v.to_lowercase().as_str()))
                };
                if on("COMPANY_MCP_ENABLED") && on("COMPANY_MCP_EIP_TRANSPORT_ACKNOWLEDGED") {
                    std::env::var("COMPANY_MCP_CLIENTS")
                        .unwrap_or_default()
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect()
                } else {
                    Vec::new()
                }
            },
            upstream: OnceCell::new(),
            pool: PgPoolOptions::new()
                .max_connections(8)
                .connect_lazy_with(opts),
            clients: Mutex::new(HashMap::new()),
        });
        let task = tokio::spawn(async move {
            let slots = Arc::new(Semaphore::new(64));
            let mut running = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    result=listener.accept()=>{let Ok((mut socket,_))=result else{break};
                        let Ok(permit)=slots.clone().try_acquire_owned() else{continue};
                        let state=state.clone();
                        running.spawn(async move{
                            let _permit=permit;
                            if handle(&state,&mut socket).await.is_err(){
                                let _=send(&mut socket,&json!({"error":"invalid_request"}),&[]).await;
                            }
                        });
                    },
                    Some(_)=running.join_next(), if !running.is_empty()=>{}
                }
            }
        });
        Ok(Self {
            _directory: directory,
            path,
            token,
            task,
        })
    }
}
async fn frame(s: &mut UnixStream, limit: usize) -> Result<Vec<u8>> {
    let n = s.read_u32().await? as usize;
    ensure!(n <= limit, "frame too large");
    let mut bytes = vec![0; n];
    s.read_exact(&mut bytes).await?;
    Ok(bytes)
}
async fn send(s: &mut UnixStream, head: &Value, body: &[u8]) -> Result<()> {
    let meta = serde_json::to_vec(head)?;
    ensure!(
        meta.len() <= META_CAP && body.len() <= BODY_CAP,
        "oversized response"
    );
    s.write_u32(meta.len() as u32).await?;
    s.write_all(&meta).await?;
    s.write_u32(body.len() as u32).await?;
    s.write_all(body).await?;
    Ok(())
}
async fn handle(st: &State, s: &mut UnixStream) -> Result<()> {
    let header: Header =
        serde_json::from_slice(&timeout(Duration::from_secs(30), frame(s, META_CAP)).await??)?;
    let token = match &header {
        Header::Configure { token, .. } | Header::Request { token, .. } => token,
    };
    ensure!(
        bool::from(subtle::ConstantTimeEq::ct_eq(
            token.as_bytes(),
            st.token.as_bytes()
        )),
        "unauthorized"
    );
    let (owner, subject, job, url, headers, read_ms, connect_ms) = match header {
        Header::Configure { base, key, .. } => {
            let url = endpoint(&base)?;
            ensure!(
                !key.is_empty() && !key.chars().any(char::is_whitespace),
                "invalid credential"
            );
            let bearer = Zeroizing::new(format!("Bearer {key}"));
            let current = st
                .upstream
                .get_or_init(|| async {
                    Upstream {
                        url: url.clone(),
                        bearer: bearer.clone(),
                    }
                })
                .await;
            ensure!(
                url == current.url && current.bearer == bearer,
                "upstream configuration changed"
            );
            return send(s, &json!({"configured":true}), &[]).await;
        }
        Header::Request {
            owner,
            subject,
            job,
            url,
            headers,
            read_ms,
            connect_ms,
            ..
        } => (owner, subject, job, url, headers, read_ms, connect_ms),
    };
    let upstream = st.upstream.get().context("unconfigured upstream")?;
    ensure!(
        Url::parse(&url)? == upstream.url
            && Uuid::parse_str(&job).is_ok()
            && headers.len() <= 64
            && (1..=3_600_000).contains(&read_ms)
            && (1..=3_600_000).contains(&connect_ms),
        "invalid transport scope"
    );
    let body = timeout(Duration::from_secs(30), frame(s, BODY_CAP)).await??;
    let mut outbound = header::HeaderMap::new();
    for (k, v) in headers {
        let k = header::HeaderName::from_bytes(k.as_bytes())?;
        match k.as_str() {
            "host" | "content-length" | "transfer-encoding" | "connection" | "keep-alive"
            | "te" | "trailer" | "upgrade" => continue,
            "cookie"
            | "proxy-authorization"
            | "forwarded"
            | "x-forwarded-host"
            | "x-forwarded-for" => anyhow::bail!("unexpected model header"),
            _ => {}
        }
        outbound.append(k, header::HeaderValue::from_str(&v)?);
    }
    ensure!(
        outbound.get_all(header::AUTHORIZATION).iter().count() == 1
            && outbound
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                == Some(upstream.bearer.as_str()),
        "different credential"
    );
    let wire: Value = serde_json::from_slice(&body)?;
    ensure!(
        wire["user"] == subject
            && wire["model"].as_str().is_some_and(|v| !v.is_empty())
            && wire["messages"].is_array()
            && wire["stream"] == false
            && wire["num_retries"] == 0
            && wire["max_fallbacks"] == 0
            && wire["fallbacks"].as_array().is_some_and(Vec::is_empty)
            && wire.pointer("/metadata/spend_logs_metadata/ai_usage_source")
                == Some(&json!("company_agent")),
        "invalid billing or retry contract"
    );
    drop(wire);
    let exchange = async {
        let _permit = match &st.model_slots {
            Some(slots) => Some(slots.acquire().await?),
            None => None,
        };
        let kind: Option<String> = sqlx::query_scalar("SELECT w.kind FROM web_jobs w JOIN jobs j ON j.id=w.engine_job AND j.owner=w.owner JOIN model_attempts m ON m.job=j.id
            WHERE w.id=$1 AND w.owner=$2 AND w.subject=$3 AND w.status='running' AND w.kind IN ('company','mcp_analysis') AND NOT w.cancel_requested AND m.attempts>0")
            .bind(&job).bind(&owner).bind(&subject).fetch_optional(&st.pool).await?;
        let kind = kind.context("inactive job")?;
        if kind == "mcp_analysis" {
            let generation: Option<String> =
                sqlx::query_scalar(include_str!("mcp_model_scope.sql"))
                    .bind(&job)
                    .bind(&owner)
                    .bind(&subject)
                    .bind(&st.analysis_clients)
                    .fetch_optional(&st.pool)
                    .await?;
            let generation = generation
                .filter(|s| !s.is_empty())
                .context("unconfirmed MCP model request")?;
            let bindings = st
                .eip
                .get_or_try_init(company_netask::AccountStore::from_env)
                .await?;
            ensure!(
                bindings.has_generation(&owner, &generation).await?,
                "changed MCP binding"
            );
        }
        super::billing_identity::active(
            st.users
                .as_ref()
                .context("PostgreSQL WebUI identity unavailable")?,
            &owner,
            &subject,
        )
        .await?;
        let mut cache = st.clients.lock().await;
        let k = (read_ms, connect_ms);
        let client = if let Some(c) = cache.get(&k) {
            c.clone()
        } else {
            let c = Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .no_gzip()
                .no_brotli()
                .no_deflate()
                .no_zstd()
                .read_timeout(Duration::from_millis(read_ms))
                .connect_timeout(Duration::from_millis(connect_ms))
                .build()?;
            if cache.len() >= 128 {
                cache.clear();
            }
            cache.insert(k, c.clone());
            c
        };
        drop(cache);
        let mut response = match client
            .post(upstream.url.clone())
            .headers(outbound)
            .body(body)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => return Ok((transport_error(&e), Vec::new())),
        };
        let status = response.status().as_u16();
        let headers: Vec<_> = response
            .headers()
            .iter()
            .filter_map(|(k, v)| {
                if matches!(
                    k.as_str(),
                    "content-length"
                        | "transfer-encoding"
                        | "connection"
                        | "keep-alive"
                        | "trailer"
                ) {
                    return None;
                }
                Some((k.as_str().to_string(), v.to_str().ok()?.to_string()))
            })
            .collect();
        let mut payload = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if payload.len() + chunk.len() <= BODY_CAP => {
                    payload.extend_from_slice(&chunk)
                }
                Ok(Some(_)) => return Ok((json!({"error":"read"}), Vec::new())),
                Ok(None) => break,
                Err(e) => return Ok((transport_error(&e), Vec::new())),
            }
        }
        Ok::<_, anyhow::Error>((json!({"status":status,"headers":headers}), payload))
    };
    // Closing the caller's Unix stream cancels the remote future during connect, send or read.
    let (meta, body) = tokio::select! {r=exchange=>r?,_=s.read_u8()=>return Ok(())};
    send(s, &meta, &body).await
}
fn transport_error(e: &reqwest::Error) -> Value {
    json!({"error":if e.is_timeout(){"timeout"}else if e.is_connect(){"connect"}else{"read"}})
}

#[cfg(test)]
#[path = "mcp_model_scope_test.rs"]
mod mcp_tests;

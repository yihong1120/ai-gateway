//! Owned background-job queries and cancellation against the shared Agent PostgreSQL queue.
mod workbench;
use anyhow::{Context, Result};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use document_workflow::catalog::OutputCatalog;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{env, net::SocketAddr, str::FromStr, time::Duration};

#[derive(Clone)]
struct App {
    workbench: workbench::Settings,
    db: PgPool,
    catalog: Option<OutputCatalog>,
    http: Client,
    webui: Url,
    origin: String,
}
struct Failure(StatusCode, &'static str);
type Api<T> = std::result::Result<T, Failure>;
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail":self.1}))).into_response()
    }
}
const DB: Failure = Failure(StatusCode::SERVICE_UNAVAILABLE, "暫時無法讀取工作佇列。");
const AUTH: Failure = Failure(StatusCode::UNAUTHORIZED, "請先登入公司工作助理。");
const HOST: Failure = Failure(
    StatusCode::SERVICE_UNAVAILABLE,
    "暫時無法確認工作助理權限。",
);
const MISSING: Failure = Failure(StatusCode::NOT_FOUND, "工作或成果不存在或沒有權限。");

impl App {
    async fn host_json(&self, headers: &HeaderMap, path: &str, max: usize) -> Api<Value> {
        let mut request = self.http.get(self.webui.join(path).map_err(|_| HOST)?);
        for key in [header::AUTHORIZATION, header::COOKIE] {
            if headers.get_all(&key).iter().count() > 1 {
                return Err(AUTH);
            }
            if let Some(value) = headers.get(&key) {
                request = request.header(key, value);
            }
        }
        let mut res = request.send().await.map_err(|_| HOST)?;
        if matches!(res.status().as_u16(), 401 | 403) {
            return Err(AUTH);
        }
        if !res.status().is_success() {
            return Err(HOST);
        }
        let mut buf = vec![];
        while let Some(chunk) = res.chunk().await.map_err(|_| HOST)? {
            if buf.len() + chunk.len() > max {
                return Err(HOST);
            }
            buf.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&buf).map_err(|_| HOST)
    }
    async fn owner(&self, headers: &HeaderMap) -> Api<String> {
        self.verified_owner(headers, false).await
    }
    async fn verified_owner(&self, headers: &HeaderMap, admin: bool) -> Api<String> {
        if !headers.contains_key(header::AUTHORIZATION) && !headers.contains_key(header::COOKIE) {
            return Err(AUTH);
        }
        let user = self
            .host_json(headers, "/api/v1/auths/", 512 * 1024)
            .await?;
        if !matches!(user["role"].as_str(), Some("admin" | "user")) {
            return Err(AUTH);
        }
        if admin && user["role"] != "admin" {
            return Err(Failure(StatusCode::FORBIDDEN, "需要管理員權限。"));
        }
        Ok(user["id"]
            .as_str()
            .filter(|s| s.trim() == *s && !s.is_empty() && s.len() <= 255)
            .ok_or(AUTH)?
            .to_owned())
    }

    async fn jobs(&self, owner: &str, key: Option<&str>, headers: &HeaderMap) -> Api<Vec<Value>> {
        let mut jobs = company_agent::queue_view::jobs(&self.db, owner, key)
            .await
            .map_err(|e| match e {
                company_agent::queue_view::ViewError::Missing => MISSING,
                company_agent::queue_view::ViewError::Unavailable => DB,
            })?;
        let ids: Vec<_> = jobs
            .iter()
            .filter(|j| j["kind"] == "document")
            .filter_map(|j| j["id"].as_str().map(str::to_owned))
            .collect();
        if !ids.is_empty() {
            if let Some(catalog) = &self.catalog {
                let mut files = catalog.files_for_jobs(owner, &ids).await.map_err(|_| DB)?;
                for job in jobs.iter_mut().filter(|j| j["kind"] == "document") {
                    let receipts = files
                        .remove(job["id"].as_str().ok_or(DB)?)
                        .unwrap_or_default();
                    company_agent::queue_view::merge_document_files(job, &receipts)
                        .map_err(|_| DB)?;
                }
                return Ok(jobs);
            }
            // Document deletion/recovery uses the separate EIP store and its owner's private catalog.
            // Ask the existing resource authority under the same session instead of publishing stale local receipts.
            let docs = self
                .host_json(headers, "/agents/jobs", 16 * 1024 * 1024)
                .await?;
            let docs = docs["jobs"].as_array().ok_or(HOST)?;
            for job in jobs.iter_mut().filter(|j| j["kind"] == "document") {
                if let Some(current) = docs
                    .iter()
                    .find(|j| j["kind"] == "document" && j["id"] == job["id"])
                {
                    *job = current.clone();
                } else if let Some(id) = key {
                    let path =
                        format!("/agents/jobs/{}", utf8_percent_encode(id, NON_ALPHANUMERIC));
                    let current = self.host_json(headers, &path, 4 * 1024 * 1024).await?;
                    if current["id"] != job["id"] || current["kind"] != "document" {
                        return Err(MISSING);
                    }
                    *job = current;
                } else {
                    return Err(HOST);
                }
            }
        }
        Ok(jobs)
    }
}

async fn list(State(s): State<App>, headers: HeaderMap) -> Api<Json<Value>> {
    let owner = s.owner(&headers).await?;
    Ok(Json(json!({"jobs":s.jobs(&owner,None,&headers).await?})))
}
async fn detail(
    State(s): State<App>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Api<Json<Value>> {
    let owner = s.owner(&headers).await?;
    Ok(Json(
        s.jobs(&owner, Some(&key), &headers)
            .await?
            .pop()
            .ok_or(MISSING)?,
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cancel {}
async fn cancel(
    State(s): State<App>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Api<Json<Value>> {
    let owner = s.owner(&headers).await?;
    workbench::action(&s, &headers)?;
    serde_json::from_slice::<Cancel>(&body)
        .map_err(|_| Failure(StatusCode::BAD_REQUEST, "取消工作不接受其他參數。"))?;
    sqlx::query("UPDATE web_jobs SET cancel_requested=TRUE,status=CASE WHEN status='queued' THEN 'cancelled' ELSE status END,progress=CASE WHEN status='queued' THEN '已取消' ELSE '正在取消；已產生的成果保留' END WHERE owner=$1 AND id=$2 AND status IN ('queued','running')")
        .bind(&owner).bind(&key).execute(&s.db).await.map_err(|_|DB)?;
    Ok(Json(
        s.jobs(&owner, Some(&key), &headers)
            .await?
            .pop()
            .ok_or(MISSING)?,
    ))
}
// Called on loopback after the stock host has accepted the signed-in user's explicit chat stop.
async fn stop_chat(
    State(s): State<App>,
    Path(chat): Path<uuid::Uuid>,
    h: HeaderMap,
) -> Api<StatusCode> {
    if h.contains_key(header::ORIGIN) || !h.contains_key(header::AUTHORIZATION) {
        if h.get_all(header::ORIGIN).iter().count() != 1
            || h.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(s.origin.as_str())
        {
            return Err(Failure(StatusCode::FORBIDDEN, "請從本站聊天室操作。"));
        }
    }
    let owner = s.owner(&h).await?;
    let chat = chat.to_string();
    let mut tx = s.db.begin().await.map_err(|_| DB)?;
    s.workbench.lock(&mut tx).await?;
    // One cutoff per stopped chat also covers attachments still being prepared for admission.
    sqlx::query("CREATE TABLE IF NOT EXISTS rust_company_chat_stops(owner text NOT NULL, chat text NOT NULL, stopped_at double precision NOT NULL, PRIMARY KEY(owner,chat))")
        .execute(&mut *tx).await.map_err(|_| DB)?;
    sqlx::query("INSERT INTO rust_company_chat_stops VALUES ($1,$2,extract(epoch FROM clock_timestamp())) ON CONFLICT(owner,chat) DO UPDATE SET stopped_at=excluded.stopped_at")
        .bind(&owner).bind(&chat).execute(&mut *tx).await.map_err(|_| DB)?;
    sqlx::query("UPDATE web_jobs SET cancel_requested=true, status=CASE WHEN status='queued' THEN 'cancelled' ELSE status END, progress=CASE WHEN status='queued' THEN '已取消' ELSE '正在取消；已產生的成果保留' END WHERE owner=$1 AND chat=$2 AND kind='company' AND status IN ('queued','running') AND NOT cancel_requested")
        .bind(owner).bind(chat).execute(&mut *tx).await.map_err(|_| DB)?;
    tx.commit().await.map_err(|_| DB)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn artifact(
    State(s): State<App>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Api<Response> {
    let owner = s.owner(&headers).await?;
    let (name, sha, bytes): (String, String, Vec<u8>) =
        sqlx::query_as("SELECT name,sha,data FROM artifacts WHERE owner=$1 AND id=$2")
            .bind(&owner)
            .bind(key)
            .fetch_optional(&s.db)
            .await
            .map_err(|_| DB)?
            .ok_or(MISSING)?;
    if format!("{:x}", Sha256::digest(&bytes)) != sha {
        return Err(DB);
    }
    let mut res = bytes.into_response();
    res.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&format!("\"{sha}\"")).map_err(|_| DB)?,
    );
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    res.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!(
            "attachment; filename*=UTF-8''{}",
            utf8_percent_encode(&name, NON_ALPHANUMERIC)
        ))
        .map_err(|_| DB)?,
    );
    Ok(res)
}

fn router(state: App) -> Router {
    Router::new()
        .merge(workbench::routes())
        .route("/internal/stop-company-chat/{chat}", post(stop_chat))
        .route("/agents/jobs", get(list))
        .route("/agents/jobs/{key}", get(detail))
        .route("/agents/jobs/{key}/cancel", post(cancel))
        .route("/agents/artifacts/{key}", get(artifact))
        .layer(DefaultBodyLimit::max(16000))
        .layer(middleware::from_fn(
            |req: axum::extract::Request, next: Next| async move {
                let mut res = next.run(req).await;
                for (k, v) in [
                    ("cache-control", "no-store"),
                    ("referrer-policy", "no-referrer"),
                    ("x-content-type-options", "nosniff"),
                ] {
                    res.headers_mut().insert(k, HeaderValue::from_static(v));
                }
                res
            },
        ))
        .with_state(state)
}

#[tokio::main]
async fn main() -> Result<()> {
    let origin = env::var("EIP_WEBUI_ORIGIN")
        .context("set EIP_WEBUI_ORIGIN to the public browser origin")?;
    let webui = Url::parse(
        &env::var("COMPANY_AGENT_WEBUI_URL").unwrap_or_else(|_| "http://127.0.0.1:8080".into()),
    )?;
    anyhow::ensure!(
        webui.scheme() == "http"
            && webui.host_str() == Some("127.0.0.1")
            && webui.username().is_empty()
            && webui.password().is_none()
            && webui.path() == "/"
            && webui.query().is_none()
            && webui.fragment().is_none(),
        "WebUI authority must use loopback HTTP"
    );
    let dsn = env::var("COMPANY_AGENT_DATABASE_URL").context("set COMPANY_AGENT_DATABASE_URL")?;
    let schema = env::var("COMPANY_AGENT_DB_SCHEMA").unwrap_or_else(|_| "company_agent".into());
    anyhow::ensure!(
        schema.len() <= 63
            && (schema == "company_agent"
                || schema
                    .strip_prefix("company_agent_")
                    .is_some_and(|s| !s.is_empty()
                        && s.bytes()
                            .all(|c| c == b'_' || c.is_ascii_lowercase() || c.is_ascii_digit()))),
        "invalid agent schema"
    );
    let options = PgConnectOptions::from_str(&dsn)
        .map_err(|_| anyhow::anyhow!("invalid Agent PostgreSQL configuration"))?
        .options([
            ("search_path", schema.as_str()),
            ("statement_timeout", "30000"),
        ]);
    let db = PgPoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await?;
    let http = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(15))
        .build()?;
    let address: SocketAddr = env::var("COMPANY_AGENT_HTTP_LISTEN")
        .unwrap_or_else(|_| "127.0.0.1:18091".into())
        .parse()?;
    anyhow::ensure!(address.ip().is_loopback(), "agent HTTP must bind loopback");
    let catalog = if env::var_os("EIP_DATABASE_URL").is_some()
        || env::var_os("EIP_AUTOMATION_KEY_FILE").is_some()
    {
        Some(
            OutputCatalog::from_env()
                .await
                .map_err(|_| anyhow::anyhow!("cannot open configured EIP output catalog"))?,
        )
    } else {
        None
    };
    let listener = tokio::net::TcpListener::bind(address).await?;
    axum::serve(
        listener,
        router(App {
            workbench: workbench::Settings::from_env(&schema, catalog.is_some()).await?,
            catalog,
            db,
            http,
            webui,
            origin,
        }),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    async fn account(headers: HeaderMap) -> Response {
        let user = match headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
            Some("token=alice") => "alice",
            Some("token=bob") => "bob",
            _ => return StatusCode::UNAUTHORIZED.into_response(),
        };
        assert!(headers.get("x-user-id").is_none());
        Json(json!({"id":user,"role":"user"})).into_response()
    }
    #[tokio::test]
    #[ignore = "uses the disposable cluster created by tests/postgres-contract.sh"]
    async fn postgres_http_contract() {
        let url = env::var("COMPANY_AGENT_TEST_DSN").unwrap();
        let db = PgPoolOptions::new()
            .connect_with(
                PgConnectOptions::from_str(&url)
                    .unwrap()
                    .options([("search_path", "company_agent_test")]),
            )
            .await
            .unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let artifact_id = uuid::Uuid::new_v4().to_string();
        let engine = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO jobs(id,owner,status,result,created) VALUES ($1,'alice','running',$2,1)",
        )
        .bind(&engine)
        .bind(json!({"answer":"real row","graph_version":31,"budget":{"limit":7}}).to_string())
        .execute(&db)
        .await
        .unwrap();
        sqlx::query("INSERT INTO web_jobs (id,owner,subject,chat,request_id,request_hash,status,payload,engine_job,progress,created) VALUES ($1,'alice','a','c','req','digest','queued','{}',$2,'wait',1)").bind(&id).bind(&engine).execute(&db).await.unwrap();
        sqlx::query("INSERT INTO job_budgets(job,owner,step_limit) VALUES($1,'alice',7)")
            .bind(&engine)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO model_attempts(job,attempts) VALUES($1,2)")
            .bind(&engine)
            .execute(&db)
            .await
            .unwrap();
        let bytes = b"owner-specific";
        sqlx::query("INSERT INTO artifacts(id,owner,job,name,sha,data) VALUES($1,'alice',$2,'output.txt',$3,$4)").bind(&artifact_id).bind(&engine).bind(format!("{:x}",Sha256::digest(bytes))).bind(bytes.as_slice()).execute(&db).await.unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let webui = format!("http://{}", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route("/api/v1/auths/", get(account)),
            )
            .await
            .unwrap()
        });
        let http = Client::builder().no_proxy().build().unwrap();
        let temporary = tempfile::tempdir().unwrap();
        let source_root = temporary.path().join("sources");
        workbench::tests::accounts(&db).await;
        let app = router(App {
            workbench: workbench::Settings::fixture(db.clone(), source_root.clone()),
            catalog: None,
            db: db.clone(),
            http: http.clone(),
            webui,
            origin: "https://web.example".into(),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let detail = format!("{base}/agents/jobs/{id}");
        let data: Value = http
            .get(&detail)
            .header("cookie", "token=alice")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(data["answer"], "real row", "{data}");
        assert_eq!(data["budget"]["used"], 2);
        assert_eq!(
            data["files"][0]["url"],
            format!("/agents/artifacts/{artifact_id}")
        );
        let foreign = http
            .get(&detail)
            .header("cookie", "token=bob")
            .header("x-user-id", "alice")
            .send()
            .await
            .unwrap();
        assert_eq!(foreign.status(), StatusCode::NOT_FOUND);
        let invalid = http
            .post(format!("{detail}/cancel"))
            .header("cookie", "token=alice")
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::FORBIDDEN);
        let cancelled: Value = http
            .post(format!("{detail}/cancel"))
            .header("cookie", "token=alice")
            .header("x-company-action", "1")
            .header("origin", "https://web.example")
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(cancelled["status"], "cancelled");
        let (cancel, version): (bool, i64) =
            sqlx::query_as("SELECT cancel_requested,chat_version FROM web_jobs WHERE id=$1")
                .bind(id)
                .fetch_one(&db)
                .await
                .unwrap();
        assert!(cancel && version > 1);
        workbench::tests::exercise(&http, &base, &db, &detail, &engine, &source_root).await;
        let artifact_url = format!("{base}/agents/artifacts/{artifact_id}");
        assert_eq!(
            http.get(&artifact_url)
                .header("cookie", "token=bob")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        let body = http
            .get(&artifact_url)
            .header("cookie", "token=alice")
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(body.as_ref(), bytes);
    }
}

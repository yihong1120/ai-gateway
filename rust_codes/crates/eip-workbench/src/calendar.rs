//! Browser-only calendar previews. The prepared events live in this process until expiry.
//! The EIP host shares its reconciliation journal with all scheduled and interactive writers.
use super::*;
#[path = "calendar_canary.rs"]
pub(crate) mod canary;
#[path = "calendar_attachments.rs"]
pub(super) mod attachments;
#[path = "calendar_automatic.rs"]
pub(crate) mod automatic;
#[path = "calendar_native.rs"]
pub(super) mod native;
/// Run the same authorised supersession rules used immediately before calendar imports.
pub(crate) async fn cleanup<F,Fut>(app:&App, session:&Session, keys:Option<&[String]>,allowed:&F)->Result<Value>
where F:Fn()->Fut+Sync,Fut:Future<Output=Result<()>>+Send {
    let _gate=app.calendar.write_gate.lock().await;
    let _lock=app.calendar.journal.write_lock().await.map_err(|_|Error::host())?;
    cleanup_locked(app,session,keys,allowed).await
}
async fn cleanup_locked<F,Fut>(app:&App, session:&Session, keys:Option<&[String]>,allowed:&F)->Result<Value>
where F:Fn()->Fut+Sync,Fut:Future<Output=Result<()>>+Send {
    document_workflow::calendar_supersession::reconcile_native(&app.calendar.journal,&app.catalog,session,keys,
        &|| -> document_workflow::calendar_supersession::GuardFuture<'_> {
            Box::pin(async {allowed().await.map_err(|_|"行程使用權已變更。".into())})
        }
    ).await.map_err(|_|Error::invalid("管理行程的核對未完成，請至 EIP 核對。"))
}
use axum::body::Bytes;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use rand::RngCore;
use sha2::{Digest, Sha256};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{env, str::FromStr};
#[derive(Clone)]
pub(super) struct Calendar {
    previews: Arc<Mutex<HashMap<String, Arc<Preview>>>>,
    company: Option<PgPool>,
    write_gate: Arc<Mutex<()>>,
    journal: document_workflow::calendar_journal::Journal,
}
impl Calendar {
    pub fn from_env() -> document_workflow::Result<Self> {
        let schema = env::var("COMPANY_AGENT_DB_SCHEMA").unwrap_or_else(|_| "company_agent".into());
        if schema.len() > 63
            || !(schema == "company_agent"
                || schema.strip_prefix("company_agent_").is_some_and(|s| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                }))
        {
            return Err("invalid Agent schema".into());
        }
        let db = env::var("COMPANY_AGENT_DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|dsn| {
                PgConnectOptions::from_str(&dsn).map(|c| {
                    PgPoolOptions::new()
                        .max_connections(3)
                        .connect_lazy_with(c.options([("search_path", schema.as_str())]))
                })
            })
            .transpose()?;
        Ok(Self {
            previews: Default::default(),
            company: db,
            write_gate: Default::default(),
            journal: document_workflow::calendar_journal::Journal::open(
                &env::var("EIP_DATABASE_URL").or_else(|_| env::var("DATABASE_URL"))?,
                &env::var("EIP_DB_SCHEMA").unwrap_or_else(|_| "eip".into()),
            )?,
        })
    }
}
#[derive(Clone)]
struct Artifact {
    id: String,
    sha: String,
    revision: String,
}
struct Preview {
    owner: String,
    expires: f64,
    generation: String,
    events: Value,
    artifact: Option<Artifact>,
}
async fn artifact(app: &App, owner: &str, id: &str) -> Result<(Artifact, Value)> {
    let db = app.calendar.company.as_ref().ok_or_else(Error::host)?;
    let (revision,format,sha,bytes):(String,String,String,Vec<u8>)=sqlx::query_as("SELECT s.revision,s.csv_format,a.sha,a.data FROM eip_calendar_sources s JOIN artifacts a ON a.id=s.artifact AND a.owner=s.owner AND a.job=s.job WHERE s.owner=$1 AND s.artifact=$2 AND octet_length(a.data)<=4194304").bind(owner).bind(id).fetch_optional(db).await.map_err(|_|Error::host())?.ok_or_else(||Error::invalid("只能預覽本人經公文流程或行程工具驗證的行事曆 CSV。"))?;
    if format!("{:x}", Sha256::digest(&bytes)) != sha {
        return Err(Error::invalid("CSV 版本已變更，請重新預覽。"));
    }
    let binding = Artifact {
        id: id.into(),
        revision,
        sha,
    };
    Ok((
        binding,
        json!({"csv_format":format,"encoded":STANDARD.encode(bytes)}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompanyInput {
    artifact_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileInput {
    file_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    token: String,
    confirm: bool,
}

fn check_action(app: &App, headers: &HeaderMap, company: bool) -> Result<()> {
    if !company {
        if headers.get_all("origin").iter().count() != 1
            || headers.get_all("x-eip-action").iter().count() != 1
        {
            return Err(Error(403, "請從本站 EIP 連結頁操作。".into()));
        }
        return app.action(headers);
    }
    let allowed = app
        .origin
        .as_deref()
        .zip(headers.get("origin").and_then(|v| v.to_str().ok()))
        .is_some_and(|(a, b)| a == b);
    if !allowed
        || headers.get_all("origin").iter().count() != 1
        || headers.get_all("x-company-action").iter().count() != 1
        || headers
            .get("x-company-action")
            .and_then(|v| v.to_str().ok())
            != Some("1")
    {
        return Err(Error(403, "請從本站工作頁操作。".into()));
    }
    Ok(())
}
/// A manual workflow preview exposes the same read-only event decisions as the browser.
/// Only an explicit, fresh browser confirmation obtains a write token.
pub(super) async fn document_preview(app:&App,h:&HeaderMap,owner:&str,link:&Link,id:&str)->Result<Value>{
    if app.owner(h).await?!=owner{return Err(Error::stale());}
    let mut draft=native::draft(app,h,owner,link,&json!({"file_id":id}),None).await?;
    draft.as_object_mut().ok_or_else(Error::host)?.remove("prepared");
    Ok(draft)
}
async fn preview(
    State(app): State<App>,
    OriginalUri(uri): OriginalUri,
    h: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let company = uri.path().starts_with("/agents/");
    check_action(&app, &h, company)?;
    let owner = app.owner(&h).await?;
    let link = app.link(&owner).await?;
    let (asset, mut source) = if company {
        if body.len() > 16000 {
            return Err(Error(413, "請求過大。".into()));
        }
        let req: CompanyInput =
            serde_json::from_slice(&body).map_err(|_| Error::invalid("請選擇行事曆 CSV。"))?;
        let (pin, data) = artifact(&app, &owner, &req.artifact_id).await?;
        (Some(pin), data)
    } else {
        let req: FileInput =
            serde_json::from_slice(&body).map_err(|_| Error::invalid("請選擇行事曆 CSV。"))?;
        if req.file_id.trim().is_empty() || req.file_id.chars().count() > 200 {
            return Err(Error::invalid("無效的 CSV 文件識別碼。"));
        }
        (None, json!({"file_id":req.file_id.trim()}))
    };
    let expected = asset.as_ref().map(|a| a.revision.as_str());
    source["company_revision"] = json!(expected);
    source["generation"] = json!(&link.generation);
    let mut draft = if app.bridge.0.is_none() {
        native::draft(&app, &h, &owner, &link, &source, asset.as_ref()).await?
    } else {
        let input = app.bridge.value(&owner, "calendar_input", source).await?;
        if !input["rows"].is_array() {
            return Err(Error::host());
        }
        let transport = input["transport"].as_str().ok_or_else(Error::host)?;
        let staged = if let Some(session) = app.native(&owner, &link).await? {
            let bytes = STANDARD.decode(transport).map_err(|_| Error::host())?;
            json!(
                session
                    .stage_calendar(&bytes)
                    .await
                    .map_err(|_| Error::host())?
            )
        } else {
            app.bridge
                .value(
                    &owner,
                    "calendar_stage",
                    json!({"generation":link.generation,"transport":transport}),
                )
                .await?
        };
        app.bridge.value(&owner,"calendar_check",json!({"generation":link.generation,"company_revision":expected,"rows":input["rows"],"staged":staged})).await?
    };
    let events = draft
        .as_object_mut()
        .and_then(|o| o.remove("prepared"))
        .filter(Value::is_array)
        .ok_or_else(Error::host)?;
    if !draft["events"].is_array() || !draft["account"].is_string() {
        return Err(Error::host());
    }
    let mut guard = app.calendar.previews.lock().await;
    let t = now();
    guard.retain(|_, p| p.expires > t);
    if guard.len() >= 64 {
        return Err(Error(400, "待確認預覽過多，請稍後再試。".into()));
    }
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let token = URL_SAFE_NO_PAD.encode(bytes);
    let expires = t + 600.0;
    guard.insert(
        token.clone(),
        Arc::new(Preview {
            owner,
            expires,
            generation: link.generation,
            events,
            artifact: asset,
        }),
    );
    draft["token"] = json!(token);
    draft["expires"] = json!(expires);
    Ok(reply(200, draft))
}
async fn confirm(
    State(app): State<App>,
    OriginalUri(uri): OriginalUri,
    h: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let company = uri.path().starts_with("/agents/");
    check_action(&app, &h, company)?;
    let owner = app.owner(&h).await?;
    let req: Approval =
        serde_json::from_slice(&body).map_err(|_| Error::invalid("需要本人明確確認行事曆。"))?;
    if !req.confirm || req.token.is_empty() || req.token.len() > 200 {
        return Err(Error::invalid("需要本人明確確認行事曆。"));
    }
    let item = app
        .calendar
        .previews
        .lock()
        .await
        .get(&req.token)
        .filter(|p| p.owner == owner && p.expires > now() && p.artifact.is_some() == company)
        .cloned()
        .ok_or_else(|| Error(400, "資料不存在、已過期，或不屬於目前帳號。".into()))?;
    if let Some(ref pin) = item.artifact {
        let (current, _) = artifact(&app, &owner, &pin.id).await?;
        if current.sha != pin.sha || current.revision != pin.revision {
            return Err(Error(400, "CSV 版本已變更，請重新預覽。".into()));
        }
    }
    let link = app.link(&owner).await?;
    if link.generation != item.generation {
        return Err(Error(400, "EIP 登入已變更，請重新預覽。".into()));
    }
    let result = if app.bridge.0.is_none() {
        native::commit(&app, &h, &owner, &link, &item).await?
    } else {
        app.bridge.value(&owner,"calendar_commit",json!({"generation":item.generation,"company_revision":item.artifact.as_ref().map(|a|&a.revision),"prepared":item.events})).await?
    };
    if company {
        sqlx::query("INSERT INTO audit VALUES(NULL,$1,'eip_calendar_confirm','done',extract(epoch from clock_timestamp()))").bind(&owner).execute(app.calendar.company.as_ref().ok_or_else(Error::host)?).await.map_err(|_|Error::host())?;
    }
    Ok(reply(200, result))
}
pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/api/v1/eip/preview", post(preview))
        .route("/api/v1/eip/confirm", post(confirm))
        .route("/agents/calendar/preview", post(preview))
        .route("/agents/calendar/confirm", post(confirm))
}

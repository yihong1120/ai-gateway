//! WebUI calls these operations only over its service-account private socket.
use crate::*;
use ai_usage::personal::{DailyReader, ReadError};
use axum::extract::State;
use serde::Deserialize;

pub(crate) struct Functions {
    reader: Option<DailyReader>,
}
impl Functions {
    pub fn load() -> Result<Option<Arc<Self>>> {
        if env::var("RUST_WEBUI_USAGE_FUNCTIONS").as_deref() != Ok("1") {
            return Ok(None);
        }
        ensure!(
            env::var_os("RUST_AGENT_PIPE_SOCKET").is_some()
                || env::var_os("RUST_WEBUI_PROVIDER_KEY").is_some(),
            "set a WebUI function socket or native provider connection"
        );
        Ok(Some(Arc::new(Self {
            reader: DailyReader::webui().map_err(anyhow::Error::msg)?,
        })))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Filter {
    owner: String,
    provider: String,
    supplied: Option<Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Daily {
    owner: String,
}

async fn inlet(State(app): State<App>, Json(v): Json<Filter>) -> Api<Json<Value>> {
    const UNVERIFIED: Error = Error(
        403,
        "A verified Keycloak OIDC subject is required for model access",
    );
    if !app.scope.functions || v.provider.is_empty() || v.owner.is_empty() {
        return Err(UNVERIFIED);
    }
    let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM function WHERE id='keycloak_subject_budget' AND type='filter' AND is_active)")
        .fetch_one(&app.host).await.map_err(|_|DB)?;
    if !active {
        return Err(UNVERIFIED);
    }
    let owner = auth::billing_owner(&app, &v.owner, &v.provider, false)
        .await
        .map_err(|e| if e.0 == 403 { UNVERIFIED } else { e })?;
    if v.supplied
        .is_some_and(|u| u != Value::String(String::new()) && u.as_str() != Some(&owner.subject))
    {
        return Err(Error(
            422,
            "The request user does not match the authenticated Keycloak subject",
        ));
    }
    Ok(Json(json!({"user":owner.subject})))
}
async fn daily(State(app): State<App>, Json(v): Json<Daily>) -> Api<Json<Value>> {
    Ok(Json(json!({"text":report(&app, &v.owner).await?})))
}
pub(super) async fn report(app: &App, id: &str) -> Api<String> {
    const ID: Error = Error(
        403,
        "無法確認你的 Keycloak 身分，因此無法安全讀取個人額度。請登出後以 Keycloak 重新登入。",
    );
    let owner = auth::billing_owner(app, id, "oidc", true)
        .await
        .map_err(|e| if e.0 == 403 { ID } else { e })?;
    let owner = auth::granted_model(app, owner, "my_daily_usage")
        .await
        .map_err(|e| {
            if e.0 == 403 || e.0 == 503 {
                Error(e.0, "此帳號沒有個人額度查詢權限。")
            } else {
                e
            }
        })?;
    let reader = app
        .usage_functions
        .as_ref()
        .and_then(|x| x.reader.as_ref())
        .ok_or(Error(
            503,
            "個人額度查詢尚未完成伺服器端設定；請聯絡管理員。",
        ))?;
    let ledger = reader
        .fetch(owner.subject.trim(), 0)
        .await
        .map_err(|e| match e {
            ReadError::Incomplete => Error(
                503,
                "今日用量紀錄不完整，暫時無法確認已使用與剩餘額度；請聯絡管理員。",
            ),
            ReadError::Unavailable => Error(
                503,
                "目前無法讀取個人額度，請稍後再試；若持續發生請聯絡管理員。",
            ),
        })?;
    Ok(ai_usage::personal::render(&ledger))
}
pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/functions/budget-subject", post(inlet))
        .route("/functions/daily-usage", post(daily))
}

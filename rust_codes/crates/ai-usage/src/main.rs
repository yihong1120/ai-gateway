mod admin;
use ai_usage::{
    aggregate,
    personal::{DailyReader, ReadError},
};
use axum::{
    Json, Router,
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};

use gateway_oidc::{Error as VerificationError, Verifier};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{env, net::SocketAddr, sync::Arc, time::Duration};
use uuid::Uuid;

struct Settings {
    verifier: Verifier,
    daily: DailyReader,
    max_records: u32,
    max_days: u32,
    db: Option<PgPool>,
    provider: String,
    tenant: Option<Uuid>,
}
impl std::ops::Deref for Settings {
    type Target = DailyReader;
    fn deref(&self) -> &DailyReader {
        &self.daily
    }
}
fn configured(keys: &[&str], default: &str) -> String {
    keys.iter()
        .filter_map(|k| env::var(k).ok())
        .map(|v| v.trim().to_owned())
        .find(|v| !v.is_empty())
        .unwrap_or(default.into())
}
fn setting(key: &str, default: &str) -> String {
    configured(&[key], default)
}
fn bound(key: &str, default: u32, lo: u32, hi: u32) -> Result<u32, ()> {
    let n = setting(key, &default.to_string()).parse().map_err(|_| ())?;
    if (lo..=hi).contains(&n) {
        Ok(n)
    } else {
        Err(())
    }
}
/// SQLAlchemy allows credentials before an empty authority host on Unix sockets.
/// Move that userinfo into libpq's query representation without selecting a TCP host.
fn directory_options(dsn: &str) -> Result<PgConnectOptions, ()> {
    let (scheme, rest) = dsn.split_once("://").ok_or(())?;
    if !matches!(scheme, "postgres" | "postgresql" | "postgresql+asyncpg") {
        return Err(());
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let Some(info) = rest[..end].strip_suffix('@') else {
        return format!("postgresql://{rest}").parse().map_err(|_| ());
    };
    let mut url = reqwest::Url::parse(&format!("postgresql://{}", &rest[end..])).map_err(|_| ())?;
    let original = url.query().map(str::to_owned);
    url.set_query(None);
    let (user, pwd) = info
        .split_once(':')
        .map_or((info, None), |(user, pwd)| (user, Some(pwd)));
    for (key, value) in [
        ("user", Some(user).filter(|s| !s.is_empty())),
        ("password", pwd),
    ] {
        if let Some(value) = value {
            let decoded = percent_encoding::percent_decode_str(value)
                .decode_utf8()
                .map_err(|_| ())?;
            url.query_pairs_mut().append_pair(key, &decoded);
        }
    }
    // Explicit query parameters have precedence over userinfo, as in SQLx's ordinary URI parsing.
    if let Some(query) = original {
        let combined = url
            .query()
            .filter(|s| !s.is_empty())
            .map(|pairs| format!("{pairs}&{query}"))
            .unwrap_or(query);
        url.set_query(Some(&combined));
    }
    url.as_str().parse().map_err(|_| ())
}
impl Settings {
    fn load() -> Result<Self, ()> {
        let base = reqwest::Url::parse(&configured(
            &["AI_USAGE_LITELLM_BASE_URL", "LITELLM_USAGE_API_URL"],
            "",
        ))
        .map_err(|_| ())?;
        if !matches!(base.scheme(), "https" | "http")
            || !base.username().is_empty()
            || base.password().is_some()
        {
            return Err(());
        }
        let reader = setting("LITELLM_USAGE_READER_KEY", "");
        if reader.is_empty() {
            return Err(());
        }
        let timeout = setting("AI_USAGE_REQUEST_TIMEOUT_SECONDS", "15")
            .parse::<f64>()
            .map_err(|_| ())?;
        if !(1.0..=120.0).contains(&timeout) {
            return Err(());
        }
        let budget = setting("AI_USAGE_DAILY_BUDGET_USD", "4.00")
            .parse()
            .map_err(|_| ())?;
        if budget <= Decimal::ZERO || budget > Decimal::from(100000) {
            return Err(());
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs_f64(timeout))
            .build()
            .map_err(|_| ())?;
        let cache = configured(
            &[
                "AI_USAGE_OIDC_JWKS_CACHE_SECONDS",
                "OIDC_JWKS_CACHE_SECONDS",
            ],
            "300",
        )
        .parse()
        .map_err(|_| ())?;
        let timeout = configured(
            &[
                "AI_USAGE_OIDC_JWKS_TIMEOUT_SECONDS",
                "OIDC_JWKS_TIMEOUT_SECONDS",
            ],
            "5",
        )
        .parse()
        .map_err(|_| ())?;
        if !(60..=86400).contains(&cache) || !(1.0..=60.0).contains(&timeout) {
            return Err(());
        }
        let verifier = Verifier::new(
            &configured(&["AI_USAGE_OIDC_ISSUER_URL", "OIDC_ISSUER_URL"], ""),
            &configured(&["AI_USAGE_OIDC_JWKS_URL", "OIDC_JWKS_URL"], ""),
            &configured(&["AI_USAGE_OIDC_AUDIENCE", "OIDC_AUDIENCE"], ""),
            &configured(
                &["AI_USAGE_OIDC_ALGORITHMS", "OIDC_JWT_ALGORITHMS"],
                "RS256",
            ),
            Duration::from_secs(cache),
            Duration::from_secs_f64(timeout),
        )
        .map_err(|_| ())?;
        let document_key = setting("AI_USAGE_OFFICIAL_DOCUMENT_KEY_HASH", "").to_lowercase();
        if !document_key.is_empty()
            && (document_key.len() != 64 || !document_key.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            return Err(());
        }
        let db = match env::var("AI_USAGE_ADMIN_DATABASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
        {
            Some(s) => Some(
                PgPoolOptions::new()
                    .max_connections(3)
                    .connect_lazy_with(directory_options(&s)?),
            ),
            None => None,
        };
        let tenant = env::var("AI_USAGE_GATEWAY_TENANT_ID")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| s.parse().map_err(|_| ()))
            .transpose()?;
        Ok(Self {
            verifier,
            daily: DailyReader {
                client,
                endpoint: format!("{}/spend/logs/v2", base.as_str().trim_end_matches('/')),
                reader,
                zone: configured(&["AI_USAGE_TIMEZONE", "TZ"], "Asia/Taipei")
                    .parse()
                    .map_err(|_| ())?,
                budget,
                local: setting("AI_USAGE_LOCAL_MODEL_NAMES", "qwen3.5-35b-a3b,gpt-oss-20b")
                    .split(',')
                    .map(|s| s.trim().into())
                    .collect(),
                document_key,
                page_size: bound("AI_USAGE_LOG_PAGE_SIZE", 1000, 1, 1000)?,
                max_pages: bound("AI_USAGE_MAX_LOG_PAGES", 100, 1, 1000)?,
            },
            max_records: bound("AI_USAGE_MAX_RECORD_LIMIT", 100, 1, 500)?,
            max_days: bound("AI_USAGE_MAX_RANGE_DAYS", 366, 1, 366)?,
            db,
            provider: setting("AI_USAGE_OIDC_IDENTITY_PROVIDER", "keycloak"),
            tenant,
        })
    }
}
struct ApiError(u16, &'static str);
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut r = (
            StatusCode::from_u16(self.0).unwrap(),
            Json(json!({"detail":{"code":self.1}})),
        )
            .into_response();
        if self.0 == 401 {
            r.headers_mut()
                .insert("www-authenticate", HeaderValue::from_static("Bearer"));
        }
        r
    }
}
const UPSTREAM: ApiError = ApiError(503, "ai_usage_upstream_unavailable");
const INCOMPLETE: ApiError = ApiError(503, "ai_usage_data_incomplete");
type Shared = Arc<Settings>;
async fn subject(app: &Settings, h: &HeaderMap) -> Result<String, ApiError> {
    let token = h
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.split_once(' '))
        .filter(|(scheme, t)| scheme.eq_ignore_ascii_case("bearer") && !t.is_empty())
        .map(|(_, t)| t)
        .ok_or(ApiError(401, "missing_access_token"))?;
    let claims = app.verifier.verify(token).await.map_err(|e| match e {
        VerificationError::Unavailable => ApiError(503, "ai_usage_identity_unavailable"),
        _ => ApiError(401, "invalid_access_token"),
    })?;
    Ok(claims["sub"].as_str().unwrap().trim().into())
}
#[derive(Deserialize)]
struct Display {
    record_limit: Option<i32>,
}
async fn daily(
    State(app): State<Shared>,
    headers: HeaderMap,
    Query(query): Query<Display>,
) -> Result<Response, ApiError> {
    let who = subject(&app, &headers).await?;
    let limit = query.record_limit.unwrap_or(50);
    if limit < 1 {
        return Ok((StatusCode::UNPROCESSABLE_ENTITY,Json(json!({"detail":[{"type":"greater_than_equal","loc":["query","record_limit"],"msg":"Input should be greater than or equal to 1","input":limit.to_string(),"ctx":{"ge":1}}]}))).into_response());
    }
    if limit as u32 > app.max_records {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"detail":{"code":"record_limit_too_large","maximum":app.max_records}})),
        )
            .into_response());
    }
    let data = app
        .daily
        .fetch(&who, limit as usize)
        .await
        .map_err(|err| match err {
            ReadError::Unavailable => UPSTREAM,
            ReadError::Incomplete => INCOMPLETE,
        })?;
    Ok(Json(data).into_response())
}

struct Actor {
    tenant: Uuid,
    group: Option<i32>,
    super_admin: bool,
    manage: bool,
}
async fn actor(app: &Settings, h: &HeaderMap) -> Result<Actor, ApiError> {
    let subject = subject(app, h).await?;
    let db = app
        .db
        .as_ref()
        .ok_or(ApiError(503, "ai_usage_admin_not_configured"))?;
    let rows:Vec<(String,String,Uuid,Option<i32>)>=sqlx::query_as("SELECT u.username,u.role,u.tenant_id,u.group_id FROM users u JOIN user_identities i ON i.user_id=u.id JOIN tenants t ON t.id=u.tenant_id WHERE i.provider=$1 AND i.provider_user_id=$2 AND u.status='active' AND t.status='active' LIMIT 2")
        .bind(&app.provider).bind(subject).fetch_all(db).await.map_err(|_|ApiError(503,"ai_usage_directory_unavailable"))?;
    if rows.len() != 1 {
        return Err(ApiError(403, "ai_usage_account_unavailable"));
    }
    let (name, role, tenant, group) = rows.into_iter().next().unwrap();
    let super_admin =
        name.eq_ignore_ascii_case("ChangDar") && matches!(role.as_str(), "admin" | "super_admin");
    Ok(Actor {
        tenant,
        group,
        super_admin,
        manage: super_admin || (role == "admin" && group.is_some()),
    })
}
async fn capabilities(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    let a = actor(&app, &h).await?;
    let scope = if a.super_admin {
        "all_groups"
    } else if a.manage {
        "own_group"
    } else {
        "self"
    };
    Ok(Json(
        json!({"can_view_admin_usage":a.manage,"scope":scope,"managed_group_id":if scope=="own_group"{a.group}else{None},
        "can_filter_groups":a.super_admin,"timezone":app.zone.name(),"period_mode":"today","supports_date_range":true,"default_period":"today",
        "max_range_days":app.max_days,"can_view_complete_ledger":a.super_admin&&Some(a.tenant)==app.tenant,"group_attribution":"current_membership"}),
    ))
}
async fn groups(State(app): State<Shared>, h: HeaderMap) -> Result<Json<Value>, ApiError> {
    let a = actor(&app, &h).await?;
    if !a.manage {
        return Err(ApiError(403, "ai_usage_admin_required"));
    }
    let rows:Vec<(i32,String)>=sqlx::query_as("SELECT DISTINCT g.id,g.name FROM group_info g JOIN users u ON u.group_id=g.id WHERE u.tenant_id=$1 AND ($2 OR g.id=$3) ORDER BY g.id")
        .bind(a.tenant).bind(a.super_admin).bind(a.group).fetch_all(app.db.as_ref().unwrap()).await.map_err(|_|ApiError(503,"ai_usage_directory_unavailable"))?;
    Ok(Json(
        json!({"items":rows.into_iter().map(|(id,name)|json!({"group_id":id,"group_name":name})).collect::<Vec<_>>()}),
    ))
}
async fn headers(req: Request, next: Next) -> Response {
    let mut r = next.run(req).await;
    r.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    r.headers_mut()
        .insert("x-request-id", Uuid::new_v4().to_string().parse().unwrap());
    r
}
async fn run() -> Result<(), ()> {
    let settings = Settings::load()?;
    let addr: SocketAddr = setting("RUST_AI_USAGE_LISTEN", "127.0.0.1:18012")
        .parse()
        .map_err(|_| ())?;
    if !addr.ip().is_loopback() {
        return Err(());
    }
    let routes = Router::new()
        .route("/v1/me/usage/daily", get(daily))
        .route("/v1/admin/usage/capabilities", get(capabilities))
        .route("/v1/admin/usage/groups", get(groups))
        .merge(admin::routes())
        .merge(gateway_http_docs::routes(
            "Visionnaire AI Usage API",
            include_str!("openapi.json"),
        ))
        .layer(middleware::from_fn(headers))
        .with_state(Arc::new(settings));
    axum::serve(
        tokio::net::TcpListener::bind(addr).await.map_err(|_| ())?,
        routes,
    )
    .await
    .map_err(|_| ())
}
#[tokio::main]
async fn main() -> std::process::ExitCode {
    if run().await.is_err() {
        eprintln!("Usage service configuration or listener unavailable.");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::directory_options;
    use std::path::Path;
    #[test]
    fn sqlalchemy_socket_preserves_driver_options_and_escaped_userinfo() {
        let o=directory_options("postgresql+asyncpg://user%40team:p%40ss+%26text@/billing?host=%2Ftmp%2Fa%20b&port=32511&options=-csearch_path%3Dledger").unwrap();
        assert_eq!(
            o.get_socket().map(|p| p.as_path()),
            Some(Path::new("/tmp/a b"))
        );
        assert_eq!(o.get_port(), 32511);
        assert_eq!(o.get_username(), "user@team");
        assert_eq!(o.get_database(), Some("billing"));
        assert_eq!(
            o.get_options(),
            Some("-csearch_path=ledger")
        );
        let override_user =
            directory_options("postgres://first@/db?host=/tmp/sock&user=explicit").unwrap();
        assert_eq!(override_user.get_username(), "explicit");
        let tcp = directory_options("postgresql+asyncpg://reader@db.example.invalid:15432/billing")
            .unwrap();
        assert_eq!(tcp.get_host(), "db.example.invalid");
        assert_eq!(tcp.get_port(), 15432);
        assert!(tcp.get_socket().is_none());
        assert!(directory_options("sqlite:///tmp/db").is_err());
    }
}

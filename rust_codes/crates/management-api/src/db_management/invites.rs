use super::{coded, operator};
use crate::{App, Error, internal};
use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use rand::{RngCore, rngs::OsRng};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::{Postgres, Transaction};
use std::net::SocketAddr;
use uuid::Uuid;

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/deployment-enrollment-codes", get(list).post(create))
        .route("/deployment-enrollment-codes/{id}", delete(revoke))
}
fn unavailable() -> Error {
    coded(503, "enrollment_management_unavailable")
}
struct Scope {
    user: i32,
    username: String,
    tenant: Uuid,
    deployment: Uuid,
    revision: i32,
}
impl Scope {
    async fn load(app: &App, h: &HeaderMap, peer: SocketAddr) -> Result<Self, Error> {
        let actor = operator(app, h, peer, false).await?;
        let id = |field: &str| {
            actor[field]
                .as_str()
                .and_then(|s| s.parse::<Uuid>().ok())
                .ok_or_else(internal)
        };
        let number = |field: &str| {
            actor[field]
                .as_i64()
                .and_then(|v| i32::try_from(v).ok())
                .ok_or_else(internal)
        };
        Ok(Self {
            user: number("id")?,
            username: actor["username"].as_str().ok_or_else(internal)?.to_owned(),
            tenant: id("tenant_id")?,
            deployment: id("deployment_id")?,
            revision: number("config_revision")?,
        })
    }
    async fn locked<'a>(&self, app: &'a App) -> Result<Transaction<'a, Postgres>, Error> {
        let mut tx = app.db.begin().await.map_err(|_| unavailable())?;
        sqlx::query("SELECT d.id FROM deployments d JOIN tenants t ON d.tenant_id=t.id WHERE d.id=$1 AND t.id=$2 AND d.config_revision=$3 AND d.status='active' AND t.status='active' FOR SHARE OF d,t")
            .bind(self.deployment).bind(self.tenant).bind(self.revision).fetch_optional(&mut *tx).await.map_err(|_|unavailable())?.ok_or_else(||coded(409,"deployment_configuration_changed"))?;
        Ok(tx)
    }
    async fn audit(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        id: i64,
        action: &str,
    ) -> Result<(), Error> {
        sqlx::query("INSERT INTO deployment_enrollment_code_audit_logs(enrollment_code_id,deployment_id,tenant_id,actor_user_id,action,created_at) VALUES($1,$2,$3,$4,$5,now())").bind(id).bind(self.deployment).bind(self.tenant).bind(self.user).bind(action).execute(&mut **tx).await.map_err(|_|unavailable())?;
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mint {
    expires_in_minutes: i32,
}
async fn create(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<Mint>,
) -> Result<Json<Value>, Error> {
    let scope = Scope::load(&app, &h, peer).await?;
    if !(1..=1440).contains(&v.expires_in_minutes) {
        return Err(coded(422, "invalid_expiry"));
    }
    let pepper = &app.settings.pepper;
    if pepper.len() < 32 {
        return Err(unavailable());
    }
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let code = URL_SAFE_NO_PAD.encode(bytes);
    let mut mac = Hmac::<Sha256>::new_from_slice(pepper.as_bytes()).map_err(|_| unavailable())?;
    mac.update(code.as_bytes());
    let verifier = format!("{:x}", mac.finalize().into_bytes());
    let public = Uuid::new_v4();
    let mut tx = scope.locked(&app).await?;
    let (id,expires):(i64,Value)=sqlx::query_as("INSERT INTO deployment_enrollment_codes(public_id,deployment_id,code_verifier_hash,expires_at,created_at,created_by) VALUES($1,$2,$3,now()+$4::int*interval '1 minute',now(),$5) RETURNING id,to_jsonb(expires_at)")
        .bind(public).bind(scope.deployment).bind(verifier).bind(v.expires_in_minutes).bind(&scope.username).fetch_one(&mut *tx).await.map_err(|_|unavailable())?;
    scope.audit(&mut tx, id, "created").await?;
    tx.commit().await.map_err(|_| unavailable())?;
    Ok(Json(
        json!({"id":public,"expires_at":expires,"enrollment_code":code}),
    ))
}
async fn list(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> Result<Json<Value>, Error> {
    let scope = Scope::load(&app, &h, peer).await?;
    let mut tx = scope.locked(&app).await?;
    let items:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('id',public_id,'expires_at',expires_at,'status',CASE WHEN revoked_at IS NOT NULL THEN 'revoked' WHEN redeemed_at IS NOT NULL THEN 'redeemed' WHEN expires_at<=now() THEN 'expired' ELSE 'active' END)
        FROM deployment_enrollment_codes WHERE deployment_id=$1 ORDER BY created_at DESC").bind(scope.deployment).fetch_all(&mut *tx).await.map_err(|_|unavailable())?;
    tx.commit().await.map_err(|_| unavailable())?;
    Ok(Json(json!({"items":items})))
}
async fn revoke(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, Error> {
    let scope = Scope::load(&app, &h, peer).await?;
    let public = Uuid::parse_str(&id)
        .ok()
        .filter(|v| v.to_string() == id)
        .ok_or_else(|| coded(422, "canonical_enrollment_code_id_required"))?;
    let mut tx = scope.locked(&app).await?;
    let row:Option<i64>=sqlx::query_scalar("UPDATE deployment_enrollment_codes SET revoked_at=now() WHERE deployment_id=$1 AND public_id=$2 AND revoked_at IS NULL AND redeemed_at IS NULL RETURNING id")
        .bind(scope.deployment).bind(public).fetch_optional(&mut *tx).await.map_err(|_|unavailable())?;
    if let Some(id) = row {
        scope.audit(&mut tx, id, "revoked").await?;
    }
    tx.commit().await.map_err(|_| unavailable())?;
    Ok(StatusCode::NO_CONTENT)
}

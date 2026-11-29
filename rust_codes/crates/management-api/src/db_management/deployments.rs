use super::{coded, operator};
use crate::{App, Error, err, internal, registry::canonical};
use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, patch},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::SocketAddr;
use uuid::Uuid;

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/admin/tenants", get(tenants).post(create_tenant))
        .route("/admin/tenants/{id}", patch(update_tenant))
        .route(
            "/admin/deployments",
            get(deployments).post(create_deployment),
        )
        .route("/admin/deployments/{id}", patch(update_deployment))
}
const TENANT: &str =
    "jsonb_build_object('id',id,'name',name,'description',description,'status',status)";
const DEPLOYMENT: &str = "jsonb_build_object('id',id,'tenant_id',tenant_id,'api_base_url',api_base_url,'config_revision',config_revision,'status',status)";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TenantCreate {
    name: String,
    description: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TenantPatch {
    name: Option<String>,
    description: Option<String>,
    status: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeploymentCreate {
    tenant_id: Uuid,
    api_base_url: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeploymentPatch {
    tenant_id: Option<Uuid>,
    api_base_url: Option<String>,
    status: Option<String>,
}

fn fields(name: Option<&str>, description: Option<&str>) -> Result<(), Error> {
    if name.is_some_and(|v| !(1..=160).contains(&v.chars().count()))
        || description.is_some_and(|v| v.chars().count() > 4000)
    {
        return Err(coded(422, "invalid_request"));
    }
    Ok(())
}
fn validation(resource: &str, status: &str) -> Error {
    err(
        422,
        json!({"code":format!("invalid_{resource}_status"),"status":status}),
    )
}
fn conflict(e: sqlx::Error, code: &str) -> Error {
    if e.as_database_error()
        .is_some_and(|e| e.is_unique_violation())
    {
        coded(409, code)
    } else {
        internal()
    }
}
fn api_url(raw: &str, base_path: &str) -> Result<String, Error> {
    if raw.len() > 2048
        || raw
            .trim()
            .split_once("://")
            .and_then(|(_, suffix)| suffix.find('/').map(|i| &suffix[i..]))
            .is_none_or(|p| p.trim_end_matches('/') != base_path)
    {
        return Err(coded(422, "invalid_api_base_url"));
    }
    canonical(raw, base_path).ok_or_else(|| coded(422, "invalid_api_base_url"))
}
async fn tenants(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> Result<Json<Value>, Error> {
    operator(&app, &h, peer, true).await?;
    let rows: Vec<Value> =
        sqlx::query_scalar(&format!("SELECT {TENANT} FROM tenants ORDER BY name"))
            .fetch_all(&app.db)
            .await
            .map_err(|_| internal())?;
    Ok(Json(json!(rows)))
}
async fn create_tenant(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<TenantCreate>,
) -> Result<(StatusCode, Json<Value>), Error> {
    operator(&app, &h, peer, true).await?;
    fields(Some(&v.name), v.description.as_deref())?;
    let row:Value=sqlx::query_scalar(&format!("INSERT INTO tenants(id,name,description,status,created_at,updated_at) VALUES($1,$2,$3,'active',now(),now()) RETURNING {TENANT}"))
        .bind(Uuid::new_v4()).bind(v.name.trim()).bind(v.description).fetch_one(&app.db).await.map_err(|e|conflict(e,"tenant_name_conflict"))?;
    Ok((StatusCode::CREATED, Json(row)))
}
async fn update_tenant(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(id): Path<Uuid>,
    Json(v): Json<TenantPatch>,
) -> Result<Json<Value>, Error> {
    operator(&app, &h, peer, true).await?;
    fields(v.name.as_deref(), v.description.as_deref())?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    let old: String = sqlx::query_scalar("SELECT status FROM tenants WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| coded(404, "tenant_not_found"))?;
    if let Some(status) = &v.status {
        if !matches!(status.as_str(), "active" | "disabled") {
            return Err(validation("tenant", status));
        }
        if status != &old {
            sqlx::query("UPDATE deployments SET config_revision=config_revision+1,updated_at=now() WHERE tenant_id=$1").bind(id).execute(&mut *tx).await.map_err(|_|internal())?;
        }
    }
    let row=sqlx::query_scalar(&format!("UPDATE tenants SET name=coalesce($2,name),description=coalesce($3,description),status=coalesce($4,status),updated_at=now() WHERE id=$1 RETURNING {TENANT}"))
        .bind(id).bind(v.name.as_deref().map(str::trim)).bind(v.description).bind(v.status).fetch_one(&mut *tx).await.map_err(|e|conflict(e,"tenant_name_conflict"))?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(row))
}
async fn deployments(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
) -> Result<Json<Value>, Error> {
    operator(&app, &h, peer, true).await?;
    let rows: Vec<Value> = sqlx::query_scalar(&format!(
        "SELECT {DEPLOYMENT} FROM deployments ORDER BY created_at"
    ))
    .fetch_all(&app.db)
    .await
    .map_err(|_| internal())?;
    Ok(Json(json!(rows)))
}
async fn check_tenant(tx: &mut sqlx::PgConnection, id: Uuid) -> Result<(), Error> {
    sqlx::query("SELECT id FROM tenants WHERE id=$1 FOR KEY SHARE")
        .bind(id)
        .fetch_optional(tx)
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| coded(404, "tenant_not_found"))?;
    Ok(())
}
async fn create_deployment(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(v): Json<DeploymentCreate>,
) -> Result<(StatusCode, Json<Value>), Error> {
    operator(&app, &h, peer, true).await?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    check_tenant(&mut tx, v.tenant_id).await?;
    let url = api_url(&v.api_base_url, &app.settings.base_path)?;
    let row=sqlx::query_scalar(&format!("INSERT INTO deployments(id,tenant_id,api_base_url,config_revision,status,created_at,updated_at) VALUES($1,$2,$3,1,'active',now(),now()) RETURNING {DEPLOYMENT}"))
        .bind(Uuid::new_v4()).bind(v.tenant_id).bind(url).fetch_one(&mut *tx).await.map_err(|e|conflict(e,"api_base_url_conflict"))?;
    tx.commit().await.map_err(|_| internal())?;
    Ok((StatusCode::CREATED, Json(row)))
}
async fn update_deployment(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Path(id): Path<Uuid>,
    Json(v): Json<DeploymentPatch>,
) -> Result<Json<Value>, Error> {
    operator(&app, &h, peer, true).await?;
    let mut tx = app.db.begin().await.map_err(|_| internal())?;
    if let Some(tenant) = v.tenant_id {
        check_tenant(&mut tx, tenant).await?;
    }
    let api = v
        .api_base_url
        .as_ref()
        .map(|s| api_url(s, &app.settings.base_path))
        .transpose()?;
    if let Some(status) = &v.status
        && !matches!(status.as_str(), "active" | "revoked")
    {
        return Err(validation("deployment", status));
    }
    let row=sqlx::query_scalar(&format!("UPDATE deployments SET config_revision=config_revision+((tenant_id,api_base_url,status) IS DISTINCT FROM
          (coalesce($2,tenant_id),coalesce($3,api_base_url),coalesce($4,status)))::int,tenant_id=coalesce($2,tenant_id),api_base_url=coalesce($3,api_base_url),status=coalesce($4,status),updated_at=now() WHERE id=$1 RETURNING {DEPLOYMENT}"))
        .bind(id).bind(v.tenant_id).bind(api).bind(v.status).fetch_optional(&mut *tx).await.map_err(|e|conflict(e,"api_base_url_conflict"))?.ok_or_else(||coded(404,"deployment_not_found"))?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(Json(row))
}

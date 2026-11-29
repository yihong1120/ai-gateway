use super::{Access, Error};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

fn denied(code: &'static str, message: &'static str) -> Error {
    Error::Denied(code, message)
}
// Python json.dumps(..., separators=(',', ':')) uses ASCII escapes on non-ASCII scalars.
fn workspace_id(access: &Access, request_id: &str) -> String {
    let raw = json!([access.owner, access.client, request_id]).to_string();
    format!("{:x}", Sha256::digest(ascii_json(&raw)))
}
pub(super) use company_agent::bound_reads::ascii_json;
pub async fn grant(db: &mut PgConnection, access: &Access) -> Result<String, Error> {
    let first = sqlx::query_as::<_, (bool, String, f64)>(
        "SELECT enabled,revision,updated FROM mcp_grants WHERE owner=$1 AND client=$2",
    )
    .bind(&access.owner)
    .bind(&access.client)
    .fetch_optional(&mut *db)
    .await?;
    let (enabled, revision, updated) = match first {
        Some(existing) => existing,
        None => {
            sqlx::query("INSERT INTO mcp_grants (owner,client,enabled,revision,updated) VALUES ($1,$2,true,$3,extract(epoch from now())) ON CONFLICT DO NOTHING")
                .bind(&access.owner).bind(&access.client).bind(Uuid::new_v4().simple().to_string()).execute(&mut *db).await?;
            sqlx::query_as(
                "SELECT enabled,revision,updated FROM mcp_grants WHERE owner=$1 AND client=$2",
            )
            .bind(&access.owner)
            .bind(&access.client)
            .fetch_one(&mut *db)
            .await?
        }
    };
    if !enabled {
        return Err(denied(
            "grant_revoked",
            "公司 MCP 存取已撤回，請在帳號與連線重新授權。",
        ));
    }
    if updated + 30.0 * 86400.0 <= super::now() as f64 {
        return Err(denied(
            "grant_expired",
            "公司資源授權已到期，請在帳號與連線恢復授權。",
        ));
    }
    Ok(revision)
}

pub async fn rate(db: &PgPool, owner: &str) -> Result<(), Error> {
    let count:i32=sqlx::query_scalar("INSERT INTO mcp_request_limits VALUES($1,$2,1) ON CONFLICT(owner) DO UPDATE SET window_start=excluded.window_start,attempts=CASE WHEN mcp_request_limits.window_start=excluded.window_start THEN mcp_request_limits.attempts+1 ELSE 1 END RETURNING attempts")
        .bind(owner).bind((super::now()/60) as i64).fetch_one(db).await?;
    if count > 60 {
        return Err(denied("rate_limited", "公司資源查詢過於頻繁，請稍後再試。"));
    }
    Ok(())
}

pub async fn workspace(db: &mut PgConnection, access: &Access, id: &str) -> Result<Value, Error> {
    workspace_for_operation(db, access, id, false).await
}
pub(super) async fn workspace_for_operation(
    db: &mut PgConnection,
    access: &Access,
    id: &str,
    confirmed: bool,
) -> Result<Value, Error> {
    let revision = grant(db, access).await?;
    let row:Option<(String,String,f64)>=sqlx::query_as("SELECT grant_revision,snapshot,expires FROM mcp_workspaces WHERE owner=$1 AND subject=$2 AND client=$3 AND id=$4")
        .bind(&access.owner).bind(&access.subject).bind(&access.client).bind(id).fetch_optional(db).await?;
    let (prior, snapshot, _) = row
        .filter(|r| confirmed || r.2 > super::now() as f64)
        .ok_or_else(|| {
            denied(
                "workspace_expired",
                "工作空間不存在、已過期或不屬於目前帳號。",
            )
        })?;
    if prior != revision {
        return Err(denied(
            "grant_changed",
            "存取授權已變更，請建立新工作空間。",
        ));
    }
    serde_json::from_str(&snapshot).map_err(|_| Error::Unavailable)
}

pub(super) async fn lock(db: &mut PgConnection, schema: &str) -> Result<(), Error> {
    let hash = Sha256::digest(format!("{schema}:mutations"));
    let lock = i64::from_be_bytes(hash[..8].try_into().unwrap());
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(lock)
        .execute(db)
        .await?;
    Ok(())
}
pub async fn prepare(
    db: &PgPool,
    eip: &PgPool,
    schema: &str,
    access: &Access,
    request_id: &str,
) -> Result<Value, Error> {
    let identifier = workspace_id(access, request_id);
    let mut tx = db.begin().await?;
    lock(&mut tx, schema).await?;
    let revision = grant(&mut tx, access).await?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM mcp_workspaces WHERE id=$1)")
        .bind(&identifier)
        .fetch_one(&mut *tx)
        .await?;
    if !exists {
        let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM mcp_workspaces WHERE owner=$1 AND expires>extract(epoch from now())").bind(&access.owner).fetch_one(&mut *tx).await?;
        if count >= 20 {
            return Err(denied(
                "workspace_limit",
                "本人的資源工作空間過多，請稍後建立。",
            ));
        }
        let revisions: Vec<String> = sqlx::query_scalar(
            "SELECT revision FROM nas_bindings WHERE owner=$1 AND usable ORDER BY binding_id",
        )
        .bind(&access.owner)
        .fetch_all(&mut *tx)
        .await?;
        let generation: Option<String> =
            sqlx::query_scalar("SELECT generation FROM accounts WHERE owner=$1")
                .bind(&access.owner)
                .fetch_optional(eip)
                .await?;
        let snapshot = json!({"nas_revisions":revisions,"eip_generation":generation}).to_string();
        sqlx::query("INSERT INTO jobs(id,owner,status,result,created) VALUES($1,$2,'running','{}',extract(epoch from now()))")
            .bind(&identifier).bind(&access.owner).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO mcp_workspaces(id,owner,subject,client,grant_revision,snapshot,expires) VALUES($1,$2,$3,$4,$5,$6,extract(epoch from now())+3600)")
            .bind(&identifier).bind(&access.owner).bind(&access.subject).bind(&access.client).bind(revision).bind(snapshot).execute(&mut *tx).await?;
    }
    let current = workspace(&mut tx, access, &identifier).await?;
    tx.commit().await?;
    Ok(
        json!({"workspace":identifier,"nas_accounts":current["nas_revisions"].as_array().ok_or(Error::Unavailable)?.len(),"eip_saved":current["eip_generation"].as_str().is_some_and(|v|!v.is_empty()),"resource_mode":"all_owned_bindings"}),
    )
}

pub async fn artifact(
    db: &PgPool,
    origin: &str,
    access: &Access,
    workspace_id: &str,
    id: &str,
) -> Result<Value, Error> {
    let mut tx = db.begin().await?;
    workspace(&mut tx, access, workspace_id).await?;
    let row:Option<(String,String,Vec<u8>)>=sqlx::query_as("SELECT name,sha,data FROM artifacts a WHERE a.owner=$1 AND a.id=$2 AND (a.job=$3 OR EXISTS(SELECT 1 FROM mcp_operations o WHERE o.owner=a.owner AND o.client=$4 AND o.workspace=$3 AND o.web_job=a.job))").bind(&access.owner).bind(id).bind(workspace_id).bind(&access.client).fetch_optional(&mut *tx).await?;
    let (name, sha, bytes) =
        row.ok_or_else(|| denied("artifact_unavailable", "成果不屬於本人本次資源工作。"))?;
    if format!("{:x}", Sha256::digest(bytes)) != sha {
        return Err(Error::Unavailable);
    }
    tx.commit().await?;
    Ok(json!({"name":name,"sha256":sha,"download_url":format!("{origin}/agents/artifacts/{id}")}))
}

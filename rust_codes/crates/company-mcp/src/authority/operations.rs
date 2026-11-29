//! Persist prepared operations separately from the browser-authorized queue submission.
use super::{store, Access, Authority, Error};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use std::collections::HashSet;

pub(super) const NO_OPERATION: Error =
    Error::Denied("operation_unavailable", "操作不存在或不屬於本人。");

pub(super) struct Operation {
    pub client: String,
    pub workspace: String,
    pub payload: Value,
    pub job: Option<String>,
}
pub(super) async fn load(db: &mut PgConnection, owner: &str, id: &str) -> Result<Operation, Error> {
    let row: Option<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT client,workspace,payload,web_job FROM mcp_operations WHERE id=$1 AND owner=$2",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(db)
    .await?;
    let (client, workspace, payload, job) = row.ok_or(NO_OPERATION)?;
    Ok(Operation {
        client,
        workspace,
        payload: serde_json::from_str(&payload).map_err(|_| Error::Unavailable)?,
        job,
    })
}

/// This checksum is shared with Python json.dumps(sort_keys=True, ensure_ascii=True).
pub(super) use company_agent::bound_reads::json_text;

pub(super) fn canonical(value: &Value) -> String {
    store::ascii_json(&json_text(value))
}

pub(super) async fn context(
    eip: &PgPool,
    ack: bool,
    db: &mut PgConnection,
    access: &Access,
    id: &str,
) -> Result<Value, Error> {
    let snapshot = store::workspace(db, access, id).await?;
    check_generation(eip, ack, access, &snapshot).await?;
    Ok(snapshot)
}
async fn check_generation(
    eip: &PgPool,
    ack: bool,
    access: &Access,
    snapshot: &Value,
) -> Result<(), Error> {
    if !ack {
        return Err(Error::Denied(
            "eip_transport_not_approved",
            "EIP 傳輸路徑尚未由管理員確認；NAS 不受影響。",
        ));
    }
    let generation: Option<String> =
        sqlx::query_scalar("SELECT generation FROM accounts WHERE owner=$1")
            .bind(&access.owner)
            .fetch_optional(eip)
            .await?;
    if generation.is_none() || generation.as_deref() != snapshot["eip_generation"].as_str() {
        return Err(Error::Denied(
            "binding_changed",
            "EIP 尚未保存憑證或綁定已變更，請確認後建立新工作。",
        ));
    }
    Ok(())
}

async fn check_sources(
    db: &mut PgConnection,
    access: &Access,
    id: &str,
    generation: &Value,
    handles: &Value,
) -> Result<(), Error> {
    let handles = handles.as_array().ok_or(super::invalid())?;
    let mut seen = HashSet::new();
    for h in handles {
        let handle = h
            .as_str()
            .filter(|s| {
                s.len() == 32
                    && s.bytes()
                        .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
            })
            .ok_or(super::invalid())?;
        if !seen.insert(handle) {
            return Err(super::invalid());
        }
        let kind:Option<String>=sqlx::query_scalar("SELECT COALESCE(payload::jsonb->>'kind','document') FROM eip_sources WHERE owner=$1 AND job=$2 AND handle=$3 AND revision=$4")
            .bind(&access.owner).bind(id).bind(handle).bind(generation.as_str().ok_or(Error::Unavailable)?).fetch_optional(&mut *db).await?;
        if kind.as_deref() != Some("attachment") {
            return Err(Error::Denied(
                "resource_unavailable",
                "EIP 來源不屬於本工作／目前帳號。",
            ));
        }
    }
    Ok(())
}

pub(super) async fn prepare(s: &Authority, access: &Access, args: &Value) -> Result<Value, Error> {
    let id = args["workspace"].as_str().ok_or(super::invalid())?;
    let request = args["request_id"].as_str().ok_or(super::invalid())?;
    let mut tx = s.db.begin().await?;
    store::lock(&mut tx, &s.schema).await?;
    let snapshot = context(&s.eip, s.eip_ack, &mut tx, access, id).await?;
    check_sources(
        &mut tx,
        access,
        id,
        &snapshot["eip_generation"],
        &args["handles"],
    )
    .await?;
    let payload = json!({"handles":args["handles"],"instruction":args["instruction"].as_str().unwrap_or(""),"model_profile":args["model_profile"]});
    let digest = format!("{:x}", Sha256::digest(canonical(&json!([id, payload]))));
    let old: Option<(String, String)> = sqlx::query_as(
        "SELECT id,digest FROM mcp_operations WHERE owner=$1 AND client=$2 AND request_id=$3",
    )
    .bind(&access.owner)
    .bind(&access.client)
    .bind(request)
    .fetch_optional(&mut *tx)
    .await?;
    let op = if let Some((prior, prior_digest)) = old {
        if digest != prior_digest {
            return Err(Error::Denied(
                "request_changed",
                "此請求識別已用於其他內容，請另建操作。",
            ));
        }
        prior
    } else {
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM mcp_operations o WHERE owner=$1 AND web_job IS NULL AND EXISTS(SELECT FROM mcp_workspaces w WHERE w.id=o.workspace AND w.expires>extract(epoch from now()))")
            .bind(&access.owner).fetch_one(&mut *tx).await?;
        if count >= 20 {
            return Err(Error::Denied(
                "operation_limit",
                "待確認操作過多，請先處理既有操作。",
            ));
        }
        let op = uuid::Uuid::new_v4().simple().to_string();
        sqlx::query("INSERT INTO mcp_operations(id,owner,client,workspace,request_id,digest,payload,web_job,created) VALUES($1,$2,$3,$4,$5,$6,$7,NULL,extract(epoch from now()))")
            .bind(&op).bind(&access.owner).bind(&access.client).bind(id).bind(request).bind(&digest).bind(payload.to_string()).execute(&mut *tx).await?;
        op
    };
    tx.commit().await?;
    Ok(
        json!({"operation":op,"status":"awaiting_personal_confirmation","model_called":false,"confirmation_url":format!("{}/agents/mcp?operation={op}",s.cfg.origin)}),
    )
}

pub(super) async fn submit(
    s: &Authority,
    owner: &str,
    subject: &str,
    id: &str,
) -> Result<String, Error> {
    let mut tx = s.db.begin().await?;
    store::lock(&mut tx, &s.schema).await?;
    let op = load(&mut tx, owner, id).await?;
    if let Some(job) = op.job {
        return Ok(job);
    }
    if s.adapter.is_none() && !s.analysis_ready(&mut tx).await? {
        return Err(Error::Unavailable);
    }
    if !s.cfg.clients.contains(&op.client) {
        return Err(Error::Denied("client_not_allowed", "此公司工具已停用。"));
    }
    let access = Access {
        owner: owner.into(),
        subject: subject.into(),
        client: op.client.clone(),
        expires: 0,
        issuer: s.cfg.issuer.clone(),
        resource: s.cfg.resource.clone(),
    };
    let snapshot = context(&s.eip, s.eip_ack, &mut tx, &access, &op.workspace).await?;
    check_sources(
        &mut tx,
        &access,
        &op.workspace,
        &snapshot["eip_generation"],
        &op.payload["handles"],
    )
    .await?;
    let (all,own):(i64,i64)=sqlx::query_as("SELECT count(*),count(*) FILTER(WHERE owner=$1) FROM web_jobs WHERE status IN ('queued','running')").bind(owner).fetch_one(&mut *tx).await?;
    if all >= s.max_pending || own >= s.max_pending_per_user {
        return Err(Error::Denied(
            "queue_full",
            "待處理工作已達上限，請等待完成或取消部分工作。",
        ));
    }
    let mut payload = op.payload;
    payload["operation"] = json!("mcp_analysis");
    payload["workspace"] = json!(op.workspace);
    payload["mcp_client"] = json!(op.client);
    payload["nas_binding_revisions"] = snapshot["nas_revisions"].clone();
    payload["eip_binding_revision"] = snapshot["eip_generation"].clone();
    let digest = format!("{:x}", Sha256::digest(canonical(&payload)));
    let job = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO web_jobs(id,owner,subject,chat,request_id,request_hash,status,payload,progress,created,kind) VALUES($1,$2,$3,$4,$5,$6,'queued',$7,'本人已確認，等待公文分析',extract(epoch from now()),'mcp_analysis')")
        .bind(&job).bind(owner).bind(subject).bind(format!("mcp:{}",op.client)).bind(id).bind(digest).bind(payload.to_string()).execute(&mut *tx).await?;
    sqlx::query("UPDATE mcp_operations SET web_job=$1 WHERE id=$2 AND owner=$3")
        .bind(&job)
        .bind(id)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(job)
}

pub(super) async fn status(s: &Authority, access: &Access, id: &str) -> Result<Value, Error> {
    let mut tx = s.db.begin().await?;
    let op = load(&mut tx, &access.owner, id).await?;
    if op.client != access.client {
        return Err(NO_OPERATION);
    }
    let snapshot =
        store::workspace_for_operation(&mut tx, access, &op.workspace, op.job.is_some()).await?;
    check_generation(&s.eip, s.eip_ack, access, &snapshot).await?;
    tx.commit().await?;
    let Some(job) = op.job else {
        return Ok(
            json!({"status":"awaiting_personal_confirmation","operation":id,"confirmation_url":format!("{}/agents/mcp?operation={id}",s.cfg.origin)}),
        );
    };
    let result = company_agent::queue_view::jobs(&s.db, &access.owner, Some(&job))
        .await
        .map_err(|_| Error::Unavailable)?
        .into_iter()
        .next()
        .ok_or(NO_OPERATION)?;
    if result["kind"] != "mcp_analysis" {
        return Err(NO_OPERATION);
    }
    Ok(json!({"operation":id,"job":result,"workspace_url":format!("{}/agents",s.cfg.origin)}))
}

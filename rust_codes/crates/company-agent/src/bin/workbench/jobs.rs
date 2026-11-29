use super::*;
use company_agent::{
    source_snapshots::{namespace, Snapshot},
    work_inputs::{billing_ready, nas_check, revisions},
};
use company_netask::AccountStore;
use sqlx::{Postgres, Row, Transaction};
use std::path::PathBuf;

type Tx<'a> = Transaction<'a, Postgres>;
#[derive(Clone)]
pub(crate) struct Settings {
    host_db: Option<PgPool>,
    billable: bool,
    pub(super) limits: (i64, i64),
    pub(super) metrics: capacity::Settings,
    lock: i64,
    source_root: Option<PathBuf>,
    namespace: String,
    pub(super) nas_key: Option<PathBuf>,
    pub(super) nas_url: String,
    pub(super) eip: Option<AccountStore>,
}
impl Settings {
    pub(crate) async fn from_env(schema: &str, has_eip: bool) -> Result<Self> {
        let db = env::var("DATABASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|s| PgPoolOptions::new().max_connections(3).connect_lazy(&s))
            .transpose()?;
        let config = env::var_os("COMPANY_AGENT_CONFIG")
            .map(std::fs::read)
            .transpose()?
            .map(|b| serde_json::from_slice::<Value>(&b))
            .transpose()?
            .unwrap_or(Value::Null);
        let limits = (
            config["max_pending_jobs"].as_i64().unwrap_or(500),
            config["max_pending_per_user"].as_i64().unwrap_or(20),
        );
        anyhow::ensure!(limits.0 > 0 && limits.1 > 0, "invalid work queue limits");
        let data = env::var_os("DATA_DIR").map(PathBuf::from);
        anyhow::ensure!(
            data.as_ref().is_none_or(|d| d.is_absolute()),
            "DATA_DIR must be absolute"
        );
        let hash = Sha256::digest(format!("{schema}:mutations"));
        Ok(Self {
            metrics: capacity::Settings::load()?,
            host_db: db,
            billable: billing_ready(
                &env::var("OPENAI_API_BASE_URLS").unwrap_or_default(),
                &env::var("OPENAI_API_KEYS").unwrap_or_default(),
            ),
            limits,
            lock: i64::from_be_bytes(hash[..8].try_into()?),
            namespace: namespace(&env::var("COMPANY_AGENT_DATABASE_URL")?, schema)?,
            nas_key: data.as_ref().map(|p| p.join("company_agent/nas.key")),
            nas_url: env::var("COMPANY_AGENT_NAS_URL").unwrap_or_default(),
            source_root: data.map(|p| p.join("company_agent_sources")),
            eip: if has_eip {
                Some(AccountStore::from_env().await?)
            } else {
                None
            },
        })
    }
    #[cfg(test)]
    pub(crate) fn fixture(db: PgPool, root: PathBuf) -> Self {
        Self {
            metrics: capacity::Settings::default(),
            host_db: Some(db),
            billable: true,
            limits: (500, 20),
            lock: 11341,
            source_root: Some(root),
            namespace: "test".into(),
            nas_key: None,
            nas_url: String::new(),
            eip: None,
        }
    }
    async fn subject(&self, owner: &str) -> Api<String> {
        if !self.billable {
            return Err(Failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "一般使用者 LiteLLM 的位址與金鑰必須一起設定。",
            ));
        }
        // Read the canonical host mapping after the HTTP session check. Duplicate or stale subjects cannot authorize billed work.
        let sql = r#"SELECT u.oauth::jsonb #>> '{oidc,sub}' FROM "user" u
            WHERE u.id=$1 AND u.role IN ('user','admin') AND (SELECT count(*) FROM "user" x
            WHERE x.oauth::jsonb #>> '{oidc,sub}'=u.oauth::jsonb #>> '{oidc,sub}')=1"#;
        let subject: Option<String> = sqlx::query_scalar(sql)
            .bind(owner)
            .fetch_optional(self.host_db.as_ref().ok_or(HOST)?)
            .await
            .map_err(|_| HOST)?
            .flatten();
        subject
            .filter(|s| !s.trim().is_empty() && s.trim() == s && s.chars().count() <= 255)
            .ok_or(Failure(StatusCode::FORBIDDEN, "無法確認本人計費身分。"))
    }
    pub(crate) async fn lock(&self, tx: &mut Tx<'_>) -> Api<()> {
        let start = std::time::Instant::now();
        let acquired = sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(self.lock)
            .execute(&mut **tx)
            .await;
        self.metrics.record(start.elapsed(), acquired.is_ok());
        acquired.map(|_| ()).map_err(|_| DB)
    }
    async fn capacity(&self, tx: &mut Tx<'_>, owner: &str) -> Api<()> {
        let (all,owned):(i64,i64)=sqlx::query_as("SELECT count(*), count(*) FILTER (WHERE owner=$1) FROM web_jobs WHERE status IN ('queued','running')").bind(owner).fetch_one(&mut **tx).await.map_err(|_|DB)?;
        if all >= self.limits.0 {
            return Err(invalid("工作佇列已滿，請稍後再送。"));
        }
        if owned >= self.limits.1 {
            return Err(invalid(
                "本人的待處理工作已達上限，請等待完成或取消部分工作。",
            ));
        }
        Ok(())
    }
}
async fn job(s: &App, h: &HeaderMap, owner: &str, key: &str) -> Api<Json<Value>> {
    Ok(Json(
        s.jobs(owner, Some(key), h).await?.pop().ok_or(MISSING)?,
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resume {
    decision: Option<Value>,
}
pub(super) async fn resume(
    State(s): State<App>,
    Path(key): Path<String>,
    h: HeaderMap,
    body: Bytes,
) -> Api<Json<Value>> {
    let owner = s.owner(&h).await?;
    action(&s, &h)?;
    let req: Resume =
        serde_json::from_slice(&body).map_err(|_| invalid("不接受額外身分或執行參數。"))?;
    let sub = s.workbench.subject(&owner).await?;
    let mut tx = s.db.begin().await.map_err(|_| DB)?;
    s.workbench.lock(&mut tx).await?;
    let row=sqlx::query("SELECT w.kind,w.subject,w.status,w.payload::jsonb,j.result::jsonb AS result FROM web_jobs w LEFT JOIN jobs j ON j.id=w.engine_job AND j.owner=w.owner WHERE w.id=$1 AND w.owner=$2 FOR UPDATE OF w").bind(&key).bind(&owner).fetch_optional(&mut *tx).await.map_err(|_|DB)?.ok_or(MISSING)?;
    let kind: &str = row.get("kind");
    let billed: &str = row.get("subject");
    let status: &str = row.get("status");
    if kind != "company" {
        return Err(invalid("公文工作不自動重播；請另送新訊息重新處理。"));
    }
    if billed != sub {
        return Err(invalid("計費身分已變更，不能恢復。"));
    }
    if !matches!(status, "queued" | "running") {
        let current = row
            .get::<Option<Value>, _>("result")
            .ok_or(invalid("此工作尚無可恢復節點，請另送新工作。"))?;
        if current
            .get("graph_version")
            .is_some_and(|v| v.as_i64() != Some(31))
        {
            return Err(invalid(
                "此工作建立於更新前，請另開新工作；原有成果仍可下載。",
            ));
        }
        if current["resumable"] != true {
            return Err(invalid("此工作已結束，請使用接續修改建立新工作。"));
        }
        if status == "awaiting_approval" {
            let choice = req
                .decision
                .as_ref()
                .and_then(Value::as_object)
                .filter(|o| {
                    o.len() == 2
                        && o.get("proposal_id").is_some_and(Value::is_string)
                        && matches!(
                            o.get("decision").and_then(Value::as_str),
                            Some("approve" | "reject")
                        )
                })
                .ok_or(invalid("請明確核准或拒絕待確認提案。"))?;
            if !current["proposals"]
                .as_array()
                .is_some_and(|a| a.iter().any(|p| p["proposal_id"] == choice["proposal_id"]))
            {
                return Err(invalid("提案已失效。"));
            }
        } else if req.decision.is_some() {
            return Err(invalid("此工作沒有等待中的存檔提案。"));
        }
        s.workbench.capacity(&mut tx, &owner).await?;
        let mut payload: Value = row.get("payload");
        if !payload.is_object() {
            return Err(DB);
        }
        payload["operation"] = json!("resume");
        payload["decision"] = json!(req.decision);
        sqlx::query("UPDATE web_jobs SET payload=$3,status='queued',progress='等待恢復',error_code=NULL,cancel_requested=FALSE WHERE id=$1 AND owner=$2").bind(&key).bind(&owner).bind(payload.to_string()).execute(&mut *tx).await.map_err(|_|DB)?;
    }
    tx.commit().await.map_err(|_| DB)?;
    job(&s, &h, &owner, &key).await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Followup {
    instruction: String,
    request_id: String,
}
pub(super) async fn followup(
    State(s): State<App>,
    Path(key): Path<String>,
    h: HeaderMap,
    body: Bytes,
) -> Api<Json<Value>> {
    let owner = s.owner(&h).await?;
    action(&s, &h)?;
    let req: Followup = serde_json::from_slice(&body).map_err(|_| invalid("接續修改欄位不符。"))?;
    let request_id = uuid::Uuid::parse_str(&req.request_id)
        .map_err(|_| invalid("接續修改請求識別碼無效。"))?
        .to_string();
    if req.instruction.trim().is_empty() || req.instruction.chars().count() > 10000 {
        return Err(invalid("請輸入 10000 字以內的工作指令。"));
    }
    let sub = s.workbench.subject(&owner).await?;
    let generation = match &s.catalog {
        Some(c) => c.account_generation(&owner).await.map_err(|_| DB)?,
        None => None,
    };
    let mut tx = s.db.begin().await.map_err(|_| DB)?;
    s.workbench.lock(&mut tx).await?;
    let row=sqlx::query("SELECT chat,kind,status,subject,payload::jsonb FROM web_jobs WHERE id=$1 AND owner=$2 FOR SHARE").bind(&key).bind(&owner).fetch_optional(&mut *tx).await.map_err(|_|DB)?.ok_or(MISSING)?;
    if row.get::<&str, _>("kind") != "company" {
        return Err(invalid("請回公文聊天另送新訊息；未重播既有公文工作。"));
    }
    let chat: &str = row.get("chat");
    if row.get::<&str, _>("subject") != sub
        || !matches!(
            row.get::<&str, _>("status"),
            "done" | "partial" | "error" | "needs_input" | "blocked" | "interrupted" | "cancelled"
        )
    {
        return Err(invalid(
            "僅能引用同一聊天室、同一計費身分且已停止的本人工作。",
        ));
    }
    let hash = format!(
        "{:x}",
        Sha256::digest(format!(
            "[{}, [{}], [], []]",
            json!(&req.instruction),
            json!(&key)
        ))
    );
    let old: Value = row.get("payload");
    let nas = revisions(&old);
    let prior:Option<(String,String,String)>=sqlx::query_as("SELECT id,request_hash,subject FROM web_jobs WHERE owner=$1 AND chat=$2 AND (request_id=$3 OR $3=ANY(request_aliases))").bind(&owner).bind(chat).bind(&request_id).fetch_optional(&mut *tx).await.map_err(|_|DB)?;
    let existing = if let Some((id, digest, billed)) = prior {
        if digest != hash || billed != sub {
            return Err(invalid("同一訊息內容或計費身分已變更；請另送新訊息。"));
        }
        Some(id)
    } else {
        let active:Vec<(String,Value)>=sqlx::query_as("SELECT id,payload::jsonb FROM web_jobs WHERE owner=$1 AND subject=$2 AND chat=$3 AND request_hash=$4 AND status IN ('queued','running') ORDER BY created,id").bind(&owner).bind(&sub).bind(chat).bind(&hash).fetch_all(&mut *tx).await.map_err(|_|DB)?;
        let id = active
            .into_iter()
            .find(|(_, p)| {
                revisions(p) == nas
                    && p["eip_binding_revision"] == json!(&generation)
                    && p.get("mounted_roots") == old.get("mounted_roots")
            })
            .map(|(id, _)| id);
        if let Some(ref id) = id {
            sqlx::query(
                "UPDATE web_jobs SET request_aliases=array_append(request_aliases,$2) WHERE id=$1",
            )
            .bind(id)
            .bind(&request_id)
            .execute(&mut *tx)
            .await
            .map_err(|_| DB)?;
        }
        id
    };
    if let Some(id) = existing {
        tx.commit().await.map_err(|_| DB)?;
        return job(&s, &h, &owner, &id).await;
    }
    s.workbench.capacity(&mut tx, &owner).await?;
    if old["eip_binding_revision"].is_string() && old["eip_binding_revision"] != json!(&generation)
    {
        return Err(invalid("歷史工作的 EIP 帳號已解除或變更，請另開聊天室。"));
    }
    for rev in &nas {
        let bytes=sqlx::query_scalar("SELECT ciphertext FROM nas_bindings WHERE owner=$1 AND revision=$2 AND usable FOR SHARE").bind(&owner).bind(rev).fetch_optional(&mut *tx).await.map_err(|_|DB)?.ok_or(invalid("NAS 綁定已解除、變更或失效；請重新綁定並另開工作。"))?;
        nas_check(
            s.workbench.nas_key.as_ref().ok_or(DB)?,
            &s.workbench.nas_url,
            &owner,
            rev,
            bytes,
        )
        .map_err(|e| {
            Failure(
                StatusCode::from_u16(e.0).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                e.1,
            )
        })?;
    }
    let mut payload = json!({"instruction":req.instruction,"references":[key],"conversation":[],"manifest":[],"operation":"run","nas_binding_revision":if nas.len()==1 {nas.first()}else{None},"nas_binding_revisions":nas,"eip_binding_revision":generation});
    if let Some(prior) = old.get("mounted_roots") {
        let current = company_agent::mounted_folders::submission_pins(&owner)
            .await
            .map_err(|_| DB)?;
        let pins = prior.as_object().ok_or(DB)?;
        if !pins
            .iter()
            .all(|(name, hash)| current.get(name) == Some(hash))
        {
            return Err(invalid("歷史工作的資料夾授權已變更，請另開新工作。"));
        }
        payload["mounted_roots"] = prior.clone();
    }

    let root = s.workbench.source_root.clone().ok_or(DB)?;
    let namespace = s.workbench.namespace.clone();
    let snap =
        tokio::task::spawn_blocking(move || Snapshot::prepare(&root, &root, &namespace, &[]))
            .await
            .map_err(|_| DB)?
            .map_err(|_| DB)?;
    let registered=sqlx::query("INSERT INTO web_jobs(id,owner,subject,chat,request_id,request_hash,status,payload,progress,created) VALUES($1,$2,$3,$4,$5,$6,'queued',$7,'等待執行',extract(epoch from clock_timestamp()))").bind(&snap.id).bind(&owner).bind(&sub).bind(chat).bind(request_id).bind(hash).bind(payload.to_string()).execute(&mut *tx).await;
    if registered.is_err() {
        snap.discard();
        return Err(DB);
    }
    tx.commit().await.map_err(|_| DB)?;
    snap.registered();
    job(&s, &h, &owner, &snap.id).await
}

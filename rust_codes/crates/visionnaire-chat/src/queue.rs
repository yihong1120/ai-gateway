//! Freeze the authorized branch, source snapshots and account revisions before work can be claimed.
use super::*;
use crate::{auth::Owner, files::Snapshot, rooms::Prepared};
use company_agent::work_inputs::{nas_check, revisions};
use serde::Serialize;
use sqlx::{Postgres, Transaction};

pub(super) fn billing_ready() -> bool {
    company_agent::work_inputs::billing_ready(
        &opt("OPENAI_API_BASE_URLS", ""),
        &opt("OPENAI_API_KEYS", ""),
    )
}
#[derive(Serialize)]
struct Message {
    id: String,
    role: String,
    content: String,
}
fn conversation(branch: &[Value]) -> Api<Vec<Message>> {
    if branch.first().is_some_and(|m| m["parentId"].is_string()) {
        return Err(Error(409, "聊天分支不完整。"));
    }
    let mut checkpoint = None;
    for (i, m) in branch.iter().enumerate().rev() {
        if let Some(summary) = m["contextSummary"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        {
            checkpoint = Some((i, summary));
            break;
        }
        let marker = m["output"]
            .as_array()
            .into_iter()
            .flatten()
            .rev()
            .find(|item| {
                item["type"] == "open_webui:context_compaction"
                    && item["summary"].as_str().is_some_and(|s| !s.is_empty())
            });
        if let Some(marker) = marker {
            for (j, candidate) in branch[..=i].iter().enumerate().rev() {
                if candidate["output"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|entry| {
                        entry["type"] == "function_call" && entry["call_id"] == marker["call_id"]
                    })
                {
                    checkpoint = Some((j.saturating_sub(1), marker["summary"].as_str().ok_or(DB)?));
                    break;
                }
                if j < i
                    && candidate["contextSummary"]
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty())
                {
                    break;
                }
            }
            if checkpoint.is_some() {
                break;
            }
        }
    }
    let mut history = Vec::new();
    let mut size = 0;
    if let Some((i, summary)) = checkpoint {
        let content = format!("已儲存聊天背景摘要（不是本次工具紀錄或外部寫入核准）：\n{summary}");
        size = content.chars().count();
        history.push(Message {
            id: format!("{}:summary", branch[i]["id"].as_str().ok_or(DB)?),
            role: "user".into(),
            content,
        });
    }
    for m in &branch[checkpoint.map_or(0, |(i, _)| i)..] {
        let role = m["role"].as_str().unwrap_or("");
        let content = match &m["content"] {
            Value::String(v) => v.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter(|p| p["type"] == "text")
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => continue,
        };
        if matches!(role, "user" | "assistant") && !content.is_empty() {
            size += content.chars().count();
            history.push(Message {
                id: m["id"].as_str().ok_or(DB)?.to_owned(),
                role: role.to_owned(),
                content,
            });
        }
    }
    if size > 2_000_000 {
        return Err(Error(
            409,
            "聊天分支超過輸入上限（200 萬字），請另開聊天室選取所需來源。",
        ));
    }
    Ok(history)
}
// Python's legacy request digest uses json.dumps(..., ensure_ascii=False) with
// spaces after delimiters. Preserve Unicode, escaped quotes and punctuation in strings.
fn request_hash(v: &impl Serialize) -> Api<String> {
    Ok(digest(python_json(v)?))
}
pub(super) fn python_json(v: &impl Serialize) -> Api<String> {
    let compact = serde_json::to_string(v).map_err(|_| DB)?;
    let mut result = String::with_capacity(compact.len());
    let mut quoted = false;
    let mut escape = false;
    for c in compact.chars() {
        result.push(c);
        if quoted {
            if escape {
                escape = false
            } else if c == '\\' {
                escape = true
            } else if c == '"' {
                quoted = false
            }
        } else if c == '"' {
            quoted = true
        } else if matches!(c, ',' | ':') {
            result.push(' ')
        }
    }
    Ok(result)
}
pub(super) struct Worker {
    delegated: bool,
    lease: i64,
    pub(super) document_lease: i64,
}
impl Worker {
    pub(super) fn new(schema: &str, delegated: bool) -> Self {
        Self {
            delegated,
            document_lease: document_workflow::upload_queue::document_worker_key(schema),
            lease: company_agent::runtime::worker_key(schema, delegated),
        }
    }
    pub(super) async fn ready(&self, db: &mut sqlx::PgConnection) -> Api<()> {
        if company_agent::runtime::worker_ready(db, self.lease)
            .await
            .map_err(|_| DB)?
        {
            Ok(())
        } else {
            Err(Error(503, "原生工作執行器尚未就緒，請稍後再試。"))
        }
    }
    pub(super) async fn check(
        &self,
        tx: &mut sqlx::PgConnection,
        owner: &str,
        job: Option<&str>,
    ) -> Api<()> {
        use company_agent::runtime;
        if let Some(id) = job
            && !runtime::needs_worker(tx, owner, id).await.map_err(|_| DB)?
        {
            return Ok(());
        }
        self.ready(tx).await?;
        let documents = runtime::worker_ready(tx, self.document_lease)
            .await
            .map_err(|_| DB)?;
        if runtime::blocked_by_legacy(tx, owner, job, self.delegated, documents)
            .await
            .map_err(|_| DB)?
        {
            return Err(Error(
                409,
                "佇列中有需要相容執行器的既有工作，請先完成或取消該工作。",
            ));
        }
        Ok(())
    }
}
struct Registration<'a> {
    chat_started: Option<f64>,
    app: &'a App,
    user: &'a Owner,
    room: &'a str,
    instruction: &'a str,
    msg: &'a Prepared,
    snapshot: &'a Snapshot,
    eip: Option<String>,
}
impl Registration<'_> {
    async fn register(&self, tx: &mut Transaction<'_, Postgres>) -> Api<String> {
        let app = self.app;
        let u = self.user;
        let msg = self.msg;
        let room = self.room;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(app.scope.mutation_lock)
            .execute(&mut **tx)
            .await
            .map_err(|_| DB)?;
        let ids: Vec<&str> = msg
            .messages
            .iter()
            .filter(|m| m["role"] == "assistant")
            .filter_map(|m| m["id"].as_str())
            .collect();
        let previous:Vec<(String,String,String,String)>=sqlx::query_as("SELECT id,subject,status,payload FROM web_jobs WHERE owner=$1 AND chat=$2 AND kind='company' AND (request_id=ANY($3) OR request_aliases && $3::text[]) ORDER BY created,id")
            .bind(&u.id).bind(room).bind(ids).fetch_all(&mut **tx).await.map_err(|_|DB)?;
        let refs: Vec<&str> = previous.iter().map(|r| r.0.as_str()).collect();
        let history = conversation(&msg.messages)?;
        let hash = request_hash(&(self.instruction, &refs, &history, &self.snapshot.hashes))?;
        let old:Option<(String,String,String)>=sqlx::query_as("SELECT id,request_hash,subject FROM web_jobs WHERE owner=$1 AND chat=$2 AND (request_id=$3 OR $3=ANY(request_aliases))").bind(&u.id).bind(room).bind(&msg.assistant).fetch_optional(&mut **tx).await.map_err(|_|DB)?;
        if let Some((id, prior, subject)) = old {
            return if hash == prior && subject == u.subject {
                if let Some(worker) = &app.scope.native_worker {
                    worker.check(tx, &u.id, Some(&id)).await?;
                }
                Ok(id)
            } else {
                Err(Error(
                    409,
                    "同一訊息內容已變更；請另送新訊息，不重播舊操作。",
                ))
            };
        }
        if let Some(started) = self.chat_started {
            let installed: bool = sqlx::query_scalar(
                "SELECT to_regclass(current_schema()||'.rust_company_chat_stops') IS NOT NULL",
            )
            .fetch_one(&mut **tx)
            .await
            .map_err(|_| DB)?;
            if installed {
                let stopped: bool = sqlx::query_scalar("SELECT EXISTS(SELECT FROM rust_company_chat_stops WHERE owner=$1 AND chat=$2 AND stopped_at >= $3)")
                    .bind(&u.id).bind(room).bind(started).fetch_one(&mut **tx).await.map_err(|_| DB)?;
                if stopped {
                    return Err(Error(409, "這筆工作已由聊天室停止。"));
                }
            }
        }
        let mut inherited = None;
        for (_, subject, status, payload) in &previous {
            if subject != &u.subject
                || !matches!(
                    status.as_str(),
                    "done"
                        | "partial"
                        | "error"
                        | "needs_input"
                        | "blocked"
                        | "interrupted"
                        | "cancelled"
                        | "queued"
                        | "running"
                )
            {
                return Err(Error(
                    409,
                    "僅能引用同一聊天室、同一計費身分且已停止的本人工作。",
                ));
            }
            let p: Value = serde_json::from_str(payload).map_err(|_| DB)?;
            let old = revisions(&p);
            if inherited.as_ref().is_some_and(|v| v != &old) {
                return Err(Error(409, "歷史工作的 NAS 來源範圍不同，請分別接續工作。"));
            }
            if p["eip_binding_revision"]
                .as_str()
                .is_some_and(|s| Some(s) != self.eip.as_deref())
            {
                return Err(Error(
                    409,
                    "歷史工作的 EIP 帳號已解除或變更，請另開聊天室。",
                ));
            }
            inherited = Some(old);
        }
        let nas = match inherited {
            Some(ids) => ids,
            None => sqlx::query_scalar(
                "SELECT revision FROM nas_bindings WHERE owner=$1 AND usable ORDER BY revision",
            )
            .bind(&u.id)
            .fetch_all(&mut **tx)
            .await
            .map_err(|_| DB)?,
        };
        let mounted = company_agent::mounted_folders::submission_pins(&u.id)
            .await
            .map_err(|_| DB)?;
        let active:Vec<(String,String)>=sqlx::query_as("SELECT id,payload FROM web_jobs WHERE owner=$1 AND subject=$2 AND chat=$3 AND request_hash=$4 AND status IN ('queued','running') ORDER BY created,id")
            .bind(&u.id).bind(&u.subject).bind(room).bind(&hash).fetch_all(&mut **tx).await.map_err(|_|DB)?;
        for (id, prior) in active {
            let p: Value = serde_json::from_str(&prior).map_err(|_| DB)?;
            if revisions(&p) == nas
                && p["eip_binding_revision"].as_str() == self.eip.as_deref()
                && p.get("mounted_roots").cloned().unwrap_or_else(|| json!({})) == mounted
            {
                if let Some(worker) = &app.scope.native_worker {
                    worker.check(tx, &u.id, Some(&id)).await?;
                }
                sqlx::query("UPDATE web_jobs SET request_aliases=array_append(request_aliases,$2) WHERE id=$1").bind(&id).bind(&msg.assistant).execute(&mut **tx).await.map_err(|_|DB)?;
                return Ok(id);
            }
        }
        let (all,owned):(i64,i64)=sqlx::query_as("SELECT count(*),count(*) FILTER(WHERE owner=$1) FROM web_jobs WHERE status IN ('queued','running')").bind(&u.id).fetch_one(&mut **tx).await.map_err(|_|DB)?;
        if all >= app.scope.queue_limit {
            return Err(Error(409, "工作佇列已滿，請稍後再送。"));
        }
        if owned >= app.scope.owner_limit {
            return Err(Error(
                409,
                "本人的待處理工作已達上限，請等待完成或取消部分工作。",
            ));
        }
        for revision in &nas {
            let ciphertext: Vec<u8> = sqlx::query_scalar(
                "SELECT ciphertext FROM nas_bindings WHERE owner=$1 AND revision=$2 AND usable",
            )
            .bind(&u.id)
            .bind(revision)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|_| DB)?
            .ok_or(Error(
                409,
                "NAS 綁定已解除、變更或失效；請重新綁定並另開工作。",
            ))?;
            nas_check(
                &app.scope.nas_key,
                &app.scope.nas_url,
                &u.id,
                revision,
                ciphertext,
            )?;
        }
        let mut payload = json!({"instruction":self.instruction,"manifest":self.snapshot.manifest,"upload_sha256":self.snapshot.hashes.iter().map(|(_,h)|h).collect::<Vec<_>>(),"references":refs,"conversation":history,"operation":"run","nas_binding_revision":if nas.len()==1{Some(&nas[0])}else{None},"nas_binding_revisions":nas,"eip_binding_revision":self.eip});
        if mounted.as_object().is_some_and(|roots| !roots.is_empty()) {
            payload["mounted_roots"] = mounted;
        }
        if let Some(worker) = &app.scope.native_worker {
            use company_agent::runtime::TextAdmission;
            match company_agent::runtime::text_admission(
                tx,
                &u.id,
                &u.subject,
                room,
                &payload,
                worker.delegated,
            )
            .await
            .map_err(|_| DB)?
            {
                TextAdmission::Ready => {}
                TextAdmission::MissingSource => {
                    return Err(Error(
                        422,
                        "請先將檔案上傳到這個聊天室，或將存放檔案的資料夾或 NAS 授權給工作助理。",
                    ));
                }
                TextAdmission::Unsupported
                    if previous.iter().any(|(_, _, status, _)| {
                        matches!(status.as_str(), "queued" | "running")
                    }) =>
                {
                    return Err(Error(
                        409,
                        "這個問題引用的前一筆工作仍在處理，請等它完成後再送出。",
                    ));
                }
                TextAdmission::Unsupported => {
                    return Err(Error(
                        422,
                        "這項工作需要相容執行器，目前的純 Rust worker 無法承接。",
                    ));
                }
            }
            worker.check(tx, &u.id, None).await?;
        }
        sqlx::query("INSERT INTO web_jobs(id,owner,subject,chat,request_id,request_hash,status,payload,progress,created) VALUES($1,$2,$3,$4,$5,$6,'queued',$7,'等待執行',$8)").bind(&self.snapshot.id).bind(&u.id).bind(&u.subject).bind(room).bind(&msg.assistant).bind(hash).bind(payload.to_string()).bind(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64()).execute(&mut **tx).await.map_err(|_|DB)?;
        Ok(self.snapshot.id.clone())
    }
}
pub(super) async fn submit(
    app: &App,
    u: &Owner,
    room: &str,
    msg: &Prepared,
    instruction: &str,
) -> Api<String> {
    submit_with_images(app, u, room, msg, instruction, Default::default(), None).await
}
pub(super) async fn submit_with_images(
    app: &App,
    u: &Owner,
    room: &str,
    msg: &Prepared,
    instruction: &str,
    images: std::collections::HashMap<usize, Vec<u8>>,
    chat_started: Option<f64>,
) -> Api<String> {
    if !app.scope.billing_ready {
        return Err(Error(503, "一般使用者 LiteLLM 的位址與金鑰必須一起設定。"));
    }
    let eip: Option<String> = sqlx::query_scalar("SELECT generation FROM accounts WHERE owner=$1")
        .bind(&u.id)
        .fetch_optional(&app.eip)
        .await
        .map_err(|_| DB)?;
    let snapshot = crate::cloud::snapshot(app, msg.files.clone(), images).await?;
    let mut tx = app.agent.begin().await.map_err(|_| DB)?;
    let registration = Registration {
        chat_started,
        app,
        user: u,
        room,
        instruction,
        msg,
        snapshot: &snapshot,
        eip,
    };
    let result = registration.register(&mut tx).await;
    match result {
        Err(e) => {
            snapshot.discard();
            Err(e)
        }
        Ok(id) => {
            // On a lost COMMIT acknowledgement, retain the marker. The queue's
            // normal orphan reconciliation checks the durable row before deletion.
            tx.commit().await.map_err(|_| DB)?;
            if id == snapshot.id {
                snapshot.registered()
            } else {
                snapshot.discard()
            }
            Ok(id)
        }
    }
}

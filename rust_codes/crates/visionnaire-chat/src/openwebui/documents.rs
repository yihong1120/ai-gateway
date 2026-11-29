//! Submit only the user's saved turn and authoritative WebUI file records.
use super::{DOCUMENT, pipe};
use crate::*;
use document_workflow::{
    document_policy::UploadPolicy, photos, source_groups, upload_queue::UploadQueue,
};

const ATTACHMENT: Error = Error(422, "本次附件不存在、非本人所有或格式不支援，未開始處理。");
pub(super) async fn policy(app: &App, owner: &str) -> Api<UploadPolicy> {
    UploadPolicy::load(&app.host, owner)
        .await
        .map_err(|_| Error(403, "公文處理設定或授權已失效。"))
}
pub(super) async fn ready(app: &App) -> Api<()> {
    let worker = app
        .scope
        .native_worker
        .as_ref()
        .ok_or(Error(503, "公文執行器尚未就緒。"))?;
    let mut db = app.agent.acquire().await.map_err(|_| DB)?;
    if !company_agent::runtime::worker_ready(&mut db, worker.document_lease)
        .await
        .map_err(|_| DB)?
    {
        return Err(Error(503, "公文執行器尚未就緒。"));
    }
    Ok(())
}
pub(super) async fn submit(app: &App, turn: &pipe::Turn) -> Api<Option<Uuid>> {
    auth::granted_model(app, auth::saved_user(app, &turn.owner).await?, DOCUMENT).await?;
    let settings = policy(app, &turn.owner).await?;
    let mut tx = app.host.begin().await.map_err(|_| DB)?;
    let (head, _, current) = pipe::saved_turn(&mut tx, turn).await?;
    // The background worker must be able to re-authorise the same parent branch
    // after the originating HTTP request has gone away.
    let reply:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM chat_message WHERE chat_id=$1 AND id=$1||'-'||$2 AND role='assistant' AND parent_id=$3) OR EXISTS(SELECT FROM chat WHERE id=$1 AND user_id=$4 AND chat::jsonb#>ARRAY['history','messages',$2] @> jsonb_build_object('role','assistant','parentId',$3::text))").bind(&turn.chat).bind(&turn.message).bind(&head).bind(&turn.owner).fetch_one(&mut *tx).await.map_err(|_|DB)?;
    if !reply {
        return Err(Error(422, "請先儲存本次公文對話，再重新送出。"));
    }
    let (instruction, ids, images) = pipe::inputs(&current, true)?;
    if !images.is_empty() {
        return Err(ATTACHMENT);
    }
    let mut records: Vec<(String,String,Option<String>,String)>=sqlx::query_as(
        "SELECT id,filename,coalesce(nullif(to_jsonb(f)->>'hash',''),meta::jsonb->>'file_hash'),coalesce(meta::jsonb->>'content_type','') FROM file f WHERE user_id=$1 AND id=ANY($2) AND path IS NOT NULL ORDER BY array_position($2::text[],id)"
    ).bind(&turn.owner).bind(&ids).fetch_all(&mut *tx).await.map_err(|_|DB)?;
    if records.len() != ids.len() {
        return Err(ATTACHMENT);
    }
    tx.commit().await.map_err(|_| DB)?;
    let prior:Option<(String,String)>=sqlx::query_as("SELECT id,payload FROM web_jobs WHERE owner=$1 AND chat=$2 AND kind='document' AND (request_id=$3 OR $3=ANY(request_aliases))")
        .bind(&turn.owner).bind(&turn.chat).bind(&turn.message).fetch_optional(&app.agent).await.map_err(|_|DB)?;
    let mut payload = if records.is_empty() {
        // A replay remains bound to its original generation even after the worker consumed it.
        if let Some((id, raw)) = &prior {
            let old: Value = serde_json::from_str(raw).map_err(|_| DB)?;
            if old["operation"] != "document_continuation" || old["instruction"] != instruction {
                return Err(Error(409, "同一訊息的公文工作已變更。"));
            }
            return Ok(Some(Uuid::parse_str(id).map_err(|_| DB)?));
        }
        let pending:Option<(i64,String)>=sqlx::query_as("SELECT generation,fingerprint FROM pending_clarifications WHERE owner=$1 AND chat=$2 AND expires_at>extract(epoch FROM clock_timestamp())").bind(&turn.owner).bind(&turn.chat).fetch_optional(&app.eip).await.map_err(|_|DB)?;
        let Some((generation, fingerprint)) = pending else {
            return Ok(None);
        };
        json!({"operation":"document_continuation","sources":[],"valves":settings.valves,"content_hash":settings.revision,"generation":generation,"fingerprint":fingerprint,"instruction":instruction})
    } else {
        let names = records.iter().map(|r| r.1.clone()).collect::<Vec<_>>();
        let kinds = records
            .iter()
            .map(|(_, name, _, mime)| {
                let suffix = name
                    .rsplit_once('.')
                    .map(|(_, s)| format!(".{}", s.to_lowercase()))
                    .unwrap_or_default();
                source_groups::source_kind(&suffix, &mime.to_lowercase()).map(str::to_owned)
            })
            .collect::<Vec<_>>();
        let (_, admitted) = source_groups::admit(
            &kinds,
            settings.valves["max_batch_pdf_count"]
                .as_u64()
                .unwrap_or(50) as usize,
            settings.valves["max_image_count"]
                .as_u64()
                .unwrap_or(50)
                .min(settings.valves["max_ocr_pages"].as_u64().unwrap_or(50)) as usize,
        )
        .map_err(|_| ATTACHMENT)?;
        if admitted.len() != records.len() {
            return Err(ATTACHMENT);
        }
        let previous = prior
            .as_ref()
            .map(|(_, s)| serde_json::from_str::<Value>(s))
            .transpose()
            .map_err(|_| DB)?;
        let historical = previous.as_ref().filter(|v| {
            v["content_hash"]
                .as_str()
                .is_some_and(|s| settings.accepts_revision(s))
                && v["operation"] == "document"
                && v["valves"] == settings.valves
        });
        for (id, name, hash, _) in &mut records {
            if hash.is_none() {
                // A previously registered null hash is part of the historical identity.
                if historical.is_some_and(|v| {
                    v["sources"].as_array().is_some_and(|a| {
                        a.iter().any(|s| {
                            s["id"] == id.as_str()
                                && s["name"] == name.as_str()
                                && s["hash"].is_null()
                        })
                    })
                }) {
                    continue;
                }
                let file = document_workflow::webui_outputs::owned_source(
                    &app.host,
                    &app.uploads,
                    &turn.owner,
                    id,
                    100 * 1024 * 1024,
                )
                .await
                .map_err(|_| ATTACHMENT)?;
                if file.name != *name {
                    return Err(ATTACHMENT);
                }
                *hash = Some(file.sha256);
            }
        }
        let revision = historical.map_or(settings.revision.as_str(), |v| {
            v["content_hash"].as_str().unwrap()
        });
        let sources = photos::natural_order(&names)
            .into_iter()
            .map(|i| {
                let (id, name, hash, _) = &records[i];
                json!({"id":id,"name":name,"hash":hash})
            })
            .collect::<Vec<_>>();
        json!({"operation":"document","sources":sources,"valves":settings.valves,"content_hash":revision})
    };
    payload.sort_all_objects();
    let encoded = queue::python_json(&payload)?;
    let queue = UploadQueue::from_pool(app.agent.clone(), app.scope.mutation_lock);
    let mut tx = app.agent.begin().await.map_err(|_| DB)?;
    let id = queue
        .submit_in(
            &mut tx,
            &turn.owner,
            &turn.chat,
            &turn.message,
            &encoded,
            app.scope.queue_limit,
            app.scope.owner_limit,
        )
        .await
        .map_err(|e| match e.to_string().as_str() {
            "同一訊息附件或設定已變更，請另送新訊息。" => {
                Error(409, "同一訊息附件或設定已變更，請另送新訊息。")
            }
            "工作佇列已滿，請稍後再送。" => Error(429, "工作佇列已滿，請稍後再送。"),
            "本人的待處理工作已達上限，請等待完成或取消部分工作。" => {
                Error(429, "本人的待處理工作已達上限，請等待完成或取消部分工作。")
            }
            _ => DB,
        })?;
    let worker = app
        .scope
        .native_worker
        .as_ref()
        .ok_or(Error(503, "公文執行器尚未就緒。"))?;
    if company_agent::runtime::needs_worker(&mut tx, &turn.owner, &id)
        .await
        .map_err(|_| DB)?
    {
        if !company_agent::runtime::worker_ready(&mut tx, worker.document_lease)
            .await
            .map_err(|_| DB)?
        {
            return Err(Error(503, "公文執行器尚未就緒。"));
        }
        worker.check(&mut tx, &turn.owner, Some(&id)).await?;
    }
    tx.commit().await.map_err(|_| DB)?;
    Ok(Some(Uuid::parse_str(&id).map_err(|_| DB)?))
}

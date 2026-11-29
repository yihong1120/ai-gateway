//! Project a completed, authenticated v31 chat checkpoint that the previous executor never published.
//! MessagePack is decoded as data. No constructors, imports, reducers or provider operations execute here.
use super::Engine;
use anyhow::{bail, ensure, Context, Result};
use eax::{
    aead::{AeadInPlace, KeyInit},
    Eax,
};
use rmpv::Value as Message;
use serde_json::{json, Value};
use sqlx::Row;
use std::{collections::HashMap, io::Cursor};
use zeroize::Zeroizing;

fn unpack(bytes: &[u8]) -> Result<Message> {
    let mut cursor = Cursor::new(bytes);
    let v = rmpv::decode::read_value_with_max_depth(&mut cursor, 48)?;
    ensure!(
        cursor.position() == bytes.len() as u64,
        "trailing checkpoint bytes"
    );
    Ok(v)
}
fn field<'a>(v: &'a Message, name: &str) -> Option<&'a Message> {
    v.as_map()?
        .iter()
        .find(|(k, _)| k.as_str() == Some(name))
        .map(|(_, v)| v)
}
fn string<'a>(v: &'a Message, k: &str) -> Result<&'a str> {
    field(v, k)
        .and_then(Message::as_str)
        .context("checkpoint field missing")
}
fn projection(v: &Message, depth: u8) -> Result<Value> {
    ensure!(depth < 32, "JSON depth exceeded");
    Ok(match v {
        Message::Nil => Value::Null,
        Message::Boolean(b) => json!(b),
        Message::Integer(n) => {
            if let Some(i) = n.as_i64() {
                json!(i)
            } else {
                json!(n.as_u64())
            }
        }
        Message::F32(n) => json!(n),
        Message::F64(n) => json!(n),
        Message::String(s) => json!(s.as_str().context("invalid Unicode")?),
        Message::Array(a) => Value::Array(
            a.iter()
                .map(|v| projection(v, depth + 1))
                .collect::<Result<_>>()?,
        ),
        Message::Map(m) => {
            let mut o = serde_json::Map::new();
            for (k, v) in m {
                let k = k.as_str().context("invalid object key")?;
                ensure!(
                    o.insert(k.into(), projection(v, depth + 1)?).is_none(),
                    "duplicate field"
                );
            }
            Value::Object(o)
        }
        _ => bail!("unsupported checkpoint value"),
    })
}
fn class(value: &Message) -> Result<(String, Message)> {
    let Message::Ext(5, data) = value else {
        bail!("unsupported message extension")
    };
    let packed = unpack(data)?;
    let a = packed.as_array().context("message constructor missing")?;
    ensure!(
        a.len() == 4 && a[3].as_str() == Some("model_validate_json"),
        "unknown message representation"
    );
    let module = a[0].as_str().context("unknown message module")?;
    let class = a[1].as_str().context("unknown message class")?;
    ensure!(
        matches!(
            (module, class),
            ("langchain_core.messages.human", "HumanMessage")
                | ("langchain_core.messages.ai", "AIMessage")
                | ("langchain_core.messages.tool", "ToolMessage")
        ),
        "non-chat checkpoint message"
    );
    Ok((class.to_owned(), a[2].clone()))
}
fn decode(key: &[u8], blob: Vec<u8>) -> Result<Message> {
    ensure!(
        (32..=2_000_000).contains(&blob.len()),
        "checkpoint channel size exceeds bounds"
    );
    let cipher = Eax::<aes::Aes256>::new_from_slice(key)
        .map_err(|_| anyhow::anyhow!("invalid v31 checkpoint key"))?;
    let mut body = Zeroizing::new(blob[32..].to_owned());
    cipher
        .decrypt_in_place_detached((&blob[..16]).into(), b"", &mut body, (&blob[16..32]).into())
        .map_err(|_| anyhow::anyhow!("invalid v31 channel integrity"))?;
    unpack(&body)
}
const CANDIDATES:&str="SELECT w.id AS web,w.owner,w.subject,w.engine_job AS job,c.checkpoint_id,c.checkpoint,
    b.step_limit,m.attempts FROM web_jobs w JOIN jobs j ON j.id=w.engine_job AND j.owner=w.owner
    JOIN job_budgets b ON b.job=j.id AND b.owner=j.owner JOIN model_attempts m ON m.job=j.id
    JOIN LATERAL (SELECT checkpoint_id,checkpoint,metadata FROM checkpoints WHERE thread_id=j.id
    AND checkpoint_ns='' ORDER BY checkpoint_id DESC LIMIT 1) c ON TRUE
    WHERE w.id>$1 AND w.kind='company' AND w.status IN('running','interrupted','error') AND NOT w.cancel_requested
    AND j.status='running' AND j.result::jsonb='{}'::jsonb
    AND c.checkpoint->'v'='4'::jsonb AND c.checkpoint#>>'{channel_values,graph_version}'='31'
    AND c.checkpoint#>>'{channel_values,orchestration_mode}'='chat' AND c.checkpoint#>>'{channel_values,completion_protocol}'='typed_tool'
    AND c.checkpoint#>>'{channel_values,jump_to}'='end' AND c.checkpoint->'updated_channels'='[\"jump_to\"]'::jsonb
    AND c.metadata->>'source'='loop' AND c.metadata->>'lc_agent_name'='coordinator'
    AND NOT EXISTS(SELECT 1 FROM artifacts a WHERE a.owner=j.owner AND a.job=j.id)
    AND NOT EXISTS(SELECT 1 FROM artifact_validations a WHERE a.owner=j.owner AND a.job=j.id)
    AND NOT EXISTS(SELECT 1 FROM tool_receipts a WHERE a.owner=j.owner AND a.job=j.id AND a.name IN ('compact_conversation','billed_analysis'))
    AND NOT (c.checkpoint->'channel_versions' ?| ARRAY['sources','web_sources','reports','reviews'])
    AND NOT EXISTS(SELECT 1 FROM checkpoint_writes x WHERE x.thread_id=j.id AND x.checkpoint_id=c.checkpoint_id AND x.checkpoint_ns='')
    ORDER BY w.id LIMIT 16";
impl Engine {
    pub async fn recover_v31_chat(&self, schema: &str) -> Result<()> {
        let exists:bool=sqlx::query_scalar("SELECT to_regclass('checkpoints') IS NOT NULL AND to_regclass('checkpoint_blobs') IS NOT NULL AND to_regclass('checkpoint_writes') IS NOT NULL").fetch_one(&self.db).await?;
        if !exists {
            return Ok(());
        }
        let mut cursor = String::new();
        loop {
            let batch = sqlx::query(CANDIDATES)
                .bind(&cursor)
                .fetch_all(&self.db)
                .await?;
            if batch.is_empty() {
                return Ok(());
            }
            for row in batch {
                cursor = row.try_get("web")?;
                let owner: String = row.try_get("owner")?;
                let subject: String = row.try_get("subject")?;
                let job: String = row.try_get("job")?;
                let head: String = row.try_get("checkpoint_id")?;
                let checkpoint: Value = row.try_get("checkpoint")?;
                let budget: i32 = row.try_get("step_limit")?;
                let used: i32 = row.try_get("attempts")?;
                let Some(result) = self
                    .terminal(&job, &owner, &subject, &checkpoint, budget, used)
                    .await?
                else {
                    continue;
                };
                // Reporting an already-completed receipt does not require the old model client/route. The
                // attachment-free, owner-bound graph has finished, and it still has the identical head.
                if self.active(&owner, &subject).await.is_err() {
                    continue;
                }
                let mut tx = self.db.begin().await?;
                let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
                    .bind(super::super::lock_key(schema, &format!("job:{job}")))
                    .fetch_one(&mut *tx)
                    .await?;
                if !locked {
                    continue;
                }
                let status = match result["completion_outcome"].as_str() {
                    Some("completed") => "done",
                    Some("needs_input") => "needs_input",
                    Some("blocked") => "blocked",
                    _ => continue,
                };
                let written=sqlx::query("UPDATE web_jobs w SET status=$5,progress='執行已結束，請查看結果與限制',error_code=NULL,payload=(payload::jsonb-'conversation')::text
                   WHERE w.id=$1 AND w.owner=$2 AND w.subject=$3 AND w.engine_job=$4 AND w.status IN('running','interrupted','error') AND NOT w.cancel_requested
                   AND (SELECT checkpoint_id FROM checkpoints WHERE thread_id=$4 AND checkpoint_ns='' ORDER BY checkpoint_id DESC LIMIT 1)=$6
                   AND NOT EXISTS(SELECT 1 FROM artifacts WHERE owner=$2 AND job=$4)
                   AND (SELECT attempts FROM model_attempts WHERE job=$4)=$7
                   AND (SELECT step_limit FROM job_budgets WHERE owner=$2 AND job=$4)=$8").bind(&cursor).bind(&owner).bind(&subject).bind(&job).bind(status).bind(&head).bind(used).bind(budget).execute(&mut *tx).await?;
                if written.rows_affected() != 1 {
                    continue;
                }
                let mut result = result;
                result.as_object_mut().unwrap().remove("completion_outcome");
                let fixed=sqlx::query("UPDATE jobs SET status=$3,result=$4 WHERE owner=$1 AND id=$2 AND status='running' AND result::jsonb='{}'::jsonb").bind(&owner).bind(&job).bind(status).bind(result.to_string()).execute(&mut *tx).await?;
                if fixed.rows_affected() == 1 {
                    tx.commit().await?;
                }
            }
        }
    }
    async fn terminal(
        &self,
        job: &str,
        owner: &str,
        subject: &str,
        checkpoint: &Value,
        budget: i32,
        used: i32,
    ) -> Result<Option<Value>> {
        let records=sqlx::query("SELECT c.channel,c.type,c.blob FROM jsonb_each_text($2::jsonb) version
            JOIN checkpoint_blobs c ON c.thread_id=$1 AND c.checkpoint_ns='' AND c.channel=version.key AND c.version=version.value
            WHERE c.channel=ANY($3) AND octet_length(c.blob) BETWEEN 32 AND 2000000")
            .bind(job).bind(&checkpoint["channel_versions"]).bind(["messages","completion","billing_identity","__pregel_tasks"].as_slice()).fetch_all(&self.db).await?;
        let mut channels = HashMap::new();
        for record in records {
            let typ: String = record.try_get("type")?;
            if typ != "msgpack+aes" {
                return Ok(None);
            }
            let blob: Vec<u8> = record.try_get("blob")?;
            let Ok(value) = decode(&*self.v31_key, blob) else {
                return Ok(None);
            };
            channels.insert(record.try_get::<String, _>("channel")?, value);
        }
        let read = || -> Result<Value> {
            let channel = |name: &str| channels.get(name).context("missing checkpoint channel");
            ensure!(
                projection(channel("billing_identity")?, 0)?
                    == json!({"owner":owner,"subject":subject}),
                "different billing identity"
            );
            ensure!(
                channel("__pregel_tasks")?
                    .as_array()
                    .is_some_and(Vec::is_empty),
                "pending branch"
            );
            ensure!(
                (1..=80).contains(&budget) && (1..=budget).contains(&used),
                "invalid persisted budget"
            );
            let completion = projection(channel("completion")?, 0)?;
            ensure!(
                self.shape.is_valid(&completion)
                    && completion["artifact_ids"]
                        .as_array()
                        .is_some_and(Vec::is_empty),
                "unsupported result"
            );
            let messages = channel("messages")?
                .as_array()
                .context("invalid messages")?;
            let mut calls = Vec::new();
            let mut feedback = Vec::new();
            let mut input = 0u64;
            let mut output = 0u64;
            for msg in messages {
                let (kind, info) = class(msg)?;
                if kind == "AIMessage" {
                    if let Some(meta) = field(&info, "response_metadata") {
                        if let Some(step) = field(meta, "model_step").and_then(Message::as_u64) {
                            ensure!(
                                string(&info, "id")? == format!("model-{job}-{step}"),
                                "model receipt belongs to a different job"
                            );
                            let usage = field(&info, "usage_metadata")
                                .map(|v| projection(v, 0))
                                .transpose()?
                                .unwrap_or(json!({}));
                            input = input
                                .checked_add(usage["input_tokens"].as_u64().unwrap_or(0))
                                .context("invalid token ledger")?;
                            output = output
                                .checked_add(usage["output_tokens"].as_u64().unwrap_or(0))
                                .context("invalid token ledger")?;
                            calls.push(json!({"step":step,"agent":string(&info,"name")?,"model":string(meta,"model_name")?,"usage":usage,
                                              "latency_seconds":field(meta,"latency_seconds").and_then(Message::as_f64)}));
                        }
                    }
                } else if kind == "ToolMessage" {
                    ensure!(
                        string(&info, "name")? == "complete_job",
                        "other tool requires full projection"
                    );
                    if string(&info, "status")? != "error" {
                        continue;
                    }
                    feedback.push(
                        json!({"tool":string(&info,"name")?,"message":string(&info,"content")?}),
                    );
                }
            }
            let (kind, last) = class(messages.last().context("empty graph")?)?;
            ensure!(
                kind == "ToolMessage"
                    && string(&last, "name")? == "complete_job"
                    && string(&last, "status")? == "success"
                    && serde_json::from_str::<Value>(string(&last, "content")?)? == completion,
                "missing authenticated completed tool receipt"
            );
            ensure!(
                calls.len() == used as usize,
                "auxiliary model usage needs the full projection"
            );
            calls.sort_by_key(|v| v["step"].as_u64());
            ensure!(
                calls
                    .iter()
                    .enumerate()
                    .all(|(i, c)| c["step"].as_u64() == Some((i + 1) as u64)
                        && c["agent"] == "coordinator"),
                "unsupported model ledger"
            );
            let office = checkpoint
                .pointer("/channel_values/office_execution_mode")
                .and_then(Value::as_str)
                .context("missing office mode")?;
            ensure!(
                matches!(office, "flexible" | "specialist"),
                "unknown office mode"
            );
            let capabilities: Value = serde_json::from_str(include_str!("v31_capabilities.json"))?;
            let mut result = json!({"model_steps":used, "budget":{"used":used,"limit":budget,"maximum":80},
                       "model_calls":calls,"agent_visits":vec!["coordinator";calls.len()],"tool_feedback":feedback,
                       "usage":{"input_tokens":input,"output_tokens":output},"resumable":false,
                       "framework":"langgraph","architecture":"single_agent","graph_version":31,"orchestration_mode":"chat",
                       "office_execution_mode":office,"completion_protocol":"typed_tool","capabilities":capabilities,"answer":completion["summary"],"completion_outcome":completion["outcome"],"budget":{"used":used,"limit":budget,"maximum":80},
                "model_steps":used,"resumable":false,"framework":"langgraph","architecture":"single_agent","graph_version":31,
                "orchestration_mode":"chat","office_execution_mode":checkpoint["channel_values"]["office_execution_mode"],"completion_protocol":"typed_tool",
                "usage":{"input_tokens":input,"output_tokens":output},"model_calls":calls,"tool_feedback":feedback,"agent_visits":vec!["coordinator";used as usize],
                "context_mode":"per_delegation","review_status":"not_completed"
            });
            for key in [
                "sources",
                "web_sources",
                "notices",
                "read_results",
                "proposals",
                "delivery_validation",
                "delegations",
            ] {
                result[key] = json!([]);
            }
            result["artifact_review"] = json!({"required":true,"read_by_reviewer":[],"unreviewed_ids":[],
                "scope":"僅證明審核讀取過文字／數值區塊，不等同全文覆蓋、視覺合格或批准存檔。"});
            Ok(result)
        };
        Ok(read().ok())
    }
}

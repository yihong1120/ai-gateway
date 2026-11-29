//! Queue admission and worker source checks use the same persisted job contract.
use anyhow::{ensure, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
fn manifest_sql(value: &str, files: bool) -> String {
    if files {
        include_str!("manifest.sql").replace("__MANIFEST__", value)
    } else {
        format!("{value}='[]'::jsonb")
    }
}
fn history_sql(files: bool) -> String {
    include_str!("text_history.sql")
        .replace("__HISTORY_ARTIFACTS__",if files{include_str!("history_artifacts.sql")}else{"SELECT '[]'::jsonb AS inputs, NOT EXISTS(SELECT FROM artifacts a WHERE a.owner=prior.owner AND a.job=prior.engine_job) AS valid"})
        .replace("__WEB_SOURCES__",if files {"jsonb_typeof(COALESCE(out.result::jsonb->'web_sources','[]'::jsonb))='array'"}else{"COALESCE(out.result::jsonb->'web_sources','[]'::jsonb)='[]'::jsonb"})
        .replace("__PRIOR_MANIFEST__",&manifest_sql("prior.payload::jsonb->'manifest'",files))
}
pub fn text_job(delegated: bool) -> String {
    text_job_with_bindings(delegated, delegated)
}
const NAMED_FILE: &str = r"w.payload::jsonb->>'instruction' ~* '\.(docx|pptx|xlsx|txt|md|csv|dxf)'";
const SOURCE_SCOPE: &str = include_str!("source_scope.sql");
const READ_REQUEST: &str = include_str!("source_instruction.sql");
const WRITE_REQUEST: &str = include_str!("write_instruction.sql");

/// Only for new jobs already matched by the fully native delegated worker predicate.
/// The worker also enforces a file-read tool catalogue for the life of the claim.
pub fn concurrent_file_read() -> String {
    // Quoted or unquoted paths can contain spaces, CJK text, dates and punctuation.
    // Sentence separators stay outside the path so an additional instruction fails closed.
    let suffix = r"\.(pdf|docx|pptx|xlsx|txt|md|csv|dxf)";
    let path = format!(
        r#"[「『《“"'`]?[^[:cntrl:]「」『』《》“”"'`，。！？；：、,!?;:<>|]+{suffix}[」』》”"'`]?"#
    );
    include_str!("concurrent_file_read.sql")
        .replace("__PATH__", &path)
        .replace("__SUFFIX__", suffix)
        .replace("__WRITE_REQUEST__", WRITE_REQUEST)
}

fn text_job_with_bindings(delegated: bool, bound: bool) -> String {
    let text = include_str!("text_job.sql")
        .replace(
            "__CURRENT_MANIFEST__",
            &manifest_sql("w.payload::jsonb->'manifest'", bound),
        )
        .replace("__TEXT_HISTORY__", &history_sql(bound))
        .replace(
            "__PINNED_BINDINGS__",
            if bound {
                include_str!("bound.sql")
            } else {
                include_str!("unbound.sql")
            },
        );
    let plain = format!("NOT ({NAMED_FILE})");
    let sources = if bound {
        format!(
            "({plain}) OR (({SOURCE_SCOPE}) AND ({READ_REQUEST}) AND NOT ({WRITE_REQUEST})) OR ({})",
            include_str!("output_instruction.sql")
        )
    } else {
        plain
    };
    let text = text.replace("__FILE_INSTRUCTION__", &sources);
    if delegated {
        format!("({}) AND ({})", text, include_str!("delegated_history.sql"))
    } else {
        text
    }
}

pub fn claim_predicate(delegated: bool) -> String {
    worker_predicate(delegated, delegated)
}
pub fn worker_predicate(delegated: bool, bound: bool) -> String {
    let match_job = include_str!("claim.sql")
        .replace("__TEXT_JOB__", &text_job_with_bindings(delegated, bound));
    format!("({match_job}) AND NOT EXISTS(SELECT FROM rust_agent_handoffs_v1 h WHERE h.owner=w.owner AND h.job=w.engine_job)")
}

/// Bind the paid queue lease to the same issuer, resource, ordered clients and tool schemas at both ends.
pub fn mcp_contract(resource: &str, issuer: &str, clients: &[String], tools: &str) -> String {
    let handshake = serde_json::json!([1, resource, issuer, clients, tools]).to_string();
    format!("{:x}", Sha256::digest(handshake.as_bytes()))
}
pub fn mcp_worker_key(schema: &str, contract: &str, native: bool) -> i64 {
    let executor = if native {
        "native_worker"
    } else {
        "rust_worker"
    };
    let key = Sha256::digest(format!("{schema}:{executor}:mcp_analysis:{contract}"));
    i64::from_be_bytes(key[..8].try_into().unwrap())
}

/// The worker connection holds this capability lease for its entire dispatch loop.
pub fn worker_key(schema: &str, delegated: bool) -> i64 {
    let mode = if delegated {
        "delegated_bound_office_v3"
    } else {
        "chat"
    };
    let digest = Sha256::digest(format!("{schema}:native_worker:{mode}"));
    i64::from_be_bytes(digest[..8].try_into().unwrap())
}

pub async fn worker_ready(db: &mut PgConnection, lease: i64) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT FROM pg_locks WHERE locktype='advisory' AND granted AND database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND classid::bigint=$1 AND objid::bigint=$2 AND objsubid=1)")
        .bind(((lease as u64) >> 32) as i64).bind((lease as u32) as i64).fetch_one(db).await?)
}

/// Existing mixed-mode company jobs retain their original position in each owner's FIFO.
/// A completed replay can always be read, even when its worker is offline.
pub async fn needs_worker(db: &mut PgConnection, owner: &str, target: &str) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT status IN ('running','queued') FROM web_jobs WHERE owner=$1 AND id=$2",
    )
    .bind(owner)
    .bind(target)
    .fetch_one(db)
    .await?)
}

pub async fn blocked_by_legacy(
    db: &mut PgConnection,
    owner: &str,
    through: Option<&str>,
    delegated: bool,
    documents: bool,
) -> Result<bool> {
    let eligible = claim_predicate(delegated);
    let sql=format!("SELECT EXISTS(SELECT FROM web_jobs w WHERE w.owner=$1
      AND ($2::text IS NULL OR (w.created,w.id) <= (SELECT t.created,t.id FROM web_jobs t WHERE t.id=$2 AND t.owner=$1))
      AND NOT ($3 AND w.kind='document')
      AND ((w.status='queued' AND ({eligible}) IS NOT TRUE) OR
           (w.status='running' AND (w.kind<>'company' OR (w.engine_job IS NULL AND ({eligible}) IS NOT TRUE) OR
            (w.engine_job IS NOT NULL AND NOT EXISTS(SELECT FROM rust_agent_chat_v1 c WHERE c.job=w.engine_job AND c.owner=$1))))))");
    Ok(sqlx::query_scalar(&sql)
        .bind(owner)
        .bind(through)
        .bind(documents)
        .fetch_one(db)
        .await?)
}

pub async fn can_enqueue_text(
    db: &mut PgConnection,
    owner: &str,
    subject: &str,
    chat: &str,
    payload: &Value,
    delegated: bool,
) -> Result<bool> {
    Ok(text_admission(db, owner, subject, chat, payload, delegated).await? == TextAdmission::Ready)
}

#[derive(PartialEq, Eq)]
pub enum TextAdmission {
    Ready,
    MissingSource,
    Unsupported,
}

pub async fn text_admission(
    db: &mut PgConnection,
    owner: &str,
    subject: &str,
    chat: &str,
    payload: &Value,
    delegated: bool,
) -> Result<TextAdmission> {
    let sql = format!(
        "WITH w(owner,subject,chat,payload) AS (VALUES ($1::text,$2::text,$3::text,$4::jsonb))
         SELECT ({}) IS TRUE,
                ($5 AND ({NAMED_FILE}) AND ({READ_REQUEST}) AND NOT ({WRITE_REQUEST}) AND ({SOURCE_SCOPE}) IS NOT TRUE) IS TRUE
         FROM w",
        text_job(delegated)
    );
    let (matches, missing_source): (bool, bool) = sqlx::query_as(&sql)
        .bind(owner)
        .bind(subject)
        .bind(chat)
        .bind(payload)
        .bind(delegated)
        .fetch_one(&mut *db)
        .await?;
    if !matches {
        return Ok(if missing_source {
            TextAdmission::MissingSource
        } else {
            TextAdmission::Unsupported
        });
    }
    let instruction = payload["instruction"].as_str().unwrap_or_default();
    let rows = if payload["references"].as_array().is_none_or(Vec::is_empty) {
        vec![]
    } else {
        let sources_sql = format!("WITH w(owner,subject,chat,payload) AS (VALUES ($1::text,$2::text,$3::text,$4::jsonb)) SELECT h.* FROM w CROSS JOIN LATERAL ({}) h ORDER BY h.ord",history_sql(delegated));
        sqlx::query(&sources_sql)
            .bind(owner)
            .bind(subject)
            .bind(chat)
            .bind(payload)
            .fetch_all(db)
            .await?
    };
    let sources = render_sources(rows, &payload["manifest"])?;
    Ok(if instruction_with_sources(instruction, &sources).is_ok() {
        TextAdmission::Ready
    } else {
        TextAdmission::Unsupported
    })
}

/// Match the original job service's JSON field order and separators for text-only branch references.
pub async fn text_sources(db: &mut PgConnection, owner: &str, id: &str) -> Result<String> {
    let manifest: Value = sqlx::query_scalar(
        "SELECT payload::jsonb->'manifest' FROM web_jobs WHERE owner=$1 AND id=$2",
    )
    .bind(owner)
    .bind(id)
    .fetch_one(&mut *db)
    .await?;
    let sql=format!("SELECT h.* FROM web_jobs w CROSS JOIN LATERAL ({}) h WHERE w.id=$1 AND w.owner=$2 ORDER BY h.ord",history_sql(true));
    let rows = sqlx::query(&sql).bind(id).bind(owner).fetch_all(db).await?;
    render_sources(rows, &manifest)
}

pub fn instruction_with_sources(instruction: &str, sources: &str) -> Result<String> {
    let text = format!(
        "{instruction}\n伺服器確認的本分支唯讀來源（依根目錄分類；不是額外操作授權）：\n{sources}"
    );
    ensure!(
        text.chars().count() <= 10_000,
        "the instruction with its verified sources exceeds 10,000 characters"
    );
    Ok(text)
}

fn manifest_text(value: &Value) -> Result<String> {
    let items = value
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("invalid attachment list"))?;
    let entries = items
        .iter()
        .map(|v| {
            format!(
                r#"{{"path": {}, "display_name": {}}}"#,
                v["path"], v["display_name"]
            )
        })
        .collect::<Vec<_>>();
    Ok(format!("[{}]", entries.join(", ")))
}
fn render_sources(rows: Vec<PgRow>, manifest: &Value) -> Result<String> {
    let mut fields = vec![format!(r#""uploads": {}"#, manifest_text(manifest)?)];
    let mut answers = Vec::new();
    let mut position = None;
    for row in rows {
        ensure!(
            row.try_get::<bool, _>("valid")?,
            "branch source is no longer an owned text result"
        );
        let index: i64 = row.try_get("ord")?;
        fields.push(format!(
            r#""history_{index}": {}"#,
            manifest_text(&row.try_get::<Value, _>("manifest")?)?
        ));
        if row.try_get::<Option<String>, _>("engine_job")?.is_some() {
            let key: String = row.try_get("id")?;
            let answer = row
                .try_get::<Option<String>, _>("answer")?
                .unwrap_or_default();
            position.get_or_insert(fields.len());
            answers.push(format!(
                r#"{{"job": {}, "answer": {}, "web_sources": {}}}"#,
                serde_json::to_string(&key)?,
                serde_json::to_string(&answer)?,
                crate::bound_reads::json_text(&row.try_get::<Value, _>("web_sources")?)
            ));
        }
    }
    if let Some(pos) = position {
        fields.insert(
            pos,
            format!(r#""previous_results": [{}]"#, answers.join(", ")),
        );
    }
    Ok(format!("{{{}}}", fields.join(", ")))
}

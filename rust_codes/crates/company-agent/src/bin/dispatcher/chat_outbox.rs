//! Publish committed queue revisions into the owner's saved WebUI turn. Each destination
//! records its revision so an interrupted cross-database delivery can be retried.
use anyhow::{ensure, Context, Result};
use company_agent::chat_render as render;
use document_workflow::catalog::OutputCatalog;
use futures::{stream, StreamExt};
use serde_json::{json, Value};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool, Row,
};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::{env, path::PathBuf, str::FromStr};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

pub struct Publisher {
    queue: PgPool,
    webui: PgPool,
    catalog: tokio::sync::OnceCell<OutputCatalog>,
    notifier: Option<PathBuf>,
}
struct Turn {
    id: String,
    owner: String,
    room: String,
    request: String,
    aliases: Vec<String>,
    revision: i64,
}
pub struct Running {
    stop: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<Result<()>>,
}
impl Running {
    pub async fn finish(self) -> Result<()> {
        let _ = self.stop.send(true);
        self.task.await?
    }
}
impl Publisher {
    pub fn start(self) -> Running {
        let (stop, mut receiver) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(async move {
            let mut timer = tokio::time::interval(std::time::Duration::from_secs(1));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    _=receiver.changed()=>break,
                    _=timer.tick()=>{
                        if self.batch().await.is_err(){eprintln!("Cannot read the chat outbox. Retrying at the next interval.");}
                    },
                }
            }
            // Finish the ready work that was observed at shutdown. Failed deliveries
            // already have a retry deadline and can be resumed by the next worker.
            let pending:i64=sqlx::query_scalar("SELECT count(*) FROM web_jobs WHERE chat_delivered_version<chat_version AND kind IN ('company','document') AND chat_next_attempt<=extract(epoch from clock_timestamp())").fetch_one(&self.queue).await?;
            for _ in 0..(pending + 31) / 32 {
                if self.batch().await? < 32 {
                    break;
                }
            }
            Ok(())
        });
        Running { stop, task }
    }
    pub async fn open(schema: &str) -> Result<Self> {
        let config = PgConnectOptions::from_str(
            &env::var("COMPANY_AGENT_DATABASE_URL").or_else(|_| env::var("DATABASE_URL"))?,
        )?
        .options([("search_path", schema), ("statement_timeout", "15000")]);
        Ok(Self {
            queue: PgPoolOptions::new()
                .max_connections(4)
                .connect_lazy_with(config),
            webui: PgPoolOptions::new().max_connections(4).connect_lazy_with(
                PgConnectOptions::from_str(&env::var("DATABASE_URL")?)?.options([
                    (
                        "search_path",
                        env::var("DATABASE_SCHEMA").as_deref().unwrap_or("public"),
                    ),
                    ("statement_timeout", "15000"),
                ]),
            ),
            catalog: Default::default(),
            notifier: env::var_os("RUST_AGENT_WEBUI_EVENT_SOCKET")
                .or_else(|| env::var_os("RUST_EIP_HOST_SOCKET"))
                .map(PathBuf::from),
        })
    }
    pub async fn batch(&self) -> Result<usize> {
        let rows = sqlx::query(include_str!("outbox/pending.sql"))
            .fetch_all(&self.queue)
            .await?;
        let count = rows.len();
        stream::iter(rows).for_each_concurrent(4,|r|async move{
            let t=Turn{id:r.get("id"),owner:r.get("owner"),room:r.get("chat"),request:r.get("request_id"),aliases:r.get("request_aliases"),revision:r.get("revision")};
            let query=if self.deliver(&t).await.is_ok(){
                "UPDATE web_jobs SET chat_delivered_version=GREATEST(chat_delivered_version,$2) WHERE id=$1 AND chat_version>=$2"
            }else{
                "UPDATE web_jobs SET chat_failures=chat_failures+1,chat_last_attempt=extract(epoch from clock_timestamp()),chat_next_attempt=extract(epoch from clock_timestamp())+least(300,power(2,least(chat_failures+1,9))) WHERE id=$1 AND chat_version=$2 AND chat_delivered_version<$2"
            };
            if sqlx::query(query).bind(&t.id).bind(t.revision).execute(&self.queue).await.is_err(){eprintln!("Could not acknowledge chat delivery. The queue will retry.");}
        }).await;
        Ok(count)
    }
    async fn deliver(&self, t: &Turn) -> Result<()> {
        let mut tx = self.webui.begin().await?;
        let room:Option<bool>=sqlx::query_scalar("SELECT coalesce(meta::jsonb->'visionnaire_company_agent'='true'::jsonb,false) FROM chat WHERE id=$1 AND user_id=$2 FOR UPDATE").bind(&t.room).bind(&t.owner).fetch_optional(&mut *tx).await?;
        let Some(embedded) = room else { return Ok(()) };
        let mut result = company_agent::queue_view::jobs(&self.queue, &t.owner, Some(&t.id))
            .await
            .ok()
            .and_then(|mut rows| rows.pop())
            .context("owned result unavailable")?;
        if result["kind"] == "document" {
            let catalog = self
                .catalog
                .get_or_try_init(OutputCatalog::from_env)
                .await
                .map_err(|_| anyhow::anyhow!("document output catalog unavailable"))?;
            let mut receipts = catalog
                .files_for_jobs(&t.owner, std::slice::from_ref(&t.id))
                .await
                .map_err(|_| anyhow::anyhow!("output receipt check failed"))?;
            company_agent::queue_view::merge_document_files(
                &mut result,
                &receipts.remove(&t.id).unwrap_or_default(),
            )
            .map_err(|_| anyhow::anyhow!("invalid document result"))?;
        }
        let current: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM web_jobs WHERE id=$1 AND owner=$2 AND chat_version=$3)",
        )
        .bind(&t.id)
        .bind(&t.owner)
        .bind(t.revision)
        .fetch_one(&self.queue)
        .await?;
        if !current {
            return Ok(());
        }
        let content = render::Content::from_job(&result)?;
        let mut ids = vec![t.request.as_str()];
        for alias in &t.aliases {
            if !ids.contains(&alias.as_str()) {
                ids.push(alias)
            }
        }
        let mut notify = vec![];
        for id in ids {
            let stored = format!("{}-{id}", t.room);
            let row=sqlx::query("SELECT content::jsonb AS content,data::jsonb AS data FROM chat_message WHERE id=$1 AND chat_id=$2 AND role='assistant' FOR UPDATE").bind(&stored).bind(&t.room).fetch_optional(&mut *tx).await?;
            let Some(row) = row else { continue };
            let mut extra = row
                .get::<Option<Value>, _>("data")
                .unwrap_or_else(|| json!({}));
            if extra.is_null() {
                extra = json!({})
            }
            ensure!(extra.is_object(), "invalid stored message metadata");
            let existing = row
                .get::<Option<Value>, _>("content")
                .unwrap_or(Value::Null);
            if extra["company_agent_job_id"] != t.id
                && !existing.is_null()
                && existing != ""
                && !existing.as_str().is_some_and(|s| {
                    (s.starts_with("工作已接收，") || s.starts_with("公文工作已接收，"))
                        && s.contains(&format!("/agents?job={}", t.id))
                })
            {
                continue;
            }
            let revision = extra["company_agent_chat_revision"]
                .as_i64()
                .filter(|_| extra["company_agent_job_id"] == t.id)
                .unwrap_or(0);
            if revision > t.revision {
                continue;
            }
            if revision < t.revision {
                extra["company_agent_job_id"] = json!(&t.id);
                extra["company_agent_chat_revision"] = json!(t.revision);
                if embedded {
                    extra["visionnaire_content"] = json!(content.answer)
                }
                let output = json!([{"id":format!("company_agent_{id}"),"type":"message","role":"assistant","status":if content.done {"completed"}else{"in_progress"},"content":[{"type":"output_text","text":content.body}]}]);
                sqlx::query("UPDATE chat_message SET content=$2,output=$3,done=$4,data=$5,status_history=(CASE WHEN jsonb_typeof(status_history::jsonb)='array' THEN status_history::jsonb ELSE '[]'::jsonb END)||jsonb_build_array($6::jsonb),updated_at=extract(epoch from clock_timestamp())::bigint WHERE id=$1")
                    .bind(&stored).bind(json!(&content.body)).bind(output).bind(content.done).bind(extra).bind(json!({"description":content.description,"done":content.done})).execute(&mut *tx).await?;
                sqlx::query("UPDATE chat SET updated_at=extract(epoch from clock_timestamp())::bigint WHERE id=$1").bind(&t.room).execute(&mut *tx).await?;
            }
            notify.push(id);
        }
        tx.commit().await?;
        if let Some(socket) = &self.notifier {
            for id in notify {
                let msg = json!({"operation":"chat_event","owner":t.owner,"chat":t.room,"message":id,"job":t.id,"revision":t.revision});
                tokio::time::timeout(std::time::Duration::from_secs(4), Self::notify(socket, msg))
                    .await??;
            }
        }
        Ok(())
    }
    async fn notify(socket: &std::path::Path, msg: Value) -> Result<()> {
        let md = tokio::fs::symlink_metadata(socket).await?;
        ensure!(
            md.file_type().is_socket() && md.mode() & 0o077 == 0,
            "event socket must be private"
        );
        let mut stream = tokio::net::UnixStream::connect(socket).await?;
        let mut wire = serde_json::to_vec(&msg)?;
        wire.push(b'\n');
        stream.write_all(&wire).await?;
        let mut buf = String::new();
        BufReader::new(stream)
            .take(16384)
            .read_line(&mut buf)
            .await?;
        let ack: Value = serde_json::from_str(&buf)?;
        ensure!(ack["value"] == true, "event was not acknowledged");
        Ok(())
    }
}

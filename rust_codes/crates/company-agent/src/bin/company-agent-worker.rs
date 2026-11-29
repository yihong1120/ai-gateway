#[path = "dispatcher/billing_identity.rs"]
mod billing_identity;
#[path = "dispatcher/chat_outbox.rs"]
mod chat_outbox;
#[cfg(test)]
#[path = "dispatcher/claim_tests.rs"]
mod claim_tests;
#[path = "dispatcher/metrics.rs"]
mod metrics;
#[cfg(feature = "python-compat")]
#[path = "dispatcher/model_transport.rs"]
mod model_transport;
#[path = "dispatcher/native_chat.rs"]
mod native_chat;
#[path = "dispatcher/office_stdio.rs"]
mod office_stdio;
#[path = "dispatcher/snapshot_sweep.rs"]
mod snapshot_sweep;
use anyhow::{bail, ensure, Context, Result};
use clap::Parser;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{postgres::PgConnectOptions, Connection, PgConnection, Row};
use std::collections::HashMap;
#[cfg(feature = "python-compat")]
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{interval, timeout, MissedTickBehavior};
#[cfg(feature = "python-compat")]
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
};

#[derive(Parser)]
#[command(
    about = "Dispatch the existing company v31 PostgreSQL queue under its exclusive worker lease"
)]
struct Args {
    #[cfg(feature = "python-compat")]
    #[arg(long, default_value = "python3", env = "COMPANY_AGENT_GRAPH_PYTHON")]
    python: String,
    /// Execute compatible new and resumed structured chat jobs without starting the v31 compatibility process.
    #[arg(long, default_value_t = !cfg!(feature = "python-compat"))]
    native_only: bool,
    #[arg(long, hide = true)]
    office_stdio: bool,
    /// Finish after draining currently eligible jobs. Outstanding jobs are always awaited.
    #[arg(long)]
    drain: bool,
}

#[cfg(feature = "python-compat")]
struct Bridge {
    child: Child,
    input: ChildStdin,
    events: Lines<BufReader<ChildStdout>>,
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
enum Event {
    Ready {
        company: usize,
        document: usize,
        mcp_contract: Option<String>,
        native_sweep: bool,
    },
    Done {
        id: String,
    },
    Metrics {
        slots: serde_json::Value,
    },
    #[cfg(feature = "python-compat")]
    Fatal {
        error: String,
    },
}

#[cfg(feature = "python-compat")]
impl Bridge {
    fn spawn(
        python: &str,
        model: &model_transport::Transport,
        sweep_scope: Option<&str>,
    ) -> Result<Self> {
        let mut cmd = Command::new(python);
        cmd.env_remove("COMPANY_AGENT_NATIVE_SWEEP_SCOPE");
        if let Some(scope) = sweep_scope {
            cmd.env("COMPANY_AGENT_NATIVE_SWEEP_SCOPE", scope);
        }
        cmd.env("COMPANY_AGENT_MODEL_SOCKET", &model.path)
            .env("COMPANY_AGENT_MODEL_SOCKET_TOKEN", &model.token);
        cmd.env("COMPANY_AGENT_RENDERER", std::env::current_exe()?);
        cmd.args(["-u", "-c", include_str!("dispatcher/graph_executor.py")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        // Closing the only dispatcher without releasing its child could allow two graph executors.
        #[cfg(target_os = "linux")]
        unsafe {
            let parent = libc::getpid();
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1
                    || libc::getppid() != parent
                {
                    return Err(std::io::Error::other("lost worker parent"));
                }
                Ok(())
            });
        }
        let mut child = cmd
            .spawn()
            .context("start the configured v31 graph Python")?;
        let input = child.stdin.take().context("graph stdin missing")?;
        let events = BufReader::new(child.stdout.take().context("graph stdout missing")?).lines();
        Ok(Self {
            child,
            input,
            events,
        })
    }
    async fn event(&mut self) -> Result<Event> {
        let line = self
            .events
            .next_line()
            .await?
            .context("graph executor stopped")?;
        ensure!(line.len() <= 8192, "invalid graph control frame");
        match serde_json::from_str(&line).context("invalid graph control event")? {
            Event::Fatal { error } => bail!(
                "graph executor failed ({})",
                error
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .take(48)
                    .collect::<String>()
            ),
            event => Ok(event),
        }
    }
    async fn send(&mut self, command: serde_json::Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&command)?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await?;
        self.input.flush().await?;
        Ok(())
    }
    async fn stop(mut self) -> Result<()> {
        let _ = self.send(json!({"op":"stop"})).await;
        drop(self.input);
        let status = match timeout(Duration::from_secs(60), self.child.wait()).await {
            Ok(status) => status?,
            Err(_) => {
                self.child.kill().await?;
                bail!("graph executor shutdown exceeded the grace period")
            }
        };
        ensure!(status.success(), "graph executor exited unsuccessfully");
        Ok(())
    }
}

// The queue loop shares cancellation and recovery across builds. Without compatibility
// support its optional executor is uninhabited, so only native work can be dispatched.
#[cfg(not(feature = "python-compat"))]
enum Bridge {}

#[cfg(not(feature = "python-compat"))]
impl Bridge {
    async fn event(&mut self) -> Result<Event> {
        match *self {}
    }
    async fn send(&mut self, _: serde_json::Value) -> Result<()> {
        match *self {}
    }
}

fn lock_key(schema: &str, key: &str) -> i64 {
    let bytes = Sha256::digest(format!("{schema}:{key}").as_bytes());
    i64::from_be_bytes(bytes[..8].try_into().unwrap())
}

struct Job {
    owner: String,
    document: bool,
    analysis: bool,
    cancelling: bool,
    native: bool,
    concurrent_read: bool,
    stop: Option<watch::Sender<bool>>,
}

fn claim_query(native: &str, native_only: bool, parallel_reads: bool) -> String {
    let concurrent_read = if native_only && parallel_reads {
        company_agent::runtime::concurrent_file_read()
    } else {
        "FALSE".into()
    };
    include_str!("dispatcher/claim.sql")
        .replace("__ELIGIBLE__", if native_only { native } else { "TRUE" })
        .replace("__CONCURRENT_READ__", &concurrent_read)
        .replace("__NATIVE__", native)
}

async fn claim(
    db: &mut PgConnection,
    mutation: i64,
    kinds: &[&str],
    outstanding: &HashMap<String, Job>,
    query: &str,
) -> Result<Option<(String, Job)>> {
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(mutation)
        .execute(&mut *tx)
        .await?;
    let mut ids = Vec::with_capacity(outstanding.len());
    let mut owners = Vec::with_capacity(outstanding.len());
    let mut concurrent_reads = Vec::with_capacity(outstanding.len());
    for (id, job) in outstanding {
        ids.push(id.as_str());
        owners.push(job.owner.as_str());
        concurrent_reads.push(job.concurrent_read);
    }
    let next = sqlx::query(query)
        .bind(kinds)
        .bind(ids)
        .bind(owners)
        .bind(concurrent_reads)
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(next.map(|row| {
        (
            row.get("id"),
            Job {
                owner: row.get("owner"),
                document: row.get::<String, _>("kind") == "document",
                analysis: row.get::<String, _>("kind") == "mcp_analysis",
                cancelling: false,
                native: row.get("native"),
                concurrent_read: row.get("concurrent_read"),
                stop: None,
            },
        )
    }))
}

async fn event(bridge: &mut Option<Bridge>) -> Result<Event> {
    match bridge {
        Some(child) => child.event().await,
        None => std::future::pending().await,
    }
}

async fn run(
    db: &mut PgConnection,
    bridge: &mut Option<Bridge>,
    engine: Option<Arc<native_chat::Engine>>,
    native_analysis: Option<Arc<native_chat::mcp_analysis::Worker>>,
    native_documents: Option<Arc<native_chat::document_worker::Worker>>,
    schema: &str,
    drain: bool,
    sweep: Option<snapshot_sweep::Sweep>,
) -> Result<()> {
    let mut stop = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let (mut company, document, mcp_contract, native_sweep) = if let Some(child) = bridge.as_mut() {
        let ready = tokio::select! {
            event=timeout(Duration::from_secs(120),child.event())=>event.context("graph startup timed out")??,
            _=stop.recv()=>return Ok(()),
            _=interrupt.recv()=>return Ok(()),
        };
        let Event::Ready {
            company,
            document,
            mcp_contract,
            native_sweep,
        } = ready
        else {
            bail!("graph executor did not report capacity")
        };
        (company, document, mcp_contract, native_sweep)
    } else {
        (
            engine
                .as_ref()
                .context("native chat configuration unavailable")?
                .capacity,
            native_documents.as_ref().map_or(0, |w| w.capacity),
            None,
            true,
        )
    };
    if let Some(e) = &engine {
        company = company.min(e.capacity)
    }
    ensure!(
        (1..=32).contains(&company) && document <= 32,
        "invalid worker capacity"
    );
    let native = if let Some(e) = &engine {
        company_agent::runtime::worker_predicate(e.delegated, e.delegated && bridge.is_none())
    } else {
        "FALSE".into()
    };
    let native = if native_analysis.is_some() {
        format!("(({native}) OR w.kind='mcp_analysis')")
    } else {
        native
    };
    let native = if native_documents.is_some() {
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(document_workflow::upload_queue::document_worker_key(schema))
            .execute(&mut *db)
            .await?;
        format!("(({native}) OR w.kind='document')")
    } else {
        native
    };
    let query = claim_query(
        &native,
        bridge.is_none(),
        company > 1 && engine.as_ref().is_some_and(|e| e.delegated),
    );
    // A v31 graph writes its completed result before the web queue status. Repair that
    // already-materialized owned result under the dispatcher lease, without re-executing a node.
    sqlx::query(include_str!("dispatcher/reconcile.sql"))
        .execute(&mut *db)
        .await?;
    if let Some(engine) = &engine {
        engine.recover_v31_chat(schema).await?;
    }
    let recovery = if bridge.is_none() {
        format!(" AND (w.kind='mcp_analysis' OR ({native}) OR EXISTS(SELECT 1 FROM rust_agent_chat_v1 c WHERE c.owner=w.owner AND c.job=w.engine_job))")
    } else {
        String::new()
    };
    sqlx::query(&format!("UPDATE web_jobs w SET status=CASE WHEN cancel_requested THEN 'cancelled' ELSE 'interrupted' END, progress=CASE WHEN cancel_requested THEN '已取消' ELSE '執行已中斷' END WHERE status='running'{recovery}")).execute(&mut *db).await?;
    // A paid job has no continuation. Repair both records after a process exit without another model call.
    sqlx::query("UPDATE jobs j SET status=w.status,result=(j.result::jsonb || '{\"resumable\":false}'::jsonb)::text FROM web_jobs w WHERE w.kind='mcp_analysis' AND w.status IN ('interrupted','cancelled') AND j.id=w.engine_job AND j.owner=w.owner AND j.status='running'").execute(&mut *db).await?;
    if let Some(contract) = &mcp_contract {
        ensure!(
            contract.len() == 64 && contract.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid worker MCP contract"
        );
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(company_agent::runtime::mcp_worker_key(
                schema, contract, false,
            ))
            .execute(&mut *db)
            .await?;
    }
    if let Some(worker) = &native_analysis {
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(company_agent::runtime::mcp_worker_key(
                schema,
                &worker.contract,
                true,
            ))
            .execute(&mut *db)
            .await?;
    }
    let outbox = if bridge.is_none() {
        Some(chat_outbox::Publisher::open(schema).await?.start())
    } else {
        None
    };
    if let Some(engine) = engine.as_ref().filter(|_| bridge.is_none()) {
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(company_agent::runtime::worker_key(schema, engine.delegated))
            .execute(&mut *db)
            .await?;
    }
    let metrics = metrics::Metrics::bind(company, document, engine.clone()).await?;
    let maintenance = if native_sweep {
        Some(
            sweep
                .context("snapshot maintenance scope unavailable")?
                .start(bridge.is_none())
                .await?,
        )
    } else {
        None
    };
    let mutation = lock_key(schema, "mutations");
    let mut active: HashMap<String, Job> = HashMap::new();
    let mut tasks: JoinSet<(String, Result<()>)> = JoinSet::new();
    let mut tick = interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let outcome:Result<()>=async {
      loop {
        tokio::select! {
            _=stop.recv()=>break,
            _=interrupt.recv()=>break,
            next=tasks.join_next(),if !tasks.is_empty()=> {
                let (id,result)=next.context("lost native task")??;
                result?;
                ensure!(active.remove(&id).is_some(),"unknown native completion");
                tick.reset_immediately();
            },
            event=event(bridge)=> {
                match event? {
                    Event::Done{id}=>{ensure!(active.remove(&id).is_some(),"unknown graph completion");tick.reset_immediately();},
                    Event::Metrics{slots}=>{if let Some(m)=&metrics{m.compatibility(slots);}},
                    _=>bail!("unexpected graph executor event")
                }
            },
            _=tick.tick()=> {
                sqlx::query("SELECT 1").execute(&mut *db).await?;
                if metrics.is_some(){if let Some(child)=bridge.as_mut(){child.send(json!({"op":"metrics"})).await?;}}
                if !active.is_empty() {
                    let ids=active.keys().cloned().collect::<Vec<_>>();
                    let cancelling:Vec<String>=sqlx::query_scalar("SELECT id FROM web_jobs WHERE cancel_requested AND id=ANY($1)").bind(ids).fetch_all(&mut *db).await?;
                    for id in cancelling {
                        if let Some(job)=active.get_mut(&id).filter(|job|!job.cancelling) {
                            if let Some(stop)=&job.stop{let _=stop.send(true);}else{
                                bridge.as_mut().context("missing compatibility executor")?.send(json!({"op":"cancel","id":id})).await?;
                            }
                            job.cancelling=true;
                        }
                    }
                }
                loop {
                    let docs=active.values().filter(|j|j.document).count();
                    let mut kinds=Vec::new();
                    if docs<document { kinds.push("document"); }
                    if active.len()-docs<company { kinds.push("company");if mcp_contract.is_some()||native_analysis.is_some(){kinds.push("mcp_analysis");} }
                    if kinds.is_empty() {break;}
                    let Some((id,mut job))=claim(db,mutation,&kinds,&active,&query).await? else {break};
                    if job.native {
                        let engine=engine.as_ref().context("native engine unavailable")?.clone();
                        let key=id.clone();let owner=job.owner.clone();
                        let concurrent_read=job.concurrent_read;
                        let (sender,mut cancel)=watch::channel(false);
                        job.stop=Some(sender);
                        let analysis=if job.analysis {native_analysis.clone()}else{None};
                        let documents=if job.document {native_documents.clone()}else{None};
                        tasks.spawn(async move {
                            if let Some(worker)=documents {
                                let result=worker.execute(&engine,&owner,&key,cancel).await;
                                return (key,result);
                            }
                            let result=tokio::select!{
                                r=async{if let Some(worker)=analysis{worker.execute(&engine,&owner,&key).await}else{engine.execute(&owner,&key,concurrent_read).await}}=>r,
                                _=cancel.changed()=>engine.stop_job(&owner,&key,true).await,
                            };
                            (key,result)
                        });
                    }else{
                        bridge.as_mut().context("missing compatibility executor")?.send(json!({"op":"start","id":id,"owner":job.owner})).await?;
                    }
                    active.insert(id,job);
                }
                if drain && active.is_empty() {break;}
            }
        }
        if let Some(m)=&metrics{let docs=active.values().filter(|j|j.document).count();m.counts(active.len()-docs,docs);}
      }
      Ok(())
    }.await;
    let cleanup: Result<()> = async {
        for job in active.values() {
            if let Some(stop) = &job.stop {
                let _ = stop.send(true);
            }
        }
        while let Some(finished) = tasks.join_next().await {
            let (_, result) = finished?;
            result?;
        }
        if let Some(outbox) = outbox {
            outbox.finish().await?;
        }
        Ok(())
    }
    .await;
    if let Some(engine) = &engine {
        engine.finish_nas_sessions().await;
    }
    let swept = if let Some(sweep) = maintenance {
        sweep.finish().await
    } else {
        Ok(())
    };
    outcome.and(cleanup).and(swept)
}

fn main() -> Result<()> {
    let argv: Vec<_> = std::env::args().collect();
    if company_agent::office_reader::reader_command(&argv)? {
        return Ok(());
    }

    let args = Args::parse();
    if args.office_stdio {
        return office_stdio::run();
    }
    serve(args)
}

#[tokio::main]
async fn serve(args: Args) -> Result<()> {
    let schema =
        std::env::var("COMPANY_AGENT_DB_SCHEMA").unwrap_or_else(|_| "company_agent".into());
    ensure!(
        schema == "company_agent"
            || schema
                .strip_prefix("company_agent_")
                .is_some_and(|s| !s.is_empty()
                    && s.bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')),
        "invalid company agent schema"
    );
    ensure!(schema.len() <= 63, "invalid company agent schema");
    let dsn = std::env::var("COMPANY_AGENT_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .context("company agent PostgreSQL DSN required")?;
    let opts = dsn.parse::<PgConnectOptions>()?.options([
        ("search_path", schema.as_str()),
        ("lock_timeout", "5000"),
        ("statement_timeout", "30000"),
    ]);
    let mut db = PgConnection::connect_with(&opts).await?;
    let lease: i64 = lock_key(&schema, "worker");
    let owned: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(lease)
        .fetch_one(&mut db)
        .await?;
    ensure!(owned, "the queue dispatcher lease is already held");
    let engine = native_chat::Engine::load(opts.clone())
        .await?
        // Compatibility deployments already execute specialist jobs through their full graph.
        .filter(|engine| args.native_only || !engine.delegated || !engine.office_specialist)
        .map(|mut engine| {
            engine.native_only = args.native_only;
            Arc::new(engine)
        });
    ensure!(!args.native_only||engine.is_some(),"native-only requires configured PostgreSQL WebUI, private state, a supported chat or delegated configuration and a single model endpoint");
    #[cfg(feature = "python-compat")]
    let model_transport = if args.native_only {
        None
    } else {
        Some(
            model_transport::Transport::bind(opts, engine.as_ref().map(|e| e.model_slots.clone()))
                .await?,
        )
    };
    // The compatibility child compares its actual Python-computed DB namespace and source
    // directory. Unsupported or differently parsed DSNs retain its existing maintenance.
    let candidate = engine
        .as_ref()
        .map(|e| snapshot_sweep::prepare(&schema, e.database(), args.native_only));
    let candidate = match candidate.transpose() {
        Ok(sweep) => sweep,
        Err(error) if args.native_only => return Err(error),
        Err(_) => None,
    };
    #[cfg(feature = "python-compat")]
    let scope = candidate.as_ref().and_then(|sweep| sweep.scope().ok());
    #[cfg(feature = "python-compat")]
    let mut bridge = model_transport
        .as_ref()
        .map(|model| Bridge::spawn(&args.python, model, scope.as_deref()))
        .transpose()?;
    #[cfg(not(feature = "python-compat"))]
    let mut bridge = None;
    let native_analysis = if bridge.is_none() {
        match native_chat::mcp_analysis::Worker::load(engine.as_ref().context("missing engine")?)
            .await
        {
            Ok(worker) => worker.map(Arc::new),
            Err(_) => {
                eprintln!("Paid MCP analysis unavailable. Check the document policy, model configuration and EIP database and key.");
                None
            }
        }
    } else {
        None
    };
    let native_documents = if bridge.is_none() {
        match native_chat::document_worker::Worker::load().await {
            Ok(worker) => worker.map(Arc::new),
            Err(_) => {
                eprintln!("Native document worker unavailable. Check local WebUI storage, capacity and EIP catalogue configuration.");
                None
            }
        }
    } else {
        None
    };
    let result = run(
        &mut db,
        &mut bridge,
        engine,
        native_analysis,
        native_documents,
        &schema,
        args.drain,
        candidate,
    )
    .await;
    #[cfg(feature = "python-compat")]
    let drained = if let Some(child) = bridge {
        child.stop().await
    } else {
        Ok(())
    };
    db.close().await?;
    #[cfg(feature = "python-compat")]
    let result = result.and(drained);
    result
}

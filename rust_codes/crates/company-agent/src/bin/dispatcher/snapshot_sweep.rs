//! Resume bounded scans over private v1 receipts. Both marker formats share their producer's flock.
use anyhow::{bail, ensure, Context, Result};
use fs2::FileExt;
use serde::Deserialize;
use sqlx::PgPool;
use std::fs::{self, DirBuilder, File, OpenOptions, ReadDir};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use uuid::Uuid;

const DAY: Duration = Duration::from_secs(86400);
#[derive(Default, Debug)]
struct Counts {
    visited: usize,
    inspected: usize,
    removed: usize,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    version: u8,
    namespace: String,
    id: String,
    state: String,
}

struct Candidate {
    key: String,
    marker: PathBuf,
    lease: File,
}
pub struct Sweep {
    root: PathBuf,
    pending: PathBuf,
    namespace: String,
    db: PgPool,
    mutation: i64,
    scans: [Option<ReadDir>; 2],
    next_kind: usize,
}
fn private(path: &Path) -> Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.mode() & 0o077 == 0,
        "private snapshot directory required"
    );
    Ok(())
}
impl Sweep {
    fn new(root: PathBuf, dsn: &str, schema: &str, db: PgPool) -> Result<Self> {
        let namespace = company_agent::source_snapshots::namespace(dsn, schema)?;
        let base = root.join(".pending");
        let pending = base.join(&namespace);
        for directory in [&root, &base, &pending] {
            private(directory)?;
        }
        Ok(Self {
            root,
            pending,
            namespace,
            db,
            mutation: super::lock_key(schema, "mutations"),
            scans: [None, None],
            next_kind: 0,
        })
    }
    fn next(&mut self, kind: usize) -> Result<Option<fs::DirEntry>> {
        if self.scans[kind].is_none() {
            self.scans[kind] = Some(fs::read_dir(if kind == 0 {
                &self.pending
            } else {
                &self.root
            })?);
        }
        let entry = self.scans[kind]
            .as_mut()
            .and_then(Iterator::next)
            .transpose()?;
        if entry.is_none() {
            self.scans[kind] = None
        }
        Ok(entry)
    }
    fn candidate(
        &self,
        kind: usize,
        entry: fs::DirEntry,
        cutoff: SystemTime,
    ) -> Result<Option<Candidate>> {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Ok(None);
        };
        let ft = entry.file_type()?;
        let (raw, marker) = if kind == 0 {
            let Some(id) = name.strip_suffix(".json") else {
                return Ok(None);
            };
            if !ft.is_file() {
                return Ok(None);
            }
            (id, entry.path())
        } else {
            if !ft.is_dir() {
                return Ok(None);
            }
            (
                name.strip_prefix(".preparing_").unwrap_or(name),
                entry.path().join(".snapshot"),
            )
        };
        if Uuid::parse_str(raw)
            .ok()
            .is_none_or(|v| v.to_string() != raw)
        {
            return Ok(None);
        }
        let info = match marker.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        if !info.is_file() || info.modified()? > cutoff {
            return Ok(None);
        }
        let lease = match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&marker)
        {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let actual = lease.metadata()?;
        if !actual.is_file()
            || actual.dev() != info.dev()
            || actual.ino() != info.ino()
            || actual.modified()? > cutoff
        {
            return Ok(None);
        }
        match FileExt::try_lock_exclusive(&lease) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        Ok(Some(Candidate {
            key: raw.into(),
            marker,
            lease,
        }))
    }
    async fn inspect(&self, item: Candidate, counts: &mut Counts) -> Result<()> {
        let mut bytes = Vec::new();
        (&item.lease).take(513).read_to_end(&mut bytes)?;
        if bytes.len() > 512 {
            return Ok(());
        }
        let Ok(state) = serde_json::from_slice::<Receipt>(&bytes) else {
            return Ok(());
        };
        if state.version != 1
            || state.id != item.key
            || state.namespace != self.namespace
            || !matches!(state.state.as_str(), "preparing" | "ready")
        {
            return Ok(());
        }
        let mut tx = self.db.begin().await?;
        let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
            .bind(self.mutation)
            .fetch_one(&mut *tx)
            .await?;
        if !locked {
            return Ok(());
        }
        let registered: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM web_jobs WHERE id=$1)")
                .bind(&item.key)
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        if let Ok(current) = item.marker.symlink_metadata() {
            let held = item.lease.metadata()?;
            if !current.is_file() || current.ino() != held.ino() || current.dev() != held.dev() {
                return Ok(());
            }
        } else {
            return Ok(());
        }
        if !registered {
            for directory in [
                self.root.join(&item.key),
                self.root.join(format!(".preparing_{}", item.key)),
            ] {
                match fs::symlink_metadata(&directory) {
                    Ok(meta) if meta.is_dir() => fs::remove_dir_all(directory)?,
                    Ok(_) => bail!("snapshot directory changed during recovery"),
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            counts.removed += 1;
        }
        match fs::remove_file(item.marker) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }
    async fn pass(&mut self, age: Duration, limit: usize, time: Duration) -> Result<Counts> {
        ensure!(
            age >= DAY
                && (1..=1000).contains(&limit)
                && !time.is_zero()
                && time <= Duration::from_secs(10),
            "invalid sweep bounds"
        );
        let start = Instant::now();
        let cutoff = SystemTime::now()
            .checked_sub(age)
            .context("invalid snapshot cutoff")?;
        let mut counts = Counts::default();
        let mut exhausted = [false; 2];
        while counts.visited < limit && exhausted != [true, true] && start.elapsed() < time {
            let kind = self.next_kind;
            self.next_kind = 1 - kind;
            if exhausted[kind] {
                continue;
            }
            let Some(entry) = self.next(kind)? else {
                exhausted[kind] = true;
                continue;
            };
            counts.visited += 1;
            let candidate = match self.candidate(kind, entry, cutoff) {
                Ok(value) => value,
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|v| v.kind() == ErrorKind::NotFound) =>
                {
                    None
                }
                Err(error) => return Err(error),
            };
            if let Some(item) = candidate {
                counts.inspected += 1;
                self.inspect(item, &mut counts).await?;
            }
        }
        Ok(counts)
    }
}

pub struct Maintenance {
    stop: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<Result<()>>,
}
impl Maintenance {
    pub async fn finish(self) -> Result<()> {
        let _ = self.stop.send(true);
        self.task.await?
    }
}
pub fn prepare(schema: &str, db: PgPool, create: bool) -> Result<Sweep> {
    let dsn =
        std::env::var("COMPANY_AGENT_DATABASE_URL").or_else(|_| std::env::var("DATABASE_URL"))?;
    let data = std::env::var_os("DATA_DIR").context("private WebUI data directory required")?;
    let root = PathBuf::from(data).join("company_agent_sources");
    if !create {
        // A fresh or differently configured compatibility host owns its original creation.
        // Never create another namespace merely to test if its configuration matches ours.
        let pending = root.join(".pending");
        let scoped = pending.join(company_agent::source_snapshots::namespace(&dsn, schema)?);
        for path in [&root, &pending, &scoped] {
            let meta = path.symlink_metadata()?;
            ensure!(
                meta.is_dir() && meta.mode() & 0o077 == 0,
                "private snapshot directory required"
            );
        }
    }
    Sweep::new(root, &dsn, schema, db)
}
impl Sweep {
    #[cfg(feature = "python-compat")]
    pub fn scope(&self) -> Result<String> {
        Ok(serde_json::to_string(&(
            &self.namespace,
            self.root.canonicalize()?,
        ))?)
    }
    async fn scheduled_pass(mut self) -> Result<Self> {
        // Directory walking and deletion use blocking filesystem calls. Keep socket I/O
        // and job cancellation responsive even with a single Tokio runtime thread.
        let handle = tokio::runtime::Handle::current();
        Ok(tokio::task::spawn_blocking(move || {
            if handle
                .block_on(self.pass(DAY, 100, Duration::from_millis(100)))
                .is_err()
            {
                eprintln!("snapshot recovery deferred");
            }
            self
        })
        .await?)
    }
    pub async fn start(mut self, initial_before_claim: bool) -> Result<Maintenance> {
        if initial_before_claim {
            self = self.scheduled_pass().await?;
        }
        let (stop, mut shutdown) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(async move {
            if !initial_before_claim {
                self = self.scheduled_pass().await?;
            }
            loop {
                tokio::select! {
                    biased;
                    _=shutdown.changed()=>return Ok(()),
                    _=tokio::time::sleep(Duration::from_secs(300))=>{
                        self=self.scheduled_pass().await?;
                    }
                }
            }
        });
        Ok(Maintenance { stop, task })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use std::{fs::FileTimes, io::Write, os::unix::fs::symlink};
    fn marker(path: &Path, scope: &str, id: &str, version: u8, fresh: bool) -> File {
        let mut file = File::create_new(path).unwrap();
        file.write_all(
            json!({"version":version,"namespace":scope,"id":id,"state":"ready"})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        if !fresh {
            file.set_times(
                FileTimes::new().set_modified(SystemTime::now() - DAY - Duration::from_secs(100)),
            )
            .unwrap();
        }
        file
    }
    fn folder(root: &Path) -> (String, PathBuf) {
        let id = Uuid::new_v4().to_string();
        let path = root.join(&id);
        fs::create_dir(&path).unwrap();
        fs::write(path.join("input_1.txt"), b"fixture").unwrap();
        (id, path)
    }
    #[tokio::test]
    #[ignore = "requires isolated PostgreSQL with canonical agent migrations"]
    async fn postgres_snapshot_orphan_sweep() {
        let dsn = std::env::var("COMPANY_AGENT_TEST_DSN").unwrap();
        let schema = "company_agent_test";
        let db = PgPoolOptions::new()
            .max_connections(4)
            .connect_with(
                dsn.parse::<PgConnectOptions>()
                    .unwrap()
                    .options([("search_path", schema)]),
            )
            .await
            .unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("sources");
        let mut sweep = Sweep::new(root.clone(), &dsn, schema, db.clone()).unwrap();
        let ns = sweep.namespace.clone();
        assert!(sweep
            .pass(Duration::from_secs(86399), 100, Duration::from_secs(1))
            .await
            .is_err());
        let (orphan, orphan_path) = folder(&root);
        let orphan_marker = sweep.pending.join(format!("{orphan}.json"));
        drop(marker(&orphan_marker, &ns, &orphan, 1, false));
        let legacy = Uuid::new_v4().to_string();
        let legacy_path = root.join(format!(".preparing_{legacy}"));
        fs::create_dir(&legacy_path).unwrap();
        drop(marker(
            &legacy_path.join(".snapshot"),
            &ns,
            &legacy,
            1,
            false,
        ));
        let (registered, registered_path) = folder(&root);
        let registered_marker = sweep.pending.join(format!("{registered}.json"));
        drop(marker(&registered_marker, &ns, &registered, 1, false));
        sqlx::query("INSERT INTO web_jobs(id,owner,subject,chat,request_id,request_hash,status,payload,progress,created) VALUES($1,'sweep-owner','oidc','sweep-chat',$1,'hash','done','{}','done',1)").bind(&registered).execute(&db).await.unwrap();
        let (fresh, fresh_path) = folder(&root);
        drop(marker(
            &sweep.pending.join(format!("{fresh}.json")),
            &ns,
            &fresh,
            1,
            true,
        ));
        let (foreign, foreign_path) = folder(&root);
        drop(marker(
            &foreign_path.join(".snapshot"),
            "a-different-database",
            &foreign,
            1,
            false,
        ));
        let (version, version_path) = folder(&root);
        drop(marker(
            &version_path.join(".snapshot"),
            &ns,
            &version,
            2,
            false,
        ));
        let (inflight, locked_path) = folder(&root);
        let lease = marker(
            &sweep.pending.join(format!("{inflight}.json")),
            &ns,
            &inflight,
            1,
            false,
        );
        FileExt::lock_exclusive(&lease).unwrap();
        let (untagged, untagged_path) = folder(&root);
        symlink(&orphan_marker, untagged_path.join(".snapshot")).unwrap();
        let _other_namespace =
            Sweep::new(root.clone(), &dsn, "company_agent_other", db.clone()).unwrap();
        // Junk entries consume visits, but neither type can monopolize later small passes.
        for i in 0..12 {
            fs::write(sweep.pending.join(format!("junk{i}")), b"").unwrap();
        }
        let mut locked = db.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(sweep.mutation)
            .execute(&mut *locked)
            .await
            .unwrap();
        let nothing = sweep.pass(DAY, 100, Duration::from_secs(1)).await.unwrap();
        assert!(nothing.inspected >= 3);
        assert_eq!(nothing.removed, 0);
        assert!(orphan_path.exists() && legacy_path.exists());
        locked.rollback().await.unwrap();
        let mut removed = 0;
        for _ in 0..100 {
            let counts = sweep.pass(DAY, 1, Duration::from_secs(1)).await.unwrap();
            assert!(counts.visited <= 1);
            removed += counts.removed;
            if removed == 2 && !registered_marker.exists() {
                break;
            }
        }
        assert_eq!(removed, 2);
        assert!(!orphan_path.exists() && !legacy_path.exists() && !registered_marker.exists());
        assert!(registered_path.join("input_1.txt").is_file());
        assert!(
            fresh_path.exists()
                && foreign_path.exists()
                && version_path.exists()
                && locked_path.exists()
                && untagged_path.exists()
        );
        assert!(untagged_path
            .join(".snapshot")
            .symlink_metadata()
            .unwrap()
            .is_symlink());
        drop(lease);
        for _ in 0..3 {
            let _ = sweep.pass(DAY, 100, Duration::from_secs(1)).await.unwrap();
        }
        assert!(!locked_path.exists());
        sqlx::query("DELETE FROM web_jobs WHERE id=$1")
            .bind(registered)
            .execute(&db)
            .await
            .unwrap();
        assert!(Uuid::parse_str(&untagged).is_ok());
    }
}

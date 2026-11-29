//! Offline registry migration and verified rollback, coordinated with both runtime leases.
use crate::{
    bootstrap, config,
    storage::{Registry, digest},
};
use fernet::Fernet;
use serde_json::{Value, json};
use sqlx::{Connection, Row, SqliteConnection, sqlite::SqliteConnectOptions};
use std::{
    fmt::Write as _,
    fs,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn private_file(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
        return Err("private regular file required".into());
    }
    Ok(())
}
fn fingerprint(value: &Value) -> String {
    // The original snapshot marker uses Python's sorted compact ensure_ascii JSON.
    let mut value = value.clone();
    value.sort_all_objects();
    let mut encoded = String::new();
    for c in value.to_string().chars() {
        if c.is_ascii() && c != '\u{7f}' {
            encoded.push(c)
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                write!(encoded, "\\u{unit:04x}").unwrap();
            }
        }
    }
    digest(&encoded)
}
async fn snapshot(path: &Path, cipher: &Fernet) -> Result<(Value, i64)> {
    let mut db =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = db.begin().await?;
    let mut records = vec![];
    for r in sqlx::query("SELECT kind,id,subject,data FROM records ORDER BY kind,id")
        .fetch_all(&mut *tx)
        .await?
    {
        let (kind, id, subject, data) = (
            r.try_get::<String, _>(0)?,
            r.try_get::<String, _>(1)?,
            r.try_get::<String, _>(2)?,
            r.try_get::<String, _>(3)?,
        );
        let parsed: Value = serde_json::from_str(&data)?;
        if parsed["id"] != id
            || parsed.get("subject").and_then(Value::as_str).unwrap_or("") != subject
        {
            return Err("source identity mismatch".into());
        }
        if let Some(sealed) = parsed.get("key_box").filter(|v| !v.is_null() && **v != "") {
            let plain = Zeroizing::new(
                cipher
                    .decrypt(sealed.as_str().ok_or("invalid seal")?)
                    .map_err(|_| "invalid device key")?,
            );
            if parsed["key_hash"] != digest(std::str::from_utf8(&plain)?) {
                return Err("source key mismatch".into());
            }
        }
        records.push(json!({"kind":kind,"id":id,"subject":subject,"data":data}));
    }
    let mut audit = vec![];
    for row in sqlx::query("SELECT seq,at,event,subject,device FROM audit ORDER BY seq")
        .fetch_all(&mut *tx)
        .await?
    {
        audit.push(json!({"seq":row.try_get::<i64,_>(0)?,"at":row.try_get::<i64,_>(1)?,"event":row.try_get::<String,_>(2)?,"subject":row.try_get::<String,_>(3)?,"device":row.try_get::<String,_>(4)?}));
    }
    let mut limits = vec![];
    for row in sqlx::query("SELECT id,count,until FROM limits ORDER BY id")
        .fetch_all(&mut *tx)
        .await?
    {
        limits.push(json!({"id":row.try_get::<String,_>(0)?,"count":row.try_get::<i32,_>(1)?,"until":row.try_get::<i64,_>(2)?}));
    }
    let mut high_water = audit
        .last()
        .and_then(|r| r["seq"].as_i64())
        .unwrap_or(0)
        .max(0);
    let has_sequence: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='sqlite_sequence')",
    )
    .fetch_one(&mut *tx)
    .await?;
    if has_sequence {
        let last: Option<i64> =
            sqlx::query_scalar("SELECT seq FROM sqlite_sequence WHERE name='audit'")
                .fetch_optional(&mut *tx)
                .await?;
        high_water = high_water.max(last.unwrap_or(0));
    }
    tx.commit().await?;
    Ok((
        json!({"records":records,"audit":audit,"limits":limits}),
        high_water,
    ))
}
fn offline_state() -> Result<(PathBuf, fs::File, Zeroizing<String>)> {
    let dir = PathBuf::from(std::env::var("AI_ACCESS_STATE_DIR")?);
    let md = fs::symlink_metadata(&dir)?;
    if !dir.is_absolute() || !md.is_dir() || md.permissions().mode() & 0o077 != 0 {
        return Err("private state directory required".into());
    }
    let keyfile = dir.join("access.key");
    private_file(&keyfile)?;
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join("service.lock"))?;
    if !lock.metadata()?.is_file() {
        return Err("invalid lease file".into());
    }
    fs2::FileExt::try_lock_exclusive(&lock)?;
    let key = Zeroizing::new(fs::read_to_string(&keyfile)?);
    Ok((dir, lock, key))
}
pub(super) async fn run(apply: bool) -> Result<()> {
    let (dsn, schema) = config::registry_options()?;
    let (dir, _source_lease, key) = offline_state()?;
    let source = dir.join("access.sqlite3");
    private_file(&source)?;
    let (snapshot, high_water) =
        snapshot(&source, &Fernet::new(&key).ok_or("invalid registry key")?).await?;
    let hash = fingerprint(&snapshot);
    let counts: serde_json::Map<String, Value> = snapshot
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), json!(v.as_array().unwrap().len())))
        .collect();
    let mut report = json!({"applied":apply,"counts":counts,"snapshot_sha256":hash});
    if apply {
        bootstrap::open(&dsn, &schema, &dir, true).await?;
        let registry = Registry::connect(&dsn, &schema).await?;
        let mut tx = registry.pool.begin().await?;
        let legacy: Option<String> =
            sqlx::query_scalar("SELECT legacy_hash FROM registry_metadata WHERE id=1 FOR UPDATE")
                .fetch_one(&mut *tx)
                .await?;
        if let Some(prior) = legacy {
            if prior != hash {
                return Err("changed source".into());
            }
            report["already_imported"] = json!(true);
        } else {
            let present:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM records) OR EXISTS(SELECT FROM audit) OR EXISTS(SELECT FROM limits)").fetch_one(&mut *tx).await?;
            if present {
                return Err("nonempty destination".into());
            }
            let mut typed = snapshot;
            for row in typed["records"].as_array_mut().unwrap() {
                row["data"] =
                    serde_json::from_str(row["data"].as_str().ok_or("invalid source data")?)?;
            }
            for (table, order) in [("records", "kind,id"), ("audit", "seq"), ("limits", "id")] {
                let insert = format!(
                    "INSERT INTO {table} SELECT * FROM jsonb_populate_recordset(NULL::{table},$1)"
                );
                sqlx::query(&insert)
                    .bind(&typed[table])
                    .execute(&mut *tx)
                    .await?;
                let check = format!(
                    "SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY {order}),'[]'::jsonb) FROM {table} t"
                );
                let rows: Value = sqlx::query_scalar(&check).fetch_one(&mut *tx).await?;
                if rows != typed[table] {
                    return Err("destination mismatch".into());
                }
            }
            sqlx::query("SELECT setval(pg_get_serial_sequence('audit','seq'),$1,$2)")
                .bind(high_water.max(1))
                .bind(high_water > 0)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE registry_metadata SET legacy_hash=$1 WHERE id=1")
                .bind(hash)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

/// Retain the deployed SQLite indexes and the old service's INSERT/UPSERT contract.
/// AUTOINCREMENT additionally preserves sequence allocations even when their audit rows were pruned.
const ROLLBACK_SCHEMA: &str = "
CREATE TABLE records(kind TEXT NOT NULL,id TEXT NOT NULL,subject TEXT NOT NULL,data TEXT NOT NULL,PRIMARY KEY(kind,id));
CREATE INDEX owner ON records(kind,subject);
CREATE UNIQUE INDEX device_hash ON records(json_extract(data,'$.key_hash')) WHERE kind='device';
CREATE TABLE audit(seq INTEGER PRIMARY KEY AUTOINCREMENT,at INTEGER NOT NULL,event TEXT NOT NULL,subject TEXT NOT NULL,device TEXT NOT NULL);
CREATE TABLE limits(id TEXT PRIMARY KEY,count INTEGER NOT NULL,until INTEGER NOT NULL);";

fn unused_destination(output: &Path) -> Result<()> {
    for suffix in ["", "-journal", "-wal", "-shm"] {
        let mut path = output.as_os_str().to_owned();
        path.push(suffix);
        match fs::symlink_metadata(path) {
            Ok(_) => return Err("destination already in use".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub(super) async fn export(output: &Path) -> Result<()> {
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let md = fs::symlink_metadata(parent)?;
    if !md.is_dir() || md.permissions().mode() & 0o077 != 0 || output.file_name().is_none() {
        return Err("private output directory required".into());
    }
    unused_destination(output)?;
    let (options, schema) = config::registry_options()?;
    let (_dir, _source_lease, key) = offline_state()?;
    let cipher = Fernet::new(&key).ok_or("invalid registry key")?;
    let registry = Registry::connect(&options, &schema).await?;
    let mut pg = registry.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *pg)
        .await?;
    let expected: String = sqlx::query_scalar("SELECT key_hash FROM registry_metadata WHERE id=1")
        .fetch_one(&mut *pg)
        .await?;
    if expected != digest(&key) {
        return Err("mismatched registry key".into());
    }
    let high_water: i64 = sqlx::query_scalar("SELECT greatest(coalesce(pg_sequence_last_value(pg_get_serial_sequence('audit','seq')::regclass),0),coalesce(max(seq),0)) FROM audit")
        .fetch_one(&mut *pg).await?;
    let file = tempfile::NamedTempFile::new_in(parent)?;
    let mut db =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(file.path())).await?;
    let mut sqlite = db.begin().await?;
    sqlx::raw_sql(ROLLBACK_SCHEMA).execute(&mut *sqlite).await?;
    let mut records = vec![];
    for (kind,id,subject,data) in sqlx::query_as::<_,(String,String,String,String)>("SELECT kind,id,subject,data::text FROM records ORDER BY kind COLLATE \"C\",id COLLATE \"C\"")
        .fetch_all(&mut *pg).await? {
        sqlx::query("INSERT INTO records VALUES(?,?,?,?)").bind(&kind).bind(&id).bind(&subject).bind(&data)
            .execute(&mut *sqlite).await?;
        records.push(json!({"kind":kind,"id":id,"subject":subject,"data":data}));
    }
    let mut audit = vec![];
    for (seq, at, event, subject, device) in
        sqlx::query_as::<_, (i64, i64, String, String, String)>(
            "SELECT seq,at,event,subject,device FROM audit ORDER BY seq",
        )
        .fetch_all(&mut *pg)
        .await?
    {
        sqlx::query("INSERT INTO audit VALUES(?,?,?,?,?)")
            .bind(seq)
            .bind(at)
            .bind(&event)
            .bind(&subject)
            .bind(&device)
            .execute(&mut *sqlite)
            .await?;
        audit.push(json!({"seq":seq,"at":at,"event":event,"subject":subject,"device":device}));
    }
    sqlx::query("DELETE FROM sqlite_sequence WHERE name='audit'")
        .execute(&mut *sqlite)
        .await?;
    sqlx::query("INSERT INTO sqlite_sequence(name,seq) VALUES('audit',?)")
        .bind(high_water)
        .execute(&mut *sqlite)
        .await?;
    let mut limits = vec![];
    for (id, count, until) in sqlx::query_as::<_, (String, i32, i64)>(
        "SELECT id,count,until FROM limits ORDER BY id COLLATE \"C\"",
    )
    .fetch_all(&mut *pg)
    .await?
    {
        sqlx::query("INSERT INTO limits VALUES(?,?,?)")
            .bind(&id)
            .bind(count)
            .bind(until)
            .execute(&mut *sqlite)
            .await?;
        limits.push(json!({"id":id,"count":count,"until":until}));
    }
    pg.commit().await?;
    sqlite.commit().await?;
    db.close().await?;

    let (actual, exported_high_water) = snapshot(file.path(), &cipher).await?;
    if actual != json!({"records":records,"audit":audit,"limits":limits})
        || exported_high_water != high_water
    {
        return Err("rollback verification failed".into());
    }
    let report = json!({"counts":{"records":records.len(),"audit":audit.len(),"limits":limits.len()},
        "snapshot_sha256":fingerprint(&actual),"audit_high_water":high_water});
    file.as_file().sync_all()?;
    unused_destination(output)?;
    file.persist_noclobber(output)?;
    fs::File::open(parent)?.sync_all()?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

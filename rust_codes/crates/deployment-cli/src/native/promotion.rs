//! Verify the deployment's file and database promotion receipts before any worker starts.
use super::{Settings, environment};
use anyhow::{Context, Result, ensure};
use clap::Args;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Args)]
pub(super) struct Options {
    #[arg(long)]
    receipts: PathBuf,
    #[arg(long)]
    database: String,
    #[arg(long)]
    owner: String,
}

fn read_json(path: &Path) -> Result<Value> {
    serde_json::from_slice(&fs::read(path)?).context("invalid promotion receipt")
}
fn promoted_oid(args: &Options) -> Result<u32> {
    let dir = &args.receipts;
    let marker = fs::read(dir.join("b-final-cutover.json"))
        .context("final source freeze receipt unavailable")?;
    let digest = format!("{:x}", Sha256::digest(marker));
    let files = fs::read_to_string(dir.join("files-final.verified"))
        .context("file transfer receipt unavailable")?;
    let fields = files.split_whitespace().collect::<Vec<_>>();
    ensure!(
        fields.len() == 2 && fields[0] == digest,
        "file transfer does not match the final source freeze"
    );
    let mut heads = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(tag) = name
            .to_str()
            .and_then(|s| s.strip_prefix("a-postgres-swap-status-"))
            .and_then(|s| s.strip_suffix(".json"))
        else {
            continue;
        };
        let Some(id) = tag.strip_prefix("final-") else {
            continue;
        };
        if !(1..=42).contains(&id.len())
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            continue;
        }
        let status = read_json(&entry.path())?;
        if status["tag"] != tag
            || status["mode"] != "promote"
            || status["state"] != "after"
            || status["active_databases"]["openwebui"] != args.database
        {
            continue;
        }
        let intent_path = dir.join(format!("a-postgres-swap-intent-{tag}.json"));
        if !intent_path.try_exists()? {
            continue;
        }
        let intent = read_json(&intent_path)?;
        if intent["tag"] != tag || intent["source_marker_sha256"] != digest {
            continue;
        }
        let rows = intent["rows"]
            .as_array()
            .context("invalid database promotion manifest")?
            .iter()
            .filter(|r| {
                r["profile"] == "openwebui"
                    && r["active"] == args.database
                    && r["owner"] == args.owner
            })
            .collect::<Vec<_>>();
        if let [row] = rows.as_slice() {
            let oid = row["new_oid"]
                .as_str()
                .and_then(|n| n.parse::<u32>().ok())
                .context("invalid database OID in promotion manifest")?;
            heads.push(oid);
        }
    }
    match heads.as_slice() {
        [oid] => Ok(*oid),
        _ => anyhow::bail!("expected one verified WebUI database promotion"),
    }
}
pub(super) fn check(cfg: &Settings, args: &Options) -> Result<()> {
    let oid = promoted_oid(args)?;
    let mut section = cfg
        .get("webui")
        .context("missing webui configuration")?
        .clone();
    environment::normalize_database_urls(&mut section);
    let dsn = section
        .get("DATABASE_URL")
        .context("missing WebUI database URL")?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(8), async {
            let mut db=PgConnection::connect(dsn).await.context("cannot connect to the configured WebUI database")?;
            let row:(String,String,String,i64,bool,bool)=sqlx::query_as("SELECT current_database()::text, current_user::text, pg_get_userbyid(datdba)::text, oid::int8, datallowconn, current_setting('transaction_read_only')='off' FROM pg_database WHERE datname=current_database()").fetch_one(&mut db).await.context("cannot verify the current database")?;
            ensure!(row==(args.database.clone(),args.owner.clone(),args.owner.clone(),i64::from(oid),true,true),"the active database, owner, OID or write mode differs from the promotion");
            Ok::<(),anyhow::Error>(())
        }).await.context("database verification timed out")?
    })?;
    println!("Verified file transfer receipt and active PostgreSQL database promotion.");
    Ok(())
}

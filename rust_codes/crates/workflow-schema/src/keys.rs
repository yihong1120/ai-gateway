//! Explicit key initialization for a fresh installation. Never replace an existing key.
use super::{Result, Service};
use base64::{Engine, engine::general_purpose::URL_SAFE};
use rand::RngCore;
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection};
use std::{
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;
enum Key {
    Checkpoint,
    Nas,
    Eip,
}
impl Key {
    fn records(&self) -> &[&'static str] {
        match self {
            Self::Checkpoint => &[
                "checkpoints",
                "checkpoint_blobs",
                "checkpoint_writes",
                "rust_agent_chat_v1",
            ],
            Self::Nas => &["nas_bindings"],
            Self::Eip => &[
                "accounts",
                "tasks",
                "processing_chunks",
                "shared_content_cache",
                "document_analysis_results",
                "calendar_managed_events",
                "pending_clarifications",
                "clarification_outputs",
                "clarification_output_reviews",
                "native_manual_handles",
                "native_manual_jobs",
            ],
        }
    }
    fn valid(&self, b: &[u8]) -> bool {
        match self {
            Self::Eip => URL_SAFE
                .decode(b)
                .is_ok_and(|v| Zeroizing::new(v).len() == 32),
            _ => b.len() == 32,
        }
    }
}
fn private_parent(path: &Path) -> Result<&Path> {
    let parent = path
        .parent()
        .filter(|p| p.is_absolute())
        .ok_or("expected absolute key location")?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let md = fs::symlink_metadata(parent)?;
    if !md.is_dir() || md.mode() & 0o077 != 0 {
        return Err("key directory must be private".into());
    }
    Ok(parent)
}
async fn ensure(db: &mut PgConnection, schema: &str, key: Key, path: &Path) -> Result<()> {
    let parent = private_parent(path)?;
    let mut tx = db.begin().await?;
    match key {
        Key::Eip => {
            let name = format!(
                "official-document-key:{}",
                path.to_str().ok_or("invalid key path")?
            );
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
                .bind(name)
                .execute(&mut *tx)
                .await?;
        }
        _ => {
            let hash = Sha256::digest(format!("{schema}:dev_key_setup"));
            sqlx::query("SELECT pg_advisory_xact_lock($1)")
                .bind(i64::from_be_bytes(hash[..8].try_into()?))
                .execute(&mut *tx)
                .await?;
        }
    }
    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => {
            let md = file.metadata()?;
            if !md.is_file() || md.mode() & 0o077 != 0 {
                return Err("invalid existing key permissions".into());
            }
            let mut content = Zeroizing::new(Vec::new());
            file.take(65).read_to_end(&mut content)?;
            if !key.valid(&content) {
                return Err("invalid existing key".into());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            for table in key.records() {
                let name = format!("{schema}.{table}");
                let installed: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
                    .bind(&name)
                    .fetch_one(&mut *tx)
                    .await?;
                if installed
                    && sqlx::query_scalar::<_, bool>(&format!("SELECT EXISTS(SELECT FROM {name})"))
                        .fetch_one(&mut *tx)
                        .await?
                {
                    return Err("restore the existing key for stored encrypted records".into());
                }
            }
            let mut bytes = Zeroizing::new([0u8; 32]);
            rand::rngs::OsRng.try_fill_bytes(&mut *bytes)?;
            let mut temp = tempfile::NamedTempFile::new_in(parent)?;
            if matches!(key, Key::Eip) {
                temp.write_all(Zeroizing::new(URL_SAFE.encode(*bytes)).as_bytes())?;
            } else {
                temp.write_all(bytes.as_slice())?
            }
            temp.as_file().sync_all()?;
            temp.persist_noclobber(path)?;
            File::open(parent)?.sync_all()?;
        }
        Err(e) => return Err(e.into()),
    }
    tx.commit().await?;
    Ok(())
}
impl Service {
    pub async fn init_keys(self, db: &mut PgConnection, schema: &str) -> Result<()> {
        self.ensure(db, schema, false).await?;
        match self {
            Service::Agent => {
                let dir = PathBuf::from(env::var_os("DATA_DIR").ok_or("set DATA_DIR")?)
                    .join("company_agent");
                ensure(db, schema, Key::Checkpoint, &dir.join("checkpoint.key")).await?;
                ensure(db, schema, Key::Nas, &dir.join("nas.key")).await?;
            }
            Service::Eip => {
                let path = env::var_os("EIP_AUTOMATION_KEY_FILE")
                    .map(PathBuf::from)
                    .or_else(|| {
                        env::var_os("HOME").map(|p| {
                            PathBuf::from(p)
                                .join(".local/state/ai-gateway/secrets/eip-automation.key")
                        })
                    })
                    .ok_or("missing EIP key path")?;
                ensure(db, schema, Key::Eip, &path).await?;
            }
        }
        Ok(())
    }
}

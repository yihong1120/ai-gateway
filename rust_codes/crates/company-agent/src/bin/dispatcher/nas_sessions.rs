//! Overlapping reads for one immutable owner binding borrow one authenticated DSM session.
//! The account-wide database lock excludes other bindings, processes and login tests through logout.
use super::Engine;
use anyhow::{ensure, Context, Result};
use company_agent::synology::Session;
use reqwest::Url;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{oneshot, watch};

struct Group {
    hash: String,
    ready: watch::Receiver<Option<Arc<Session>>>,
    closed: oneshot::Receiver<bool>,
}

pub(super) struct Lease(Arc<Group>);

impl Lease {
    pub(super) async fn session(&self) -> Result<Arc<Session>> {
        let mut ready = self.0.ready.clone();
        let state = ready
            .wait_for(Option::is_some)
            .await
            .context("NAS session unavailable")?;
        Ok(Arc::clone(state.as_ref().expect("ready session")))
    }

    // The final reader joins logout. Dropping a reader on cancellation also wakes the lifecycle task.
    pub(super) async fn finish(self) -> Result<()> {
        if let Some(Group { ready, closed, .. }) = Arc::into_inner(self.0) {
            drop(ready);
            ensure!(closed.await.unwrap_or(false), "NAS session unavailable");
        }
        Ok(())
    }
}

pub(super) struct Sessions {
    pool: PgPool,
    groups: Mutex<HashMap<(String, String), Weak<Group>>>,
}

impl Sessions {
    pub(super) fn new(pool: PgPool) -> Self {
        Self {
            pool,
            groups: Mutex::default(),
        }
    }

    pub(super) async fn close(&self) {
        self.pool.close().await;
    }

    pub(super) fn lease(
        &self,
        owner: &str,
        revision: &str,
        hash: &str,
        schema: &str,
    ) -> Result<Lease> {
        let mut groups = self
            .groups
            .lock()
            .map_err(|_| anyhow::anyhow!("NAS sessions unavailable"))?;
        groups.retain(|_, group| group.strong_count() > 0);
        let key = (owner.to_owned(), revision.to_owned());
        if let Some(group) = groups.get(&key).and_then(Weak::upgrade) {
            ensure!(group.hash == hash, "NAS account changed");
            return Ok(Lease(group));
        }
        let (ready_tx, ready) = watch::channel(None);
        let (closed_tx, closed) = oneshot::channel();
        let group = Arc::new(Group {
            hash: hash.to_owned(),
            ready,
            closed,
        });
        groups.insert(key.clone(), Arc::downgrade(&group));
        let digest = Sha256::digest(format!("{schema}:nas-session:{hash}"));
        let lock = i64::from_be_bytes(digest[..8].try_into()?);
        let pool = self.pool.clone();
        let hash = hash.to_owned();
        tokio::spawn(async move {
            let result = serve(pool, key, hash, lock, ready_tx).await;
            let _ = closed_tx.send(result.is_ok());
        });
        Ok(Lease(group))
    }
}

async fn serve(
    pool: PgPool,
    (owner, revision): (String, String),
    hash: String,
    lock: i64,
    ready: watch::Sender<Option<Arc<Session>>>,
) -> Result<()> {
    let acquire = async {
        let mut tx = pool.begin().await?;
        sqlx::query("SET LOCAL statement_timeout='55000'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(lock)
            .execute(&mut *tx)
            .await?;
        let (cred, actual_hash) = Engine::nas_credentials(&mut tx, &owner, &revision).await?;
        ensure!(actual_hash == hash, "NAS account changed");
        anyhow::Ok((tx, cred))
    };
    let (tx, cred) = tokio::select! {
        result = acquire => result?,
        _ = ready.closed() => return Ok(()),
    };
    let origin = Url::parse(
        &std::env::var("COMPANY_AGENT_NAS_CONNECT_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| cred.url.clone()),
    )?;
    let session =
        Arc::new(Session::new(&origin).map_err(|_| anyhow::anyhow!("invalid NAS origin"))?);
    session
        .login(&cred.account, &cred.password)
        .await
        .map_err(|_| anyhow::anyhow!("NAS login unavailable"))?;
    drop(cred);
    ready.send_replace(Some(session.clone()));
    ready.closed().await;
    session
        .logout()
        .await
        .map_err(|_| anyhow::anyhow!("NAS logout unavailable"))?;
    tx.commit().await?;
    Ok(())
}

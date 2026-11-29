//! Standalone hourly discovery and opt-in document delivery.
use crate::now;
use company_netask::AccountStore;
use document_workflow::{
    Result,
    catalog::OutputCatalog,
    discovery::FolderSnapshot,
    scheduler::{Claim, Completion, Scheduler},
};
use serde::Serialize;
use sqlx::PgPool;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::task::JoinSet;

const POLL: Duration = Duration::from_secs(15);

#[derive(Clone, Serialize)]
pub(super) struct ScanHealth {
    pub status: &'static str,
    mode: &'static str,
    failures: u64,
    last_error_type: Option<&'static str>,
    last_success: Option<f64>,
    retry_at: Option<f64>,
    successes: u64,
    standby_count: u64,
    pub active_accounts: usize,
}

#[derive(Clone)]
pub(super) struct Monitor(Arc<Mutex<ScanHealth>>);

impl Monitor {
    pub fn new(delivery: bool) -> Self {
        Self(Arc::new(Mutex::new(ScanHealth {
            status: "starting",
            mode: if delivery {
                "document_delivery"
            } else {
                "discovery"
            },
            failures: 0,
            last_error_type: None,
            last_success: None,
            retry_at: None,
            successes: 0,
            standby_count: 0,
            active_accounts: 0,
        })))
    }

    fn update(&self, change: impl FnOnce(&mut ScanHealth)) {
        change(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()));
    }

    pub fn snapshot(&self) -> ScanHealth {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub async fn supervise(
        &self,
        catalog: OutputCatalog,
        accounts: AccountStore,
        webui: PgPool,
        slots: usize,
        delivery: Option<crate::App>,
    ) {
        loop {
            let acquired = if delivery.is_some() {
                Scheduler::acquire(catalog.clone(), slots).await
            } else {
                Scheduler::acquire_for_scan(catalog.clone(), slots).await
            };
            let result = match acquired {
                Ok(Some(lease)) => {
                    self.update(|h| {
                        h.status = "running";
                        h.retry_at = None;
                    });
                    self.dispatch(lease, &catalog, &accounts, &webui, delivery.as_ref())
                        .await
                }
                Ok(None) => {
                    self.update(|h| {
                        h.status = "standby";
                        h.standby_count += 1;
                    });
                    Ok(())
                }
                Err(error) => Err(error),
            };
            self.update(|h| {
                h.active_accounts = 0;
                if result.is_err() {
                    h.status = "backoff";
                    h.failures += 1;
                    h.last_error_type = Some("SchedulerError");
                }
                h.retry_at = Some(now() + POLL.as_secs_f64());
            });
            tokio::time::sleep(POLL).await;
        }
    }

    async fn dispatch(
        &self,
        lease: Scheduler,
        catalog: &OutputCatalog,
        accounts: &AccountStore,
        webui: &PgPool,
        delivery: Option<&crate::App>,
    ) -> Result<()> {
        let lease = Arc::new(tokio::sync::Mutex::new(lease));
        let mut tasks = JoinSet::new();
        let result = async {
            loop {
                let claims = lease.lock().await.claim().await?;
                for claim in claims {
                    let (catalog, accounts, webui) =
                        (catalog.clone(), accounts.clone(), webui.clone());
                    let lease = lease.clone();
                    let app = delivery.cloned();
                    tasks.spawn(async move {
                        let scan = scan(&catalog, &accounts, &webui, &claim, &lease, app.as_ref()).await;
                        if let Some(app) = app {
                            deliver(&app, &lease, claim, scan).await
                        } else {
                            lease.lock().await.finish_scan(claim, scan.ok()).await
                        }
                    });
                }
                self.update(|h| h.active_accounts = tasks.len());
                tokio::select! {
                    Some(outcome) = tasks.join_next(), if !tasks.is_empty() => {
                        let success = outcome??;
                        self.update(|h| {
                            if success {
                                h.last_success = Some(now());
                                h.successes += 1;
                            } else {
                                h.failures += 1;
                                h.last_error_type = Some(if delivery.is_some() { "DeliveryError" } else { "DiscoveryError" });
                            }
                        });
                    }
                    _ = tokio::time::sleep(POLL) => {}
                }
            }
        }
        .await;
        tasks.shutdown().await;
        result
    }
}

async fn deliver(
    app: &crate::App,
    lease: &tokio::sync::Mutex<Scheduler>,
    claim: Claim,
    snapshot: Result<FolderSnapshot>,
) -> Result<bool> {
    let batch = match snapshot {
        Ok(snapshot) => lease.lock().await.admit_delivery(&claim, snapshot).await,
        Err(error) => Err(error),
    };
    let mut success = batch.is_ok();
    if let Ok((pid, tasks)) = batch {
        for task in tasks {
            if crate::document_jobs::background::run(app, &claim, pid, task)
                .await
                .is_err()
            {
                success = false;
            }
        }
    }
    lease
        .lock()
        .await
        .finish_delivery(Completion {
            owner: claim.owner,
            generation: claim.generation,
            error_type: (!success).then(|| "DeliveryError".to_owned()),
        })
        .await?;
    Ok(success)
}

async fn scan(
    catalog: &OutputCatalog,
    accounts: &AccountStore,
    webui: &PgPool,
    claim: &Claim,
    lease: &tokio::sync::Mutex<Scheduler>,
    app: Option<&crate::App>,
) -> Result<FolderSnapshot> {
    let authorised = || async {
        let authorised: bool = sqlx::query_scalar(
            r#"SELECT EXISTS(SELECT 1 FROM "user" WHERE id=$1 AND role IN ('user','admin'))"#,
        )
        .bind(&claim.owner)
        .fetch_one(webui)
        .await?;
        if !authorised {
            catalog
                .pause_binding(
                    &claim.owner,
                    &crate::bindings::generation(),
                    Some(&claim.generation),
                )
                .await?;
        }
        Ok(authorised)
    };
    catalog
        .scan_account_with(
            accounts,
            &claim.owner,
            &claim.generation,
            authorised,
            async |session| {
                if let Some(app) = app {
                    let allowed = || async {
                        if !authorised().await.map_err(|_| crate::Error::host())?
                            || !lease
                                .lock()
                                .await
                                .active_delivery_claim(claim)
                                .await
                                .map_err(|_| crate::Error::stale())?
                        {
                            return Err(crate::Error::stale());
                        }
                        session.verify().await.map_err(|_| crate::Error::stale())
                    };
                    allowed().await.map_err(|e| e.1)?;
                    crate::calendar::cleanup(app, session, None, &allowed)
                        .await
                        .map_err(|e| e.1)?;
                }
                Ok(())
            },
        )
        .await
}

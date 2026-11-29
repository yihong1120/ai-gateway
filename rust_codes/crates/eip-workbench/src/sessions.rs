//! Browser EIP cookies stay in the workbench process. Each durable credential change fences prior handles.
use crate::{App, Error, Link, Result, bindings, now};
use company_netask::Session;
use document_workflow::bindings::Secret;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

#[derive(Clone)]
struct Entry {
    account: String,
    link: Link,
    session: Arc<Session>,
    slot: Arc<OwnedSemaphorePermit>,
}
struct Memory {
    links: HashMap<String, Entry>,
    attempts: HashMap<String, Vec<f64>>,
    sweeps: u64,
    last_sweep: Option<f64>,
}
impl Memory {
    fn purge(&mut self) {
        let at = now();
        self.links.retain(|_, e| e.link.expires > at);
        self.attempts.retain(|_, a| {
            a.retain(|t| *t > at - 300.0);
            !a.is_empty()
        });
    }
}
#[derive(Clone)]
pub(super) struct Sessions {
    gates: Arc<[Mutex<()>; 64]>,
    #[cfg(test)]
    fixture: Option<u16>,
    state: Arc<Mutex<Memory>>,
    slots: Arc<Semaphore>,
}
impl Sessions {
    pub fn new() -> Self {
        Self {
            #[cfg(test)]
            fixture: None,
            gates: Arc::new(std::array::from_fn(|_| Mutex::new(()))),
            slots: Arc::new(Semaphore::new(64)),
            state: Arc::new(Mutex::new(Memory {
                links: HashMap::new(),
                attempts: HashMap::new(),
                sweeps: 0,
                last_sweep: None,
            })),
        }
    }
    #[cfg(test)]
    pub fn for_fixture(port: u16) -> Self {
        Self {
            fixture: Some(port),
            ..Self::new()
        }
    }
    async fn authenticate(&self, secret: &Secret) -> company_netask::Result<Session> {
        #[cfg(test)]
        if let Some(port) = self.fixture {
            return Session::manual_login_loopback(port, &secret.account, &secret.password).await;
        }
        Session::manual_login(&secret.account, &secret.password).await
    }
    pub(super) fn lock(&self, owner: &str) -> &Mutex<()> {
        let hash = Sha256::digest(owner.as_bytes());
        &self.gates[usize::from(u16::from_be_bytes([hash[0], hash[1]])) % self.gates.len()]
    }
    pub async fn sweep(&self) {
        let mut memory = self.state.lock().await;
        memory.purge();
        memory.sweeps += 1;
        memory.last_sweep = Some(now());
    }
    pub fn supervise(&self) {
        let sessions = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(30));
            loop {
                tick.tick().await;
                sessions.sweep().await;
            }
        });
    }
    pub async fn heartbeat(&self) -> Value {
        let state = self.state.lock().await;
        let stopped = json!({"status":"stopped","failures":0,"last_error_type":null,"last_success":null,"retry_at":null,"successes":0,"standby_count":0});
        let mut cleanup = stopped.clone();
        cleanup["status"] = json!("running");
        cleanup["last_success"] = json!(state.last_sweep);
        cleanup["successes"] = json!(state.sweeps);
        json!({"workers":{"scheduler":stopped,"cleanup":cleanup,"outputs":stopped}})
    }
    async fn reserve(&self, owner: &str, limit_login: bool) -> Result<Arc<OwnedSemaphorePermit>> {
        let mut memory = self.state.lock().await;
        memory.purge();
        if limit_login {
            if memory.attempts.len() >= 256 && !memory.attempts.contains_key(owner) {
                return Err(Self::rate());
            }
            let attempts = memory.attempts.entry(owner.into()).or_default();
            if attempts.len() >= 5 {
                return Err(Self::rate());
            }
            attempts.push(now());
        }
        if let Some(e) = memory.links.get(owner) {
            return Ok(e.slot.clone());
        }
        self.slots
            .clone()
            .try_acquire_owned()
            .map(Arc::new)
            .map_err(|_| Error(400, "連線數已滿，請稍後再試。".into()))
    }
    fn rate() -> Error {
        Error(400, "登入嘗試太頻繁，請五分鐘後再試。".into())
    }
    async fn installed(&self, owner: &str) -> Option<Entry> {
        let mut state = self.state.lock().await;
        state.purge();
        state.links.get(owner).cloned()
    }
    async fn install(
        &self,
        owner: &str,
        session: Session,
        account: &str,
        binding: Option<String>,
        slot: Arc<OwnedSemaphorePermit>,
        generation: Option<String>,
    ) -> Link {
        let link = Link {
            generation: generation.unwrap_or_else(bindings::generation),
            binding,
            identity: session.identity().to_owned(),
            expires: now() + 7200.0,
            legacy_count: 0,
            busy: false,
        };
        self.state.lock().await.links.insert(
            owner.into(),
            Entry {
                account: account.into(),
                link: link.clone(),
                session: Arc::new(session),
                slot,
            },
        );
        link
    }
    pub async fn login(
        &self,
        app: &App,
        owner: &str,
        secret: &Secret,
        persist: bool,
        automatic: bool,
    ) -> Result<Link> {
        let _guard = self.lock(owner).lock().await;
        let slot = self.reserve(owner, true).await?;
        let session = self
            .authenticate(secret)
            .await
            .map_err(|_| bindings::rejection())?;
        let binding = if persist {
            let generation = bindings::generation();
            app.catalog
                .bind_account(owner, session.identity(), secret, &generation, automatic)
                .await
                .map_err(bindings::state_error)?;
            Some(generation)
        } else {
            app.catalog
                .forget_account(owner)
                .await
                .map_err(bindings::state_error)?;
            None
        };
        Ok(self
            .install(owner, session, &secret.account, binding, slot, None)
            .await)
    }
    async fn saved(&self, app: &App, owner: &str, previous: Option<&Entry>) -> Result<Link> {
        let saved = app
            .catalog
            .saved_binding(owner)
            .await
            .map_err(bindings::state_error)?
            .ok_or_else(|| {
                Error(
                    400,
                    "沒有已保存的 EIP 憑證。請重新綁定；僅短期登入者過期後仍需輸入帳密。".into(),
                )
            })?;
        let slot = self.reserve(owner, false).await?;
        // The store verifies the authenticated remote identity and checks the current owner/generation
        // before and after each remote read. It keeps no plaintext credentials in the session.
        let session = app
            .accounts
            .session(owner, &saved.generation)
            .await
            .map_err(|e| match e {
                company_netask::Error::Authentication => bindings::rejection(),
                company_netask::Error::Binding => {
                    Error(400, "EIP 登入身分或綁定已變更，請重新連結。".into())
                }
                _ => Error::host(),
            })?;
        if session.identity() != saved.identity
            || !app
                .accounts
                .has_generation(owner, &saved.generation)
                .await
                .map_err(|_| Error::host())?
        {
            return Err(Error(400, "EIP 登入身分或綁定已變更，請重新連結。".into()));
        }
        let generation = previous
            .filter(|p| {
                p.link.binding.as_ref() == Some(&saved.generation)
                    && p.link.identity == saved.identity
            })
            .map(|p| p.link.generation.clone());
        Ok(self
            .install(
                owner,
                session,
                &saved.secret.account,
                Some(saved.generation),
                slot,
                generation,
            )
            .await)
    }
    pub async fn link(&self, app: &App, owner: &str, force: bool) -> Result<Link> {
        let _guard = self.lock(owner).lock().await;
        let previous = self.installed(owner).await;
        if !force
            && let Some(e) = &previous
            && self.valid(app, owner, e).await?
        {
            return Ok(e.link.clone());
        }
        self.saved(app, owner, previous.as_ref()).await
    }
    async fn valid(&self, app: &App, owner: &str, entry: &Entry) -> Result<bool> {
        Ok(match &entry.link.binding {
            Some(g) => app
                .accounts
                .has_generation(owner, g)
                .await
                .map_err(|_| Error::host())?,
            None => app
                .catalog
                .account_generation(owner)
                .await
                .map_err(|_| Error::host())?
                .is_none(),
        })
    }
    pub async fn current(&self, app: &App, owner: &str, link: &Link) -> Result<Arc<Session>> {
        let e = self.installed(owner).await.ok_or_else(Error::stale)?;
        if e.link.generation != link.generation || !self.valid(app, owner, &e).await? {
            return Err(Error::stale());
        }
        Ok(e.session)
    }
    pub async fn view(&self, app: &App, owner: &str) -> Result<Value> {
        let _guard = self.lock(owner).lock().await;
        if let Some(entry) = self.installed(owner).await
            && self.valid(app, owner, &entry).await?
        {
            Ok(
                json!({"linked":true,"account":entry.account,"expires":entry.link.expires,"jobs":[]}),
            )
        } else {
            Ok(json!({"linked":false,"account":null,"expires":null,"jobs":[]}))
        }
    }
    pub async fn change(&self, app: &App, owner: &str, forget: bool) -> Result<Value> {
        let _guard = self.lock(owner).lock().await;
        if forget {
            app.catalog
                .forget_account(owner)
                .await
                .map_err(bindings::state_error)?;
            self.state.lock().await.links.remove(owner);
            Ok(json!({"linked":false}))
        } else {
            app.catalog
                .pause_account(owner, &bindings::generation())
                .await
                .map_err(bindings::state_error)?;
            Ok(json!({"paused":true}))
        }
    }
}

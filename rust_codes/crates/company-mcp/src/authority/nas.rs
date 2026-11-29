//! Use the authority's saved, owner-bound Synology identity. Each read gets a private cookie jar.
use super::{store, Access, Authority, Error};
use company_agent::synology::binding::{self, Credentials};
use reqwest::Url;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::path::PathBuf;
use zeroize::Zeroizing;

const BINDING: Error = Error::Denied(
    "binding_changed",
    "NAS 綁定已解除、變更或失效，請建立新工作。",
);
const PATH: Error = Error::Denied("resource_unavailable", "NAS 位置或檔案資訊無法核對。");
const REMOTE: Error = Error::Denied(
    "resource_unavailable",
    "NAS 拒絕操作、連線中斷或清單不完整。",
);
const TOO_LARGE: Error = Error::Denied("result_too_large", "NAS 回應超過大小上限。");

pub(super) struct Settings {
    pub key: Option<PathBuf>,
    pub endpoint: Option<Url>,
    pub connect: Option<Url>,
}
impl Settings {
    pub fn load() -> anyhow::Result<Self> {
        fn ep(name: &str) -> anyhow::Result<Option<Url>> {
            let Some(s) = std::env::var(name).ok().filter(|s| !s.is_empty()) else {
                return Ok(None);
            };
            let u = Url::parse(&s)?;
            anyhow::ensure!(
                u.scheme() == "https"
                    && u.has_host()
                    && u.username().is_empty()
                    && u.password().is_none()
                    && u.path() == "/"
                    && u.query().is_none()
                    && u.fragment().is_none(),
                "invalid NAS HTTPS origin in {name}"
            );
            Ok(Some(u))
        }
        Ok(Self {
            key: std::env::var_os("DATA_DIR")
                .map(|v| PathBuf::from(v).join("company_agent/nas.key")),
            endpoint: ep("COMPANY_AGENT_NAS_URL")?,
            connect: ep("COMPANY_AGENT_NAS_CONNECT_URL")?,
        })
    }
    fn decrypt(
        &self,
        owner: &str,
        revision: &str,
        ciphertext: Zeroizing<Vec<u8>>,
    ) -> Result<Credentials, Error> {
        Ok(binding::decrypt(
            self.key.as_deref().ok_or(Error::Unavailable)?,
            owner,
            revision,
            ciphertext,
        )?)
    }
}

pub(super) async fn connections(s: &Authority, access: &Access) -> Result<Value, Error> {
    let rows:Vec<(String,Vec<u8>,String,bool)>=sqlx::query_as("SELECT binding_id,ciphertext,revision,usable FROM nas_bindings WHERE owner=$1 ORDER BY binding_id").bind(&access.owner).fetch_all(&s.db).await?;
    let mut nas = Vec::with_capacity(rows.len());
    for (id, encrypted, rev, usable) in rows {
        let c = s
            .nas
            .decrypt(&access.owner, &rev, Zeroizing::new(encrypted))?;
        nas.push(json!({"binding_id":id,"label":c.label(),"usable":usable,"read_only":true}));
    }
    let auto: Option<bool> = sqlx::query_scalar("SELECT enabled FROM accounts WHERE owner=$1")
        .bind(&access.owner)
        .fetch_optional(&s.eip)
        .await?;
    Ok(
        json!({"resource_mode":"all_owned_bindings","nas":nas,"eip":{"saved":auto.is_some(),"automatic_enabled":auto.unwrap_or(false),"transport_approved":s.eip_ack},"connections_url":format!("{}/connections",s.cfg.origin)}),
    )
}

async fn credentials(
    s: &Authority,
    db: &mut PgConnection,
    owner: &str,
    revision: &str,
) -> Result<(Credentials, String), Error> {
    let row:Option<(Vec<u8>,String)>=sqlx::query_as("SELECT ciphertext,account_hash FROM nas_bindings WHERE owner=$1 AND revision=$2 AND usable").bind(owner).bind(revision).fetch_optional(db).await?;
    let (cipher, hash) = row.ok_or(BINDING)?;
    let c = s.nas.decrypt(owner, revision, Zeroizing::new(cipher))?;
    let expected = s.nas.endpoint.as_ref().ok_or(BINDING)?;
    if Url::parse(&c.url).ok().as_ref() != Some(expected)
        || hash.len() != 64
        || !hash.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err(BINDING);
    }
    if s.nas
        .endpoint
        .as_ref()
        .is_none_or(|ep| ep.as_str().trim_end_matches('/') != c.url)
    {
        return Err(BINDING);
    }
    Ok((c, hash))
}
async fn snapshot(s: &Authority, access: &Access, args: &Value) -> Result<Vec<String>, Error> {
    let mut tx = s.db.begin().await?;
    let data = store::workspace(&mut tx, access, args["workspace"].as_str().ok_or(PATH)?).await?;
    tx.commit().await?;
    let revs: Vec<String> =
        serde_json::from_value(data["nas_revisions"].clone()).map_err(|_| BINDING)?;
    if revs.len() > 16
        || revs
            .iter()
            .any(|r| r.len() != 32 || !r.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return Err(BINDING);
    }
    Ok(revs)
}
use company_agent::synology::Session;
impl From<company_agent::synology::Error> for Error {
    fn from(error: company_agent::synology::Error) -> Self {
        use company_agent::synology::Error as Nas;
        match error {
            Nas::Config => Error::Unavailable,
            Nas::Remote | Nas::Login => REMOTE,
            Nas::Path => PATH,
            Nas::TooLarge => TOO_LARGE,
            Nas::Binding => BINDING,
        }
    }
}
use company_agent::bound_reads::nas::perform;
impl From<company_agent::bound_reads::Error> for Error {
    fn from(error: company_agent::bound_reads::Error) -> Self {
        match error {
            company_agent::bound_reads::Error::Authentication => Self::Authentication,
            company_agent::bound_reads::Error::Domain(c, m) => Self::Domain(c, m),
            company_agent::bound_reads::Error::Denied(code, message) => Self::Denied(code, message),
            company_agent::bound_reads::Error::Unavailable => Self::Unavailable,
        }
    }
}
async fn run(
    s: &Authority,
    access: &Access,
    rev: &str,
    tool: &str,
    args: &Value,
) -> Result<Value, Error> {
    let mut tx = s.db.begin().await?;
    let (_, digest) = credentials(s, &mut tx, &access.owner, rev).await?;
    let lock = Sha256::digest(format!("{}:nas-session:{digest}", s.schema));
    sqlx::query("SET LOCAL statement_timeout='55000'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(i64::from_be_bytes(lock[..8].try_into().unwrap()))
        .execute(&mut *tx)
        .await?;
    let (cred, active_hash) = credentials(s, &mut tx, &access.owner, rev).await?;
    if digest != active_hash {
        return Err(BINDING);
    }
    let origin = s
        .nas
        .connect
        .as_ref()
        .or(s.nas.endpoint.as_ref())
        .ok_or(BINDING)?;
    #[cfg(not(test))]
    let session = Session::new(origin)?;
    #[cfg(test)]
    let session = if origin.scheme() == "http" {
        Session::loopback_fixture(origin)?
    } else {
        Session::new(origin)?
    };
    session.login(&cred.account, &cred.password).await?;
    let result = perform(&session, rev, &cred, tool, args).await;
    let logout = session.logout().await;
    let data = result?;
    logout?;
    credentials(s, &mut tx, &access.owner, rev).await?;
    tx.commit().await?;
    Ok(data)
}
fn selected(revs: &[String], root: &Value) -> Result<String, Error> {
    let root = root.as_str().ok_or(BINDING)?;
    let mut it = revs
        .iter()
        .filter(|r| root.starts_with(&format!("nas_{}_", &r[..8])));
    let chosen = it.next().ok_or(BINDING)?;
    if it.next().is_some() {
        return Err(BINDING);
    }
    Ok(chosen.clone())
}
pub(super) async fn execute(
    s: &Authority,
    access: &Access,
    tool: &str,
    args: &Value,
) -> Result<Value, Error> {
    let revisions = snapshot(s, access, args).await?;
    if tool != "nas_roots" {
        return run(s, access, &selected(&revisions, &args["root"])?, tool, args).await;
    }
    let mut roots = vec![];
    let mut failures = vec![];
    for rev in &revisions {
        match run(s, access, rev, tool, args).await {
            Ok(v) => roots.extend(v.as_array().ok_or(REMOTE)?.iter().cloned()),
            Err(Error::Denied(_, _)) => {
                failures.push(json!({"binding_revision":rev,"status":"unavailable"}))
            }
            Err(e) => return Err(e),
        }
    }
    Ok(json!({"roots":roots,"complete":failures.is_empty(),"failures":failures}))
}
pub(super) async fn validate(
    s: &Authority,
    access: &Access,
    tool: &str,
    args: &Value,
    output: Option<&Value>,
) -> Result<(), Error> {
    let mut revs = snapshot(s, access, args).await?;
    if tool != "nas_roots" {
        revs = vec![selected(&revs, &args["root"])?]
    } else if let Some(o) = output {
        let list = o["roots"].as_array().ok_or(PATH)?;
        revs.retain(|r| {
            list.iter().any(|v| {
                v["name"]
                    .as_str()
                    .is_some_and(|n| n.starts_with(&format!("nas_{}_", &r[..8])))
            })
        })
    }
    let mut db = s.db.acquire().await?;
    for rev in revs {
        credentials(s, &mut db, &access.owner, &rev).await?;
    }
    Ok(())
}

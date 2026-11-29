//! Configured, owner-scoped mounted folders shared by the submission service and worker.
pub mod fs;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    path::{Path, PathBuf},
};
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Root {
    name: String,
    path: String,
    #[serde(default)]
    readers: Vec<String>,
    #[serde(default)]
    writers: Vec<String>,
    #[serde(default)]
    model_access: bool,
}
type Roots = BTreeMap<String, Root>;
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Grants(BTreeMap<String, Grant>);
#[derive(Clone, Serialize, Deserialize)]
pub struct Grant {
    path: String,
    id: fs::Identity,
    pub write: bool,
}
impl Grant {
    pub fn open(&self) -> Result<File> {
        let dir = fs::root(&self.path)?;
        ensure!(
            fs::identity(&dir)? == self.id,
            "configured directory changed"
        );
        Ok(dir)
    }
    pub async fn bytes(&self, path: &str) -> Result<Vec<u8>> {
        let grant = self.clone();
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || fs::read(grant.open()?, &path)).await?
    }
}
impl Grants {
    pub fn empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn writable(&self) -> bool {
        self.0.values().any(|g| g.write)
    }
    pub fn get(&self, name: &str) -> Option<&Grant> {
        self.0.get(name)
    }
    pub fn visible(&self) -> Vec<Value> {
        self.0
            .iter()
            .map(|(name, g)| json!({"name":name,"can_publish":g.write}))
            .collect()
    }
}
pub struct Policy {
    file: PathBuf,
    initial: Roots,
}
fn roots(config: &Value) -> Result<Roots> {
    let list: Vec<Root> =
        serde_json::from_value(config.get("roots").cloned().unwrap_or(json!([])))?;
    let mut map = Roots::new();
    if list.is_empty() {
        return Ok(map);
    }
    static ALIAS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[A-Za-z][A-Za-z0-9_-]{0,31}$").expect("mounted root alias")
    });
    static NAS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^nas_[0-9a-f]{8}_").expect("NAS root alias")
    });
    let home = std::env::home_dir();
    for r in list {
        let p = Path::new(&r.path);
        ensure!(
            ALIAS.is_match(&r.name)
                && r.name != "uploads"
                && !r.name.starts_with("history_")
                && !NAS.is_match(&r.name)
                && p.is_absolute()
                && p.parent().is_some()
                && home.as_deref() != Some(p)
                && !r.path.split('/').any(|c| matches!(c, "." | "..")),
            "invalid configured root"
        );
        ensure!(
            map.insert(r.name.clone(), r).is_none(),
            "duplicate configured root"
        );
    }
    Ok(map)
}
impl Policy {
    /// Mounted volumes and the operator settings file can be slower than local storage.
    pub async fn checked(self: &std::sync::Arc<Self>, owner: &str, grants: &Grants) -> Result<()> {
        if grants.empty() {
            return Ok(());
        }
        let (policy, owner, grants) = (self.clone(), owner.to_owned(), grants.clone());
        tokio::task::spawn_blocking(move || policy.recheck(&owner, &grants)).await?
    }
    pub async fn claimed(
        self: &std::sync::Arc<Self>,
        owner: &str,
        pins: Option<&Value>,
    ) -> Result<Grants> {
        if pins.is_none() {
            return Ok(Grants::default());
        }
        let (policy, owner, pins) = (self.clone(), owner.to_owned(), pins.cloned());
        tokio::task::spawn_blocking(move || policy.grants(&owner)?.restricted(pins.as_ref()))
            .await?
    }

    pub fn load(file: PathBuf, config: &Value) -> Result<Self> {
        Ok(Self {
            file,
            initial: roots(config)?,
        })
    }
    fn live(&self) -> Result<Roots> {
        roots(&serde_json::from_slice(&std::fs::read(&self.file)?)?)
    }
    pub fn grants(&self, owner: &str) -> Result<Grants> {
        let mut result = Grants::default();
        if !self
            .initial
            .values()
            .any(|r| r.model_access && r.readers.iter().any(|s| s == owner))
        {
            return Ok(result);
        }
        let live = self.live()?;
        for (name, r) in &self.initial {
            if !r.model_access || !r.readers.iter().any(|s| s == owner) {
                continue;
            }
            let Some(cur) = live.get(name).filter(|v| {
                v.path == r.path && v.model_access && v.readers.iter().any(|s| s == owner)
            }) else {
                continue;
            };
            let id = fs::identity(&fs::root(&r.path)?)?;
            let write =
                r.writers.iter().any(|s| s == owner) && cur.writers.iter().any(|s| s == owner);
            result.0.insert(
                name.to_owned(),
                Grant {
                    path: r.path.clone(),
                    id,
                    write,
                },
            );
        }
        Ok(result)
    }
    pub fn recheck(&self, owner: &str, grants: &Grants) -> Result<()> {
        if grants.empty() {
            return Ok(());
        }
        let live = self.live()?;
        for (name, g) in &grants.0 {
            for roots in [&self.initial, &live] {
                let r = roots.get(name).context("root revoked")?;
                ensure!(
                    r.path == g.path
                        && r.model_access
                        && r.readers.iter().any(|s| s == owner)
                        && (!g.write || r.writers.iter().any(|s| s == owner)),
                    "file access revoked"
                );
            }
            g.open()?;
        }
        Ok(())
    }
}

impl Grants {
    /// Owner-specific alias fingerprints can be persisted in the public queue without exposing mount paths.
    pub fn pins(&self) -> Value {
        let pins: BTreeMap<_, _> = self
            .0
            .iter()
            .map(|(name, g)| {
                let hash = Sha256::digest(
                    serde_json::to_vec(&json!([name, g.path, g.id, g.write]))
                        .expect("serialisable grant"),
                );
                (name, format!("{hash:x}"))
            })
            .collect();
        json!(pins)
    }
    pub fn restricted(mut self, pins: Option<&Value>) -> Result<Self> {
        let requested = pins.cloned().unwrap_or_else(|| json!({}));
        let expected = requested
            .as_object()
            .context("invalid frozen directory scope")?;
        self.0.retain(|name, _| expected.contains_key(name));
        ensure!(
            self.pins() == requested,
            "directory changed after submission"
        );
        Ok(self)
    }
}
/// Called by the server handling submission, before the job becomes eligible for a worker.
pub async fn submission_pins(owner: &str) -> Result<Value> {
    let Some(file) = std::env::var_os("COMPANY_AGENT_CONFIG").filter(|p| !p.is_empty()) else {
        return Ok(json!({}));
    };
    let owner = owner.to_owned();
    tokio::task::spawn_blocking(move || {
        let cfg = serde_json::from_slice(&std::fs::read(&file)?)?;
        Ok(Policy::load(file.into(), &cfg)?.grants(&owner)?.pins())
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn only_owner_grants_escape_into_the_queue_and_mount_or_permission_changes_revoke_them(
    ) -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("mount");
        std::fs::create_dir(&path)?;
        let file = tmp.path().join("operator.json");
        let config = json!({"roots":[{"name":"site","path":path,"model_access":true,"readers":["alice","bob"],"writers":["bob","carol"]},{"name":"hidden","path":path,"model_access":false,"readers":["alice"]}]});
        std::fs::write(&file, config.to_string())?;
        let p = Policy::load(file.clone(), &config)?;
        assert!(p.grants("carol")?.empty());
        let a = p.grants("alice")?;
        let b = p.grants("bob")?;
        assert_eq!(
            a.visible(),
            json!([{"name":"site","can_publish":false}])
                .as_array()
                .unwrap()
                .clone()
        );
        assert!(b.writable() && a.pins() != b.pins());
        assert!(p.grants("alice")?.restricted(Some(&b.pins())).is_err());
        assert!(p.grants("alice")?.restricted(None)?.empty());
        assert!(!a.pins().to_string().contains(path.to_str().unwrap()));
        let mut revoked = config.clone();
        revoked["roots"][0]["writers"] = json!([]);
        std::fs::write(&file, revoked.to_string())?;
        p.recheck("alice", &a)?;
        assert!(p.recheck("bob", &b).is_err());
        std::fs::rename(&path, tmp.path().join("old"))?;
        std::fs::create_dir(&path)?;
        assert!(p.recheck("alice", &a).is_err());
        Ok(())
    }
    #[test]
    fn reads_and_publication_are_relative_bounded_and_never_replace_files() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().to_str().unwrap();
        std::fs::create_dir(tmp.path().join("site"))?;
        let source = tmp.path().join("site/source.txt");
        std::fs::write(&source, b"field record")?;
        symlink("site", tmp.path().join("alias"))?;
        symlink("source.txt", tmp.path().join("site/link.txt"))?;
        let (entries, incomplete) = fs::scan(&fs::root(root)?)?;
        assert!(!incomplete);
        assert_eq!(
            entries.iter().map(|v| &v["path"]).collect::<Vec<_>>(),
            vec![&json!("site/source.txt")]
        );
        for path in [
            "alias/source.txt",
            "site/link.txt",
            "site/../source.txt",
            "/site/source.txt",
            "site/.private",
            "site/a:b",
            "site/a\\b",
        ] {
            assert!(fs::read(fs::root(root)?, path).is_err(), "{path}");
        }
        assert_eq!(
            fs::read(fs::root(root)?, "site/source.txt")?,
            b"field record"
        );
        std::fs::hard_link(&source, tmp.path().join("copied-link"))?;
        assert!(fs::read(fs::root(root)?, "site/source.txt").is_err());
        assert!(fs::destination(fs::root(root)?, "site/source.txt").is_err());
        let (dir, name) = fs::destination(fs::root(root)?, "site/report.txt")?;
        fs::publish(&dir, &name, b"approved")?;
        assert!(fs::publish(&dir, &name, b"next").is_err());
        assert_eq!(
            std::fs::read(tmp.path().join("site/report.txt"))?,
            b"approved"
        );
        assert_eq!(
            std::fs::metadata(tmp.path().join("site/report.txt"))?
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        Ok(())
    }
}

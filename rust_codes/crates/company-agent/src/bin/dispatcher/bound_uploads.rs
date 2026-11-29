//! Frozen WebUI attachments, resolved by branch and owner before accessing the private source tree.
use super::{Engine, Input};
use anyhow::{ensure, Context, Result};
use company_agent::{
    bound_reads,
    source_snapshots::{name_ok, MAX_BYTES},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::Read,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
};
use unicode_casefold::UnicodeCaseFold;
use uuid::Uuid;

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
pub(super) struct Files(BTreeMap<String, Root>);
#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Root {
    web_job: String,
    entries: Vec<Entry>,
}
#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Entry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    artifact: Option<(String, String)>,
    path: String,
    display_name: String,
    expected: Option<String>,
    verified: String,
    #[serde(default)]
    stamp: Option<[u64; 7]>,
}

fn directory(path: &Path) -> Result<File> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(
        dir.metadata()?.mode() & 0o077 == 0,
        "private snapshot directory required"
    );
    Ok(dir)
}
fn base() -> Result<PathBuf> {
    Ok(
        PathBuf::from(std::env::var_os("DATA_DIR").context("missing private data directory")?)
            .join("company_agent_sources"),
    )
}
fn open_under(base: &Path, web_job: &str, path: &str) -> Result<File> {
    ensure!(
        Uuid::parse_str(web_job)?.hyphenated().to_string() == web_job
            && path.starts_with("input_")
            && !path.contains(['/', '\\']),
        "invalid snapshot path"
    );
    let base = directory(base)?;
    let job =
        directory(&PathBuf::from(format!("/proc/self/fd/{}", base.as_raw_fd())).join(web_job))?;
    let input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(PathBuf::from(format!("/proc/self/fd/{}", job.as_raw_fd())).join(path))?;
    let md = input.metadata()?;
    ensure!(
        md.is_file()
            && md.mode() & 0o077 == 0
            && md.nlink() == 1
            && md.len() > 0
            && md.len() <= MAX_BYTES as u64,
        "invalid private source file"
    );
    Ok(input)
}
fn stamp(file: &File) -> Result<[u64; 7]> {
    let m = file.metadata()?;
    Ok([
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime() as u64,
        m.mtime_nsec() as u64,
        m.ctime() as u64,
        m.ctime_nsec() as u64,
    ])
}
async fn read(web_job: &str, path: &str) -> Result<(Vec<u8>, [u64; 7])> {
    let base = base()?;
    let (web_job, path) = (web_job.to_owned(), path.to_owned());
    tokio::task::spawn_blocking(move || {
        let file = open_under(&base, &web_job, &path)?;
        let original = stamp(&file)?;
        let mut bytes = vec![];
        (&file)
            .take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 == original[2] && original == stamp(&file)?,
            "source changed during read"
        );
        Ok((bytes, original))
    })
    .await?
}
const ROWS:&str="WITH current AS (SELECT * FROM web_jobs WHERE owner=$1 AND id=$2 AND kind='company')
 SELECT 0::bigint,w.id,w.payload::jsonb->'manifest',w.payload::jsonb->'upload_sha256',NULL::text FROM current w
 UNION ALL SELECT ref.ord,p.id,p.payload::jsonb->'manifest',p.payload::jsonb->'upload_sha256',p.engine_job FROM current w
 CROSS JOIN LATERAL jsonb_array_elements_text(COALESCE(w.payload::jsonb->'references','[]'::jsonb)) WITH ORDINALITY ref(id,ord)
 JOIN web_jobs p ON p.id=ref.id AND p.owner=w.owner AND p.subject=w.subject AND p.chat=w.chat AND p.kind='company'
 AND p.status IN ('done','partial','error','needs_input','blocked','cancelled','interrupted') ORDER BY 1";
impl Files {
    pub(super) fn empty(&self) -> bool {
        self.0.is_empty()
    }
    pub(super) fn has(&self, root: &str) -> bool {
        self.0.contains_key(root)
    }
    pub(super) async fn snapshot(
        db: &mut PgConnection,
        owner: &str,
        id: &str,
        refs: usize,
    ) -> Result<Self> {
        let mut files = Self::metadata(db, owner, id, refs).await?;
        for root in files.0.values_mut() {
            let mut size = 0;
            for entry in &mut root.entries {
                if let Some((job, id)) = &entry.artifact {
                    let data:Vec<u8>=sqlx::query_scalar("SELECT data FROM artifacts WHERE owner=$1 AND job=$2 AND id=$3 AND octet_length(data) BETWEEN 1 AND 20000000").bind(owner).bind(job).bind(id).fetch_one(&mut *db).await?;
                    ensure!(
                        format!("{:x}", Sha256::digest(data)) == entry.verified,
                        "historical artifact digest mismatch"
                    );
                    continue;
                }
                let (bytes, mark) = read(&root.web_job, &entry.path).await?;
                entry.stamp = Some(mark);
                size += bytes.len();
                ensure!(size <= 50_000_000, "attachment batch exceeds size limit");
                entry.verified = format!("{:x}", Sha256::digest(bytes));
                ensure!(
                    entry
                        .expected
                        .as_ref()
                        .is_none_or(|sha| *sha == entry.verified),
                    "registered attachment changed"
                );
            }
        }
        Ok(files)
    }
    async fn metadata(db: &mut PgConnection, owner: &str, id: &str, refs: usize) -> Result<Self> {
        let rows: Vec<(i64, String, Value, Option<Value>, Option<String>)> = sqlx::query_as(ROWS)
            .bind(owner)
            .bind(id)
            .fetch_all(&mut *db)
            .await?;
        ensure!(
            rows.len() == refs + 1,
            "attachment references no longer belong to this branch"
        );
        let mut roots = BTreeMap::new();
        for (i, web_job, manifest, expected, engine) in rows {
            let items = manifest
                .as_array()
                .filter(|v| v.len() <= 20)
                .context("invalid attachment manifest")?;
            let hashes = expected
                .as_ref()
                .map(|v| {
                    v.as_array()
                        .filter(|v| v.len() == items.len())
                        .context("invalid submission digests")
                })
                .transpose()?;
            if !items.is_empty() {
                ensure!(
                    Uuid::parse_str(&web_job)?.hyphenated().to_string() == web_job,
                    "invalid snapshot directory"
                );
            }
            let mut entries = vec![];
            for (idx, item) in items.iter().enumerate() {
                let path = item["path"].as_str().context("invalid snapshot path")?;
                let display_name = item["display_name"]
                    .as_str()
                    .filter(|s| name_ok(s))
                    .context("invalid source filename")?;
                let ext = display_name
                    .rsplit_once('.')
                    .unwrap()
                    .1
                    .to_ascii_lowercase();
                ensure!(
                    path == format!("input_{}.{ext}", idx + 1)
                        && matches!(
                            ext.as_str(),
                            "dxf"
                                | "dwg"
                                | "docx"
                                | "pptx"
                                | "xlsx"
                                | "pdf"
                                | "md"
                                | "txt"
                                | "csv"
                                | "jpeg"
                                | "jpg"
                                | "png"
                        ),
                    "unsupported attachment"
                );
                let expected = hashes
                    .map(|hs| {
                        hs[idx]
                            .as_str()
                            .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
                            .map(str::to_owned)
                            .context("invalid attachment digest")
                    })
                    .transpose()?;
                entries.push(Entry {
                    artifact: None,
                    path: path.into(),
                    display_name: display_name.into(),
                    expected,
                    verified: String::new(),
                    stamp: None,
                });
            }
            if let Some(engine) = engine {
                let artifacts:Vec<(String,String,String,i32)>=sqlx::query_as("SELECT id,name,sha,octet_length(data) FROM artifacts WHERE owner=$1 AND job=$2 ORDER BY id LIMIT 21").bind(owner).bind(&engine).fetch_all(&mut *db).await?;
                ensure!(
                    artifacts.len() <= 20
                        && artifacts.iter().map(|f| i64::from(f.3)).sum::<i64>() <= 50_000_000,
                    "historical artifacts exceed read budget"
                );
                for (id, name, sha, bytes) in artifacts {
                    ensure!(
                        Uuid::parse_str(&id)?.hyphenated().to_string() == id
                            && sha.len() == 64
                            && sha.bytes().all(|b| b.is_ascii_hexdigit())
                            && (1..=20_000_000).contains(&bytes)
                            && name_ok(&name),
                        "invalid historical artifact"
                    );
                    let ext = name.rsplit_once('.').unwrap().1.to_ascii_lowercase();
                    ensure!(
                        matches!(
                            ext.as_str(),
                            "dxf"
                                | "dwg"
                                | "docx"
                                | "pptx"
                                | "xlsx"
                                | "pdf"
                                | "md"
                                | "txt"
                                | "csv"
                                | "jpeg"
                                | "jpg"
                                | "png"
                        ),
                        "unsupported historical artifact"
                    );
                    entries.push(Entry {
                        path: format!("{id}.{ext}"),
                        display_name: name,
                        artifact: Some((engine.clone(), id)),
                        verified: sha.clone(),
                        expected: Some(sha),
                        stamp: None,
                    });
                }
            }
            if entries.is_empty() {
                continue;
            }
            roots.insert(
                if i == 0 {
                    "uploads".into()
                } else {
                    format!("history_{i}")
                },
                Root { web_job, entries },
            );
        }
        Ok(Self(roots))
    }
    pub(super) async fn recheck(
        &self,
        db: &mut PgConnection,
        owner: &str,
        id: &str,
        refs: usize,
    ) -> Result<()> {
        let mut actual = Self::metadata(db, owner, id, refs).await?;
        for (alias, root) in &mut actual.0 {
            let prior = self.0.get(alias).context("source scope expanded")?;
            for (entry, saved) in root.entries.iter_mut().zip(&prior.entries) {
                entry.verified = saved.verified.clone();
                entry.stamp = saved.stamp;
                if saved.artifact.is_some() {
                    continue;
                }
                if let Some(mark) = saved.stamp {
                    let (base, job, path) = (base()?, prior.web_job.clone(), saved.path.clone());
                    let current = tokio::task::spawn_blocking(move || {
                        stamp(&open_under(&base, &job, &path)?)
                    })
                    .await??;
                    ensure!(current == mark, "private attachment was replaced");
                } else {
                    let (bytes, _) = read(&prior.web_job, &saved.path).await?;
                    ensure!(
                        format!("{:x}", Sha256::digest(bytes)) == saved.verified,
                        "private attachment content changed"
                    );
                }
            }
        }
        ensure!(*self == actual, "registered source scope changed");
        Ok(())
    }
    async fn bytes(
        &self,
        db: &sqlx::PgPool,
        owner: &str,
        alias: &str,
        path: &str,
    ) -> Result<Vec<u8>> {
        let root = self.0.get(alias).context("attachment root unavailable")?;
        let item = root
            .entries
            .iter()
            .find(|e| e.path == path)
            .context("attachment not registered for this root")?;
        let bytes = if let Some((job, id)) = &item.artifact {
            sqlx::query_scalar("SELECT data FROM artifacts WHERE owner=$1 AND job=$2 AND id=$3 AND sha=$4 AND octet_length(data) BETWEEN 1 AND 20000000").bind(owner).bind(job).bind(id).bind(&item.verified).fetch_one(db).await?
        } else {
            read(&root.web_job, &item.path).await?.0
        };
        ensure!(
            format!("{:x}", Sha256::digest(&bytes)) == item.verified,
            "attachment no longer matches its immutable snapshot"
        );
        Ok(bytes)
    }
}
impl Engine {
    pub(super) async fn source_bytes(
        &self,
        row: &Input,
        alias: &str,
        path: &str,
    ) -> Result<Vec<u8>> {
        let files = &row
            .state
            .roles
            .as_ref()
            .context("missing file scope")?
            .files;
        let grant = row.state.roles.as_ref().and_then(|j| j.local.get(alias));
        if !files.has(alias) && grant.is_none() {
            return self.nas_bytes(row, alias, path).await;
        }
        {
            let mut db = self.db.acquire().await?;
            self.check_bound_job(&mut db, row).await?;
        }
        let bytes = if let Some(grant) = grant {
            grant.bytes(path).await?
        } else {
            files.bytes(&self.db, &row.owner, alias, path).await?
        };
        {
            let mut db = self.db.acquire().await?;
            self.check_bound_job(&mut db, row).await?;
        }
        Ok(bytes)
    }
    pub(super) async fn upload_tool(&self, row: &Input, name: &str, args: &Value) -> Result<Value> {
        let alias = args["root"].as_str().context("missing attachment root")?;
        let scope = &row
            .state
            .roles
            .as_ref()
            .context("missing file journal")?
            .files;
        if name == "search_files" {
            let root = scope.0.get(alias).context("missing attachment root")?;
            let q = args["query"]
                .as_str()
                .context("invalid query")?
                .case_fold()
                .collect::<String>();
            let mut found = vec![];
            let mut skipped = 0;
            let limit = args["limit"].as_u64().unwrap_or(10) as usize;
            for item in &root.entries {
                if found.len() == limit {
                    skipped += 1;
                    continue;
                }
                let matched = if args["mode"] == "content" {
                    let data = self.source_bytes(row, alias, &item.path).await?;
                    let request = json!({"root":alias,"path":item.path,"start":0,"limit":50});
                    if !bound_reads::document::supports(&request) {
                        skipped += 1;
                        continue;
                    }
                    let (hit, incomplete) =
                        bound_reads::document::content_match(&request, &item.path, &data, &q)
                            .await?;
                    if incomplete {
                        skipped += 1;
                    }
                    hit.is_some()
                } else {
                    [&item.path, &item.display_name]
                        .iter()
                        .any(|s| s.as_str().case_fold().collect::<String>().contains(&q))
                };
                if matched {
                    found.push(json!({"path":item.path,"display_name":item.display_name}));
                }
            }
            return Ok(
                json!({"root":alias,"matches":found,"skipped":skipped,"incomplete":skipped>0,"search_type":"literal"}),
            );
        }
        let path = args["path"].as_str().context("missing file path")?;
        let data = self.source_bytes(row, alias, path).await?;
        match name {
            "read_file" if bound_reads::document::supports(args) => {
                Ok(bound_reads::document::read_data(args, path, &data).await?)
            }
            "read_spreadsheet" if path.ends_with(".xlsx") => {
                Ok(bound_reads::document::spreadsheet(args, path, &data).await?)
            }
            _ => anyhow::bail!("unsupported attachment format"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    #[ignore = "uses the private PostgreSQL instance in postgres-contract.sh"]
    async fn postgres_bound_sources() -> Result<()> {
        let data = tempfile::tempdir()?;
        std::env::set_var("DATA_DIR", data.path());
        let opts = std::env::var("COMPANY_AGENT_TEST_DSN")?
            .parse::<sqlx::postgres::PgConnectOptions>()?
            .options([("search_path", "company_agent_test")]);
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_with(opts)
            .await?;
        let mut db = pool.acquire().await?;
        let owner = "file-reader-owner";
        let prior = Uuid::new_v4().to_string();
        let current = Uuid::new_v4().to_string();
        let job = Uuid::new_v4().to_string();
        let directory = data.path().join("company_agent_sources");
        std::fs::create_dir(&directory)?;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
        let path = directory.join(&prior);
        std::fs::create_dir(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
        let filename = path.join("input_1.txt");
        std::fs::write(&filename, b"original")?;
        std::fs::set_permissions(&filename, std::fs::Permissions::from_mode(0o600))?;
        let file_sha = format!("{:x}", Sha256::digest(b"original"));
        let artifact = Uuid::new_v4().to_string();
        let artifact_sha = format!("{:x}", Sha256::digest(b"draft"));
        let history = json!({"manifest":[{"path":"input_1.txt","display_name":"budget.txt"}],"upload_sha256":[file_sha],"references":[],"instruction":"read","operation":"run"});
        let body = json!({"manifest":[],"references":[prior],"instruction":"請讀取 budget.txt","operation":"run"});
        sqlx::query("INSERT INTO jobs(id,owner,status,result,created) VALUES($1,$2,'done',$3,1)")
            .bind(&job)
            .bind(owner)
            .bind(
                json!({"answer":"previous answer","web_sources":[{"title":"prior public source"}]})
                    .to_string(),
            )
            .execute(&mut *db)
            .await?;
        sqlx::query(
            "INSERT INTO artifacts(id,job,owner,name,sha,data) VALUES($1,$2,$3,'report.md',$4,$5)",
        )
        .bind(&artifact)
        .bind(&job)
        .bind(owner)
        .bind(&artifact_sha)
        .bind(b"draft" as &[u8])
        .execute(&mut *db)
        .await?;
        for (id, status, payload, engine) in [
            (&prior, "done", &history, Some(&job)),
            (&current, "running", &body, None),
        ] {
            sqlx::query("INSERT INTO web_jobs(id,owner,subject,chat,request_id,request_hash,status,payload,engine_job,progress,created) VALUES($1,$2,'subject','room',$1,'fixture',$3,$4,$5,'',1)").bind(id).bind(owner).bind(status).bind(payload.to_string()).bind(engine).execute(&mut *db).await?;
        }
        assert!(
            company_agent::runtime::can_enqueue_text(
                &mut db, owner, "subject", "room", &body, true
            )
            .await?
        );
        assert!(
            !company_agent::runtime::can_enqueue_text(
                &mut db,
                owner,
                "different",
                "room",
                &body,
                true
            )
            .await?
        );
        assert!(
            !company_agent::runtime::can_enqueue_text(
                &mut db,
                owner,
                "subject",
                "elsewhere",
                &body,
                true
            )
            .await?
        );
        let sources = company_agent::runtime::text_sources(&mut db, owner, &current).await?;
        assert!(
            sources.contains("budget.txt")
                && sources.contains("report.md")
                && sources.contains("prior public source")
        );
        let files = Files::snapshot(&mut db, owner, &current, 1).await?;
        files.recheck(&mut db, owner, &current, 1).await?;
        assert_eq!(
            files
                .bytes(&pool, owner, "history_1", "input_1.txt")
                .await?,
            b"original"
        );
        assert_eq!(
            files
                .bytes(&pool, owner, "history_1", &format!("{artifact}.md"))
                .await?,
            b"draft"
        );
        assert!(files
            .bytes(&pool, owner, "uploads", "input_1.txt")
            .await
            .is_err());
        std::fs::write(&filename, b"modified")?;
        assert!(files.recheck(&mut db, owner, &current, 1).await.is_err());
        assert!(files
            .bytes(&pool, owner, "history_1", "input_1.txt")
            .await
            .is_err());
        sqlx::query("UPDATE web_jobs SET chat='another' WHERE id=$1")
            .bind(&prior)
            .execute(&mut *db)
            .await?;
        assert!(Files::snapshot(&mut db, owner, &current, 1).await.is_err());
        Ok(())
    }
}

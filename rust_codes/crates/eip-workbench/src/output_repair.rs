//! Reconcile uncertain writes/deletions from durable receipts using local, read-only storage checks.
use super::App;
use document_workflow::{
    Result,
    catalog::OutputCatalog,
    receipt_store::{Claim, Proof},
    receipts::OutputReceipt,
    upload_queue::UploadQueue,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    task::JoinSet,
    time::{interval, sleep, timeout},
};

const POLL: Duration = Duration::from_secs(5);
const MAX_REVIEW: Duration = Duration::from_secs(45);
const HEARTBEAT: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub(super) struct Monitor(Arc<Mutex<Value>>);
impl Monitor {
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(
            json!({"status":"starting","failures":0,"last_error_type":null,"last_success":null,"retry_at":null,"successes":0,"standby_count":0}),
        )))
    }
    pub fn snapshot(&self) -> Value {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub async fn supervise(self, app: App) {
        let queue = std::env::var("COMPANY_AGENT_DATABASE_URL")
            .or_else(|_| std::env::var("DATABASE_URL"))
            .ok()
            .map(|dsn| {
                UploadQueue::open(
                    &dsn,
                    &std::env::var("COMPANY_AGENT_DB_SCHEMA")
                        .unwrap_or_else(|_| "company_agent".into()),
                )
            })
            .transpose();
        loop {
            let result = match &queue {
                Ok(queue) => batch(&app, queue.as_ref()).await,
                Err(_) => Err("Invalid document job database configuration.".into()),
            };
            {
                let mut health = self.0.lock().unwrap_or_else(|e| e.into_inner());
                if result.is_ok() {
                    health["status"] = json!("running");
                    health["last_success"] = json!(super::now());
                    health["successes"] = json!(health["successes"].as_u64().unwrap_or(0) + 1);
                    health["retry_at"] = Value::Null;
                } else {
                    health["status"] = json!("backoff");
                    health["failures"] = json!(health["failures"].as_u64().unwrap_or(0) + 1);
                    health["last_error_type"] = json!("OutputRepairError");
                    health["retry_at"] = json!(super::now() + POLL.as_secs_f64());
                }
            }
            sleep(POLL).await;
        }
    }
}

async fn batch(app: &App, queue: Option<&UploadQueue>) -> Result<()> {
    let mut workers = JoinSet::new();
    let budget = Arc::new(AtomicUsize::new(0));
    for _ in 0..4 {
        let app = app.clone();
        let queue = queue.cloned();
        let budget = budget.clone();
        workers.spawn(async move {
            while budget.fetch_add(1, Ordering::Relaxed) < 32 {
                let Some(claim) = app.catalog.claim_output_reviews(1).await?.pop() else {
                    break;
                };
                review(&app, queue.as_ref(), claim).await?;
            }
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        });
    }
    let mut error = None;
    while let Some(outcome) = workers.join_next().await {
        if let Err(err) = outcome
            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.into() })
            .and_then(|v| v)
        {
            error = Some(err);
        }
    }
    error.map_or(Ok(()), Err)
}

async fn leased<T>(
    catalog: &OutputCatalog,
    claim: &Claim,
    task: impl Future<Output = T>,
) -> Result<Option<T>> {
    tokio::pin!(task);
    let mut pulse = interval(HEARTBEAT);
    pulse.tick().await;
    loop {
        tokio::select! {
            value=&mut task => return Ok(Some(value)),
            _=pulse.tick()=> {
                if !catalog.finish_output_review(claim.clone(),None).await? { return Ok(None); }
            }
        }
    }
}

async fn review(app: &App, queue: Option<&UploadQueue>, mut claim: Claim) -> Result<()> {
    let writing = matches!(claim.record.state.as_str(), "writing" | "unknown");
    let deleting = matches!(claim.record.state.as_str(), "deleting" | "delete_unknown");
    if !claim.record.review_required && (writing || deleting) {
        let check = timeout(MAX_REVIEW, inspect(app, &claim.record, deleting));
        let Some(result) = leased(&app.catalog, &claim, check).await? else {
            return Ok(());
        };
        let proof = match result {
            Ok(Ok(v)) => v,
            Ok(Err(_)) => proof("unavailable", "storage_read_failed", json!({})),
            Err(_) => proof("unavailable", "verification_timeout", json!({})),
        };
        let state = match (writing, proof.outcome.as_str()) {
            (true, "verified") => "stored",
            (true, _) => "unknown",
            (false, "deleted") => "deleted",
            (false, _) => "delete_unknown",
        };
        let Some(updated) = app
            .catalog
            .resolve_output(claim, state, Some(proof))
            .await?
        else {
            return Ok(());
        };
        claim = updated;
    }
    let published = if claim.record.projection_pending
        && let Some(id) = &claim.record.job
    {
        let publish = async {
            if app.catalog.owns_output_job(&claim.record.owner, id).await? {
                return Ok(true);
            }
            if let Some(queue) = queue {
                return queue.output_changed(&claim.record.owner, id).await;
            }
            Ok(false)
        };
        let Some(done) = leased(&app.catalog, &claim, timeout(MAX_REVIEW, publish)).await? else {
            return Ok(());
        };
        matches!(done, Ok(Ok(true)))
    } else {
        true
    };
    app.catalog
        .finish_output_review(claim, Some(published))
        .await?;
    Ok(())
}
fn proof(outcome: &str, reason: &str, data: Value) -> Proof {
    Proof {
        outcome: outcome.into(),
        reason: (!reason.is_empty()).then(|| reason.to_string()),
        proof: data,
    }
}

type Entry = (String, String, Option<String>, Value);
async fn entry(app: &App, r: &OutputReceipt) -> Result<Option<Entry>> {
    Ok(
        sqlx::query_as("SELECT user_id,filename,path,meta::jsonb FROM file WHERE id=$1")
            .bind(&r.id)
            .fetch_optional(app.webui.as_ref().ok_or("WebUI database is unavailable.")?)
            .await?,
    )
}
fn valid_metadata(r: &OutputReceipt, v: &Entry) -> bool {
    let meta = &v.3;
    let origin = &meta["data"];
    v.0 == r.owner
        && (r.name.is_empty() || meta["name"].as_str().unwrap_or(&v.1) == r.name)
        && meta["file_hash"] == r.sha256
        && origin["source_file_id"] == r.source
        && origin["kind"] == r.kind
        && origin["generated_by"] == "official_document_processor_pipe"
        && origin
            .get("output_job_id")
            .is_none_or(|j| j.is_null() || j.as_str() == r.job.as_deref())
}
fn local_path(root: &Path, raw: Option<&str>) -> Option<PathBuf> {
    let path = Path::new(raw?);
    (path.parent() == Some(root) && path.file_name().is_some()).then(|| path.to_path_buf())
}
async fn inspect(app: &App, r: &OutputReceipt, deleting: bool) -> Result<Proof> {
    let before = entry(app, r).await?;
    if before.as_ref().is_some_and(|v| !valid_metadata(r, v)) {
        return Ok(proof(
            "mismatch",
            "identity_or_provenance_mismatch",
            json!({}),
        ));
    }
    let root =
        crate::document_jobs::local_outputs::root().map_err(|_| "Local storage is unavailable.")?;
    let registered = before.as_ref().and_then(|v| v.2.as_deref());
    if deleting && before.is_some() && registered != r.path.as_deref() {
        return Ok(proof("mismatch", "storage_path_changed", json!({})));
    }
    if !deleting && before.is_none() {
        return Ok(proof("not_found", "download_record_missing", json!({})));
    }
    let path = if deleting {
        r.path.as_deref()
    } else {
        registered
    };
    let Some(path) = local_path(&root, path) else {
        return Ok(proof(
            "unavailable",
            "storage_status_unavailable",
            json!({}),
        ));
    };
    let result = inspect_object(r, &path, before.is_some(), deleting).await?;
    if entry(app, r).await? != before {
        return Ok(proof("unavailable", "download_record_changed", json!({})));
    }
    Ok(result)
}
async fn inspect_object(
    r: &OutputReceipt,
    path: &Path,
    registered: bool,
    deleting: bool,
) -> Result<Proof> {
    use std::os::unix::fs::MetadataExt;
    let file = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .await;
    let mut file = match file {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && deleting => {
            return Ok(if registered {
                proof(
                    "residual",
                    "download_or_storage_present",
                    json!({"download_record":true,"storage_object":false}),
                )
            } else {
                proof(
                    "deleted",
                    "",
                    json!({"download_record":false,"storage_object":false}),
                )
            });
        }
        Err(e) => return Err(e.into()),
    };
    let before = file.metadata().await?;
    if !before.is_file() {
        return Ok(proof(
            "unavailable",
            "storage_status_unavailable",
            json!({}),
        ));
    }
    let limit = if r.size == 0 { 20_000_000 } else { r.size };
    let mut buf = vec![0; 65536];
    let mut sum = Sha256::new();
    let mut bytes = 0u64;
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        bytes += n as u64;
        if bytes > limit {
            return Ok(proof(
                "mismatch",
                "file_size_limit",
                json!({"bytes":bytes,"limit":limit}),
            ));
        }
        sum.update(&buf[..n]);
    }
    let after = tokio::fs::symlink_metadata(path).await?;
    if before.dev() != after.dev()
        || before.ino() != after.ino()
        || before.len() != after.len()
        || before.mtime() != after.mtime()
        || before.mtime_nsec() != after.mtime_nsec()
    {
        return Ok(proof("unavailable", "storage_object_changed", json!({})));
    }
    let hash = format!("{:x}", sum.finalize());
    let mut evidence = json!({"bytes":bytes,"sha256":hash});
    if hash != r.sha256 || (r.size != 0 && r.size != bytes) {
        return Ok(proof("mismatch", "content_mismatch", evidence));
    }
    if deleting {
        evidence["download_record"] = json!(registered);
        evidence["storage_object"] = json!(true);
        Ok(proof("residual", "download_or_storage_present", evidence))
    } else {
        Ok(proof("verified", "", evidence))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn receipt() -> OutputReceipt {
        OutputReceipt {
            id: uuid::Uuid::NAMESPACE_URL.to_string(),
            owner: "alice".into(),
            state: "unknown".into(),
            name: "report.pdf".into(),
            sha256: format!("{:x}", Sha256::digest(b"file")),
            source: "source".into(),
            kind: "document_pdf".into(),
            job: Some("job".into()),
            size: 4,
            path: None,
            revision: 1,
            projection_pending: false,
            review_required: false,
        }
    }
    #[tokio::test]
    async fn current_and_legacy_names_require_the_same_content_and_metadata() {
        let root = tempfile::tempdir().unwrap();
        let r = receipt();
        for tail in [
            r.id.clone(),
            format!("{}_report.pdf", uuid::Uuid::NAMESPACE_DNS),
        ] {
            let path = root.path().join(&tail);
            assert_eq!(local_path(root.path(), path.to_str()).unwrap(), path);
            tokio::fs::write(&path, b"file").await.unwrap();
            assert_eq!(
                inspect_object(&r, &path, true, false)
                    .await
                    .unwrap()
                    .outcome,
                "verified"
            );
            tokio::fs::write(&path, b"fake").await.unwrap();
            assert_eq!(
                inspect_object(&r, &path, true, false)
                    .await
                    .unwrap()
                    .outcome,
                "mismatch"
            );
        }
        let mut item = (
            r.owner.clone(),
            r.name.clone(),
            None,
            json!({"file_hash":r.sha256,"data":{"source_file_id":"source","kind":"document_pdf","generated_by":"official_document_processor_pipe","output_job_id":"job"}}),
        );
        assert!(valid_metadata(&r, &item));
        item.3["data"]["output_job_id"] = json!("different");
        assert!(!valid_metadata(&r, &item));
        item.3["data"]
            .as_object_mut()
            .unwrap()
            .remove("output_job_id");
        assert!(valid_metadata(&r, &item));
        item.0 = "different".into();
        assert!(!valid_metadata(&r, &item));
    }
    #[tokio::test]
    async fn deletion_requires_both_absences_inside_the_authorised_provider() {
        let root = tempfile::tempdir().unwrap();
        let r = receipt();
        let path = root.path().join("original-document-file");
        assert!(local_path(root.path(), Some("/tmp/elsewhere")).is_none());
        assert!(local_path(root.path(), None).is_none());
        assert!(local_path(root.path(), root.path().join("../other/file").to_str()).is_none());
        tokio::fs::write(&path, b"file").await.unwrap();
        assert_eq!(
            inspect_object(&r, &path, false, true)
                .await
                .unwrap()
                .outcome,
            "residual"
        );
        assert_eq!(
            inspect_object(&r, &path, true, true).await.unwrap().outcome,
            "residual"
        );
        tokio::fs::remove_file(&path).await.unwrap();
        assert_eq!(
            inspect_object(&r, &path, true, true).await.unwrap().outcome,
            "residual"
        );
        assert_eq!(
            inspect_object(&r, &path, false, true)
                .await
                .unwrap()
                .outcome,
            "deleted"
        );
        assert!(inspect_object(&r, &path, false, false).await.is_err());
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), &path).unwrap();
        assert!(inspect_object(&r, &path, false, true).await.is_err());
    }
}

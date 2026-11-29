use super::{file_info, same_version, verified_share, verify_file, Session, PATH, TOO_LARGE};
use crate::bound_reads::{document, pdf, Error};
use crate::office_reader::MAX_LARGE_PPTX_BYTES;
use serde_json::{json, Value};
use std::{fs::File, os::fd::AsRawFd, path::Path};
use tokio::sync::{Mutex, Semaphore, SemaphorePermit};

// Each permit accounts for a complete package until its job releases the anonymous file.
static DISK_SLOTS: Semaphore = Semaphore::const_new(2);
const BUSY: Error = Error::Denied("reader_busy", "大型簡報讀取空間使用中，請稍後再試。");

struct Download {
    root: String,
    path: String,
    metadata: Value,
    sha256: String,
    file: File,
    _permit: SemaphorePermit<'static>,
}

/// One presentation per running job. Nothing is persisted or shared between users.
#[derive(Default)]
pub struct PresentationCache(Mutex<Option<Download>>);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PresentationProgress {
    Download(u8),
    ReadSlides,
}

impl PresentationCache {
    pub async fn read(
        &self,
        session: &Session,
        revision: &str,
        args: &Value,
        progress: impl Fn(PresentationProgress),
    ) -> Result<Value, Error> {
        let root = args["root"].as_str().ok_or(PATH)?;
        let path = args["path"].as_str().ok_or(PATH)?;
        if !Path::new(path)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("pptx"))
        {
            return Err(PATH);
        }
        session
            .api("SYNO.FileStation.Info", "get", "2", &[])
            .await?;
        let (share, base) =
            verified_share(session, revision, session.shares().await?, root).await?;
        let (full, before) = file_info(session, &share, &base, path).await?;
        let size = before["size"].as_u64().ok_or(PATH)?;
        if size > MAX_LARGE_PPTX_BYTES {
            return Err(TOO_LARGE);
        }
        let mut cache = self.0.lock().await;
        if let Some(hit) = cache.as_ref().filter(|c| c.root == root && c.path == path) {
            if !same_version(&hit.metadata, &before) {
                return Err(Error::Denied(
                    "source_changed",
                    "簡報已變更，請建立新工作以讀取最新版本。",
                ));
            }
            // Listing permission alone does not establish current download permission.
            session.verify_presentation_access(&full, size).await?;
        } else if size <= 20_000_000 {
            let bytes = session.download(&full, size as usize).await?;
            if bytes.len() as u64 != size {
                return Err(PATH);
            }
            verify_file(session, &full, &before).await?;
            progress(PresentationProgress::ReadSlides);
            return document::read_data(args, path, &bytes).await;
        } else {
            cache.take();
            let permit = DISK_SLOTS.try_acquire().map_err(|_| BUSY)?;
            // /tmp may be a RAM filesystem. An unnamed file also disappears on worker death.
            let disk = Path::new("/var/tmp");
            if fs2::available_space(disk).map_err(|_| Error::Unavailable)? < size + (1 << 30) {
                return Err(BUSY);
            }
            let file = tempfile::tempfile_in(disk).map_err(|_| Error::Unavailable)?;
            let mut output = tokio::fs::File::from_std(file);
            let mut last = 0;
            progress(PresentationProgress::Download(0));
            let sha256 = session
                .download_with_progress(&full, size, MAX_LARGE_PPTX_BYTES, &mut output, |bytes| {
                    let percent = (bytes * 100 / size) as u8;
                    if percent > last {
                        last = percent;
                        progress(PresentationProgress::Download(percent));
                    }
                })
                .await?;
            verify_file(session, &full, &before).await?;
            *cache = Some(Download {
                root: root.to_owned(),
                path: path.to_owned(),
                metadata: before.clone(),
                sha256,
                file: output.into_std().await,
                _permit: permit,
            });
        }
        let snapshot = cache.as_ref().ok_or(PATH)?;
        // Open an independent, read-only file description for the networkless reader's stdin.
        let input = File::open(format!("/proc/self/fd/{}", snapshot.file.as_raw_fd()))
            .map_err(|_| Error::Unavailable)?;
        progress(PresentationProgress::ReadSlides);
        let mut page = pdf::presentation(
            input,
            args["start"].as_u64().unwrap_or(0),
            args["limit"].as_u64().unwrap_or(20),
        )
        .await?;
        verify_file(session, &full, &before).await?;
        page["root"] = json!(root);
        page["path"] = json!(path);
        page["sha256"] = json!(snapshot.sha256);
        Ok(page)
    }
}

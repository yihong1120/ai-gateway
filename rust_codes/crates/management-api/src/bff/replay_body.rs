//! Keep large uploads replayable after a server-side token refresh without buffering them in RAM.
use super::{Error, err, internal};
use axum::body::{Body, Bytes};
use futures_util::StreamExt;
use serde_json::json;
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
const MEMORY_LIMIT: usize = 1024 * 1024;
pub(super) enum ReplayBody {
    Memory(Bytes),
    File { file: NamedTempFile, len: u64 },
}
impl ReplayBody {
    pub(super) async fn read(body: Body) -> Result<Self, Error> {
        let mut chunks = body.into_data_stream();
        let mut memory = Vec::new();
        let mut spool: Option<(NamedTempFile, tokio::fs::File)> = None;
        let mut len = 0u64;
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|_| err(400, json!("invalid_request_body")))?;
            len += chunk.len() as u64;
            if spool.is_none() && len > MEMORY_LIMIT as u64 {
                let (name, file) = tokio::task::spawn_blocking(|| -> std::io::Result<_> {
                    let temp = NamedTempFile::new()?;
                    let file = temp.reopen()?;
                    Ok((temp, file))
                })
                .await
                .map_err(|_| internal())?
                .map_err(|_| internal())?;
                let mut file = tokio::fs::File::from_std(file);
                file.write_all(&memory).await.map_err(|_| internal())?;
                memory.clear();
                spool = Some((name, file));
            }
            if let Some((_, file)) = spool.as_mut() {
                file.write_all(&chunk).await.map_err(|_| internal())?
            } else {
                memory.extend_from_slice(&chunk)
            }
        }
        if let Some((file, mut writer)) = spool {
            writer.flush().await.map_err(|_| internal())?;
            Ok(Self::File { file, len })
        } else {
            Ok(Self::Memory(memory.into()))
        }
    }
    pub(super) fn attach(
        &self,
        req: reqwest::RequestBuilder,
    ) -> Result<reqwest::RequestBuilder, Error> {
        Ok(match self {
            Self::Memory(data) => req.body(data.clone()),
            Self::File { file, len } => {
                let reader = tokio::fs::File::from_std(file.reopen().map_err(|_| internal())?);
                req.header("content-length", *len)
                    .body(reqwest::Body::from(reader))
            }
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    #[tokio::test]
    async fn large_upload_can_be_read_twice_from_the_start() {
        let bytes = (0..(33 * 1024 * 1024))
            .map(|n| (n % 251) as u8)
            .collect::<Vec<_>>();
        let stored = ReplayBody::read(Body::from(bytes.clone()))
            .await
            .ok()
            .unwrap();
        let ReplayBody::File { file, len } = stored else {
            panic!("upload was not spooled")
        };
        assert_eq!(len, bytes.len() as u64);
        for _ in 0..2 {
            let mut data = vec![];
            file.reopen().unwrap().read_to_end(&mut data).unwrap();
            assert_eq!(data, bytes);
        }
    }
}

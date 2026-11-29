use crate::{Error, Result};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tokio::{
    fs::File,
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

#[derive(Clone)]
pub struct Bridge(pub Option<PathBuf>);

pub(super) async fn line(reader: &mut BufReader<UnixStream>) -> Result<Value> {
    let mut line = Vec::new();
    let n = (&mut *reader)
        .take(16 * 1024 * 1024)
        .read_until(b'\n', &mut line)
        .await?;
    if n == 0 || line.last() != Some(&b'\n') {
        return Err(Error::host());
    }
    let data: Value = serde_json::from_slice(&line).map_err(|_| Error::host())?;
    if data.get("error").is_some() {
        return Err(Error::host());
    }
    Ok(data)
}

impl Bridge {
    pub(super) async fn open(
        &self,
        owner: &str,
        op: &str,
        mut fields: Value,
    ) -> Result<BufReader<UnixStream>> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let path = self
            .0
            .as_ref()
            .ok_or_else(|| Error(503, "此操作需要已設定的公文處理服務。".into()))?;
        let meta = tokio::fs::symlink_metadata(path).await?;
        if !meta.file_type().is_socket() || meta.mode() & 0o077 != 0 {
            return Err(Error::host());
        }
        let mut stream = UnixStream::connect(path).await?;
        fields["owner"] = json!(owner);
        fields["operation"] = json!(op);
        let mut msg = serde_json::to_vec(&fields).map_err(|_| Error::host())?;
        msg.push(b'\n');
        stream.write_all(&msg).await?;
        Ok(BufReader::new(stream))
    }
    pub async fn value(&self, owner: &str, op: &str, fields: Value) -> Result<Value> {
        let mut stream = self.open(owner, op, fields).await?;
        line(&mut stream)
            .await?
            .get("value")
            .cloned()
            .ok_or_else(Error::host)
    }
    pub async fn download(
        &self,
        owner: &str,
        generation: &str,
        item: &Value,
        path: &Path,
    ) -> Result<()> {
        let mut stream = self
            .open(
                owner,
                "download",
                json!({"generation":generation,"attachment":item}),
            )
            .await?;
        let len = line(&mut stream).await?["length"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or_else(Error::host)?;
        let mut output = File::create_new(path).await?;
        if tokio::io::copy(&mut stream.take(len), &mut output).await? != len {
            return Err(Error::host());
        }
        output.flush().await?;
        Ok(())
    }
    pub async fn source(
        &self,
        owner: &str,
        generation: &str,
        job: &str,
        item: &Value,
        path: &Path,
        name: &str,
    ) -> Result<String> {
        let mut input = File::open(path).await?;
        let length = input.metadata().await?.len();
        let mut stream = self
            .open(
                owner,
                "source",
                json!({"generation":generation,"job":job,"part":item["url"],"length":length,"name":name}),
            )
            .await?;
        if tokio::io::copy(&mut input, stream.get_mut()).await? != length {
            return Err(Error::host());
        }
        line(&mut stream).await?["value"]["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(Error::host)
    }
}

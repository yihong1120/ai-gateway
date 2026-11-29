//! Access stock Open WebUI with the caller's own session, including storage-provider backed files.
use super::*;
use reqwest::{RequestBuilder, Url};

impl App {
    pub(crate) fn credentials(
        &self,
        h: &HeaderMap,
        mut req: RequestBuilder,
    ) -> Result<RequestBuilder> {
        if !h.contains_key(header::AUTHORIZATION) && !h.contains_key(header::COOKIE) {
            return Err(Error(401, "Unauthorized".into()));
        }
        for key in [header::AUTHORIZATION, header::COOKIE] {
            if h.get_all(&key).iter().count() > 1 {
                return Err(Error(401, "Unauthorized".into()));
            }
            if let Some(v) = h.get(&key) {
                req = req.header(key, v);
            }
        }
        Ok(req)
    }
    fn file_url(&self, id: &str, bytes: bool) -> Result<Url> {
        if id.is_empty()
            || id.len() > 200
            || id == "."
            || id == ".."
            || id.chars().any(|v| v.is_control())
        {
            return Err(Error::invalid("無效的檔案識別碼。"));
        }
        let mut url = Url::parse(&self.base).map_err(|_| Error::host())?;
        {
            let mut path = url.path_segments_mut().map_err(|_| Error::host())?;
            path.clear().extend(["api", "v1", "files", id]);
            if bytes {
                path.push("content");
            }
        }
        Ok(url)
    }
    pub(crate) async fn owned_file(&self, h: &HeaderMap, owner: &str, id: &str) -> Result<Value> {
        let req = self.http.get(self.file_url(id, false)?);
        let r = self
            .credentials(h, req)?
            .send()
            .await
            .map_err(|_| Error::host())?;
        let denied = || Error::invalid("請選擇自己擁有的檔案。");
        if matches!(r.status().as_u16(), 401 | 403 | 404) {
            return Err(denied());
        }
        if !r.status().is_success() {
            return Err(Error::host());
        }
        let m: Value = r.json().await.map_err(|_| Error::host())?;
        if m["id"] != id || m["user_id"] != owner {
            return Err(denied());
        }
        Ok(m)
    }
    pub(crate) async fn file_bytes(
        &self,
        h: &HeaderMap,
        owner: &str,
        id: &str,
        limit: usize,
    ) -> Result<(Value, Vec<u8>)> {
        let metadata = self.owned_file(h, owner, id).await?;
        let req = self.http.get(self.file_url(id, true)?);
        let mut r = self
            .credentials(h, req)?
            .send()
            .await
            .map_err(|_| Error::host())?;
        if !r.status().is_success() {
            return Err(Error::invalid("無法讀取本人檔案。"));
        }
        let too_big = || Error(413, "檔案超過大小限制。".into());
        if r.content_length().is_some_and(|n| n > limit as u64) {
            return Err(too_big());
        }
        let mut buf = vec![];
        while let Some(chunk) = r.chunk().await.map_err(|_| Error::host())? {
            if chunk.len() > limit - buf.len() {
                return Err(too_big());
            }
            buf.extend_from_slice(&chunk);
        }
        let after = self.owned_file(h, owner, id).await?;
        if after["path"] != metadata["path"]
            || after["meta"] != metadata["meta"]
            || after["filename"] != metadata["filename"]
        {
            return Err(Error(409, "檔案資料已變更，請重試。".into()));
        }
        Ok((metadata, buf))
    }
}

pub(super) fn pool() -> document_workflow::Result<Option<sqlx::PgPool>> {
    let dsn = std::env::var("DATABASE_URL");
    Ok(dsn
        .ok()
        .filter(|s| !s.is_empty())
        .map(|url| {
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(4)
                .connect_lazy(&url)
        })
        .transpose()?)
}

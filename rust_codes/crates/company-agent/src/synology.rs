//! Read-only DSM File Station transport. A new session has its own cookie jar.
pub mod binding;
#[cfg(test)]
mod stream_tests;
use reqwest::Url;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::io::{AsyncSeekExt, AsyncWriteExt, BufWriter};

#[derive(Debug)]
pub enum Error {
    Config,
    Remote,
    Path,
    TooLarge,
    Login,
    Binding,
}
const PATH: Error = Error::Path;
const REMOTE: Error = Error::Remote;
const TOO_LARGE: Error = Error::TooLarge;

fn download_fields(encoded_paths: &str) -> [(&str, &str); 5] {
    [
        ("api", "SYNO.FileStation.Download"),
        ("method", "download"),
        ("version", "2"),
        ("path", encoded_paths),
        ("mode", "open"),
    ]
}

pub fn checked_origin(u: &Url) -> Result<(), Error> {
    if u.scheme() != "https"
        || !u.has_host()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.path() != "/"
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return Err(Error::Config);
    }
    Ok(())
}
pub fn relative(path: &str) -> Result<(), Error> {
    if path.is_empty()
        || path.chars().count() > 1000
        || path.contains([':', '\\'])
        || path
            .split('/')
            .any(|p| p.is_empty() || p.starts_with('.') || p.chars().any(|c| (c as u32) < 32))
    {
        return Err(PATH);
    }
    Ok(())
}
pub struct Session {
    http: reqwest::Client,
    endpoint: Url,
}
impl Session {
    pub fn new(origin: &Url) -> Result<Self, Error> {
        checked_origin(origin)?;
        Self::connect(origin)
    }
    #[cfg(feature = "test-fixtures")]
    pub fn loopback_fixture(origin: &Url) -> Result<Self, Error> {
        if origin.scheme() != "http"
            || origin.host_str() != Some("127.0.0.1")
            || origin.path() != "/"
            || !origin.username().is_empty()
            || origin.password().is_some()
            || origin.query().is_some()
            || origin.fragment().is_some()
        {
            return Err(Error::Config);
        }
        Self::connect(origin)
    }
    fn connect(origin: &Url) -> Result<Self, Error> {
        let uri = origin
            .join("/webapi/entry.cgi")
            .map_err(|_| Error::Config)?;
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .cookie_store(true)
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(Duration::from_secs(30))
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| Error::Config)?;
        Ok(Self {
            http,
            endpoint: uri,
        })
    }
    async fn bytes(request: reqwest::RequestBuilder, max: usize) -> Result<Vec<u8>, Error> {
        let mut res = request.send().await.map_err(|_| REMOTE)?;
        if !res.status().is_success() {
            return Err(REMOTE);
        }
        let mut out = vec![];
        while let Some(chunk) = res.chunk().await.map_err(|_| REMOTE)? {
            if out.len() + chunk.len() > max {
                return Err(TOO_LARGE);
            }
            out.extend_from_slice(&chunk)
        }
        Ok(out)
    }
    pub async fn api(
        &self,
        api: &str,
        method: &str,
        version: &str,
        args: &[(&str, &str)],
    ) -> Result<Value, Error> {
        if !matches!(
            (api, method),
            ("SYNO.API.Auth", "login" | "logout")
                | ("SYNO.FileStation.Info", "get")
                | ("SYNO.FileStation.List", "list_share" | "list" | "getinfo")
        ) {
            return Err(PATH);
        }
        let mut fields = vec![("api", api), ("method", method), ("version", version)];
        fields.extend_from_slice(args);
        let request = self.http.post(self.endpoint.clone()).form(&fields);
        let data = Self::bytes(request, 2_000_000).await?;
        let result: Value = serde_json::from_slice(&data).map_err(|_| REMOTE)?;
        if result["success"] != true {
            if (api, method) == ("SYNO.API.Auth", "login") {
                return Err(Error::Login);
            }
            return Err(REMOTE);
        }
        Ok(result.get("data").cloned().unwrap_or_else(|| json!({})))
    }
    pub async fn shares(&self) -> Result<Vec<String>, Error> {
        let mut paths = vec![];
        for offset in (0..1000).step_by(100) {
            let listing = self
                .api(
                    "SYNO.FileStation.List",
                    "list_share",
                    "2",
                    &[("offset", &offset.to_string()), ("limit", "100")],
                )
                .await?;
            let rows = listing["shares"].as_array().ok_or(REMOTE)?;
            if rows.len() > 100 {
                return Err(REMOTE);
            }
            for r in rows {
                if let Some(path) = r["path"].as_str().filter(|p| p.starts_with('/')) {
                    let name = &path[1..];
                    relative(name)?;
                    if !name.contains('/') && r["isdir"] == true {
                        paths.push(path.to_owned())
                    }
                }
            }
            let total = listing["total"].as_u64().unwrap_or(0);
            if offset + rows.len() >= total as usize {
                return Ok(paths);
            }
            if rows.is_empty() {
                break;
            }
        }
        Err(REMOTE)
    }
    pub async fn info(&self, path: &str) -> Result<Value, Error> {
        let args = json!([path]).to_string();
        let data = self
            .api(
                "SYNO.FileStation.List",
                "getinfo",
                "2",
                &[
                    ("path", &args),
                    (
                        "additional",
                        r#"["real_path","size","time","mount_point_type"]"#,
                    ),
                ],
            )
            .await?;
        let files = data["files"].as_array().ok_or(PATH)?;
        if files.len() != 1 || files[0]["path"] != path {
            return Err(PATH);
        }
        Ok(files[0].clone())
    }
    pub async fn listing(&self, path: &str, offset: usize, limit: usize) -> Result<Value, Error> {
        let val = json!(path).to_string();
        self.api(
            "SYNO.FileStation.List",
            "list",
            "2",
            &[
                ("folder_path", &val),
                ("offset", &offset.to_string()),
                ("limit", &limit.to_string()),
                ("sort_by", "name"),
                ("sort_direction", "asc"),
                (
                    "additional",
                    r#"["real_path","size","time","mount_point_type"]"#,
                ),
            ],
        )
        .await
    }
}
impl Session {
    pub async fn login(&self, account: &str, password: &str) -> Result<(), Error> {
        let data = self
            .api(
                "SYNO.API.Auth",
                "login",
                "6",
                &[
                    ("account", account),
                    ("passwd", password),
                    ("session", "FileStation"),
                    ("format", "cookie"),
                ],
            )
            .await?;
        if data["sid"].as_str().is_none_or(str::is_empty) {
            return Err(Error::Login);
        }
        Ok(())
    }
    pub async fn logout(&self) -> Result<(), Error> {
        self.api(
            "SYNO.API.Auth",
            "logout",
            "6",
            &[("session", "FileStation")],
        )
        .await?;
        Ok(())
    }
    fn download_request(&self, path: &str) -> reqwest::RequestBuilder {
        let path = json!([path]).to_string();
        self.http
            .post(self.endpoint.clone())
            .form(&download_fields(&path))
    }
    pub async fn download(&self, path: &str, limit: usize) -> Result<Vec<u8>, Error> {
        Self::bytes(self.download_request(path), limit).await
    }
    /// Write into a fresh private tempfile owned by the caller. Discard it on error or cancellation.
    /// Returns the SHA-256 of the complete file with its size checked against File Station metadata.
    pub async fn download_to(
        &self,
        path: &str,
        expected_size: u64,
        max_size: u64,
        output: &mut tokio::fs::File,
    ) -> Result<String, Error> {
        self.download_with_progress(path, expected_size, max_size, output, |_| {})
            .await
    }
    pub async fn download_with_progress(
        &self,
        path: &str,
        expected_size: u64,
        max_size: u64,
        output: &mut tokio::fs::File,
        mut received: impl FnMut(u64),
    ) -> Result<String, Error> {
        if expected_size > max_size {
            return Err(TOO_LARGE);
        }
        if output.metadata().await.map_err(|_| REMOTE)?.len() != 0
            || output.stream_position().await.map_err(|_| REMOTE)? != 0
        {
            return Err(PATH);
        }
        let mut response = self
            .download_request(path)
            .header(reqwest::header::ACCEPT_ENCODING, "identity")
            .timeout(Duration::from_secs(45 * 60))
            .send()
            .await
            .map_err(|_| REMOTE)?;
        if response.status() != reqwest::StatusCode::OK
            || response
                .content_length()
                .is_some_and(|n| n != expected_size)
        {
            return Err(REMOTE);
        }
        let mut written = 0u64;
        let mut sha = Sha256::new();
        let mut writer = BufWriter::with_capacity(256 * 1024, output);
        while let Some(chunk) = response.chunk().await.map_err(|_| REMOTE)? {
            written = written.checked_add(chunk.len() as u64).ok_or(TOO_LARGE)?;
            if written > expected_size {
                return Err(TOO_LARGE);
            }
            writer.write_all(&chunk).await.map_err(|_| REMOTE)?;
            sha.update(&chunk);
            received(written);
        }
        if written != expected_size {
            return Err(REMOTE);
        }
        writer.flush().await.map_err(|_| REMOTE)?;
        Ok(format!("{:x}", sha.finalize()))
    }
    /// Recheck File Station download permission before reading a previously staged presentation.
    pub async fn verify_presentation_access(
        &self,
        path: &str,
        expected_size: u64,
    ) -> Result<(), Error> {
        use reqwest::header::{ACCEPT_ENCODING, CONTENT_RANGE, CONTENT_TYPE, RANGE};
        let signature = b"PK\x03\x04";
        if expected_size < signature.len() as u64 {
            return Err(PATH);
        }
        let paths = json!([path]).to_string();
        let mut response = self
            .http
            .get(self.endpoint.clone())
            .query(&download_fields(&paths))
            .header(RANGE, "bytes=0-3")
            .header(ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(|_| REMOTE)?;
        let ranges = response.headers().get_all(CONTENT_RANGE);
        let expected_length = match response.status() {
            reqwest::StatusCode::PARTIAL_CONTENT => {
                let wanted = format!("bytes 0-3/{expected_size}");
                let mut supplied = ranges.iter();
                if supplied.next().map(|v| v.as_bytes()) != Some(wanted.as_bytes())
                    || supplied.next().is_some()
                {
                    return Err(REMOTE);
                }
                4
            }
            reqwest::StatusCode::OK if ranges.iter().next().is_none() => expected_size,
            _ => return Err(REMOTE),
        };
        let is_json = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"));
        if is_json
            || response
                .content_length()
                .is_some_and(|n| n != expected_length)
        {
            return Err(REMOTE);
        }
        let mut checked = 0;
        while checked < signature.len() {
            let chunk = response.chunk().await.map_err(|_| REMOTE)?.ok_or(REMOTE)?;
            let count = chunk.len().min(signature.len() - checked);
            if chunk[..count] != signature[checked..checked + count] {
                return Err(REMOTE);
            }
            checked += count;
        }
        Ok(())
    }
    pub async fn verify_shares(&self, account: &str, password: &str) -> Result<Vec<String>, Error> {
        self.login(account, password).await?;
        let result = async {
            self.api("SYNO.FileStation.Info", "get", "2", &[]).await?;
            self.shares().await
        }
        .await;
        let logout = self.logout().await;
        let shares = result?;
        logout?;
        Ok(shares)
    }
}

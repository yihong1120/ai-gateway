//! Cloud object locations are generated from server configuration and WebUI file IDs.
use super::*;
use axum::body::Bytes;
use futures::StreamExt;
use object_store::{
    ClientOptions, ObjectStore, PutOptions, RetryConfig, TagSet, aws::AmazonS3Builder,
    azure::MicrosoftAzureBuilder, gcp::GoogleCloudStorageBuilder, path::Path as ObjectPath,
};
use std::path::Path;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use url::Url;

const STORAGE: Error = Error(503, "附件儲存服務暫時無法使用。");
const CHANGED: Error = Error(409, "附件內容或儲存位置已變更。");
#[derive(Clone)]
pub(super) struct Cloud {
    store: Arc<dyn ObjectStore>,
    uri_prefix: String,
    key_prefix: String,
    tags: bool,
}
fn setting(name: &str) -> Option<String> {
    env::var(name).ok().filter(|x| !x.is_empty())
}
fn bucket(name: &str) -> Result<String> {
    let s = setting(name).with_context(|| format!("set {name}"))?;
    ensure!(
        s != "."
            && s != ".."
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')),
        "invalid storage container"
    );
    Ok(s)
}
fn endpoint(raw: &str) -> Result<Url> {
    let u = Url::parse(raw)?;
    ensure!(
        u.has_host()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && (u.scheme() == "https"
                || (u.scheme() == "http" && matches!(u.host_str(), Some("127.0.0.1" | "[::1]")))),
        "object storage requires HTTPS or numeric loopback"
    );
    Ok(u)
}
impl Cloud {
    pub fn load() -> Result<Option<Self>> {
        let retry = RetryConfig {
            max_retries: 0,
            ..Default::default()
        };
        let options = ClientOptions::new()
            .with_timeout(Duration::from_secs(50))
            .with_connect_timeout(Duration::from_secs(5));
        let (store, uri_prefix, key_prefix, tags): (Arc<dyn ObjectStore>, String, String, bool) =
            match opt("STORAGE_PROVIDER", "local").as_str() {
                "local" => return Ok(None),
                "s3" => {
                    let name = bucket("S3_BUCKET_NAME")?;
                    let prefix = opt("S3_KEY_PREFIX", "").trim_matches('/').to_owned();
                    if !prefix.is_empty() {
                        ObjectPath::parse(&prefix)?;
                    }
                    let mut b = AmazonS3Builder::from_env()
                        .with_bucket_name(&name)
                        .with_retry(retry)
                        .with_client_options(options);
                    if let Some(r) = setting("S3_REGION_NAME") {
                        b = b.with_region(r);
                    }
                    if let (Some(id), Some(secret)) =
                        (setting("S3_ACCESS_KEY_ID"), setting("S3_SECRET_ACCESS_KEY"))
                    {
                        b = b.with_access_key_id(id).with_secret_access_key(secret);
                    }
                    let style = opt("S3_ADDRESSING_STYLE", "auto");
                    ensure!(
                        matches!(style.as_str(), "auto" | "path" | "virtual"),
                        "unsupported S3 addressing style"
                    );
                    if flag("S3_USE_ACCELERATE_ENDPOINT", false) {
                        ensure!(
                            setting("S3_ENDPOINT_URL").is_none() && style != "path",
                            "invalid S3 accelerated endpoint configuration"
                        );
                        b = b
                            .with_virtual_hosted_style_request(true)
                            .with_endpoint(format!("https://{name}.s3-accelerate.amazonaws.com"));
                    } else if let Some(raw) = setting("S3_ENDPOINT_URL") {
                        let mut ep = endpoint(&raw)?;
                        if style == "virtual" {
                            let host = ep.host_str().context("missing S3 endpoint host")?;
                            ep.set_host(Some(&format!("{name}.{host}")))?;
                            b = b.with_virtual_hosted_style_request(true);
                        }
                        b = b
                            .with_allow_http(ep.scheme() == "http")
                            .with_endpoint(ep.as_str().trim_end_matches('/'));
                    } else if style != "auto" {
                        b = b.with_virtual_hosted_style_request(style == "virtual");
                    }
                    (
                        Arc::new(b.build()?),
                        format!("s3://{name}/"),
                        prefix,
                        flag("S3_ENABLE_TAGGING", false),
                    )
                }
                "gcs" => {
                    let name = bucket("GCS_BUCKET_NAME")?;
                    let mut b = GoogleCloudStorageBuilder::from_env()
                        .with_bucket_name(&name)
                        .with_retry(retry)
                        .with_client_options(options);
                    if let Some(k) = setting("GOOGLE_APPLICATION_CREDENTIALS_JSON") {
                        b = b.with_service_account_key(k);
                    }
                    (
                        Arc::new(b.build()?),
                        format!("gs://{name}/"),
                        String::new(),
                        false,
                    )
                }
                "azure" => {
                    let name = bucket("AZURE_STORAGE_CONTAINER_NAME")?;
                    let raw =
                        setting("AZURE_STORAGE_ENDPOINT").context("set AZURE_STORAGE_ENDPOINT")?;
                    let ep = endpoint(&raw)?;
                    let account = setting("AZURE_STORAGE_ACCOUNT_NAME")
                        .or_else(|| ep.host_str()?.split('.').next().map(str::to_owned))
                        .context("missing Azure account name")?;
                    let mut b = MicrosoftAzureBuilder::from_env()
                        .with_account(account)
                        .with_container_name(&name)
                        .with_retry(retry)
                        .with_client_options(options)
                        .with_allow_http(ep.scheme() == "http")
                        .with_endpoint(raw.trim_end_matches('/').to_owned());
                    if let Some(k) = setting("AZURE_STORAGE_KEY") {
                        b = b.with_access_key(k);
                    }
                    (
                        Arc::new(b.build()?),
                        format!("{}/{name}/", raw.trim_end_matches('/')),
                        String::new(),
                        false,
                    )
                }
                _ => anyhow::bail!("unsupported WebUI storage provider"),
            };
        Ok(Some(Self {
            store,
            uri_prefix,
            key_prefix,
            tags,
        }))
    }
    fn prefix(&self) -> String {
        if self.key_prefix.is_empty() {
            String::new()
        } else {
            format!("{}/", self.key_prefix)
        }
    }
    fn object(&self, location: &str, id: &str) -> Api<ObjectPath> {
        let key = location.strip_prefix(&self.uri_prefix).ok_or(CHANGED)?;
        let prefix = self.prefix();
        let name = key.strip_prefix(&prefix).ok_or(CHANGED)?;
        if Uuid::parse_str(id).is_err()
            || name.contains('/')
            || !(name.starts_with(&format!("{id}_")) || name.starts_with(&format!("{id}.")))
        {
            return Err(CHANGED);
        }
        ObjectPath::parse(key).map_err(|_| CHANGED)
    }
    pub async fn upload(
        &self,
        app: &App,
        id: &str,
        owner: &str,
        filename: &str,
        data: Vec<u8>,
    ) -> Api<String> {
        let location = format!("{}{}{}", self.uri_prefix, self.prefix(), filename);
        let object = self.object(&location, id)?;
        let mut tags = TagSet::default();
        if self.tags {
            let (email,name):(String,String)=sqlx::query_as(r#"SELECT coalesce(to_jsonb(u)->>'email',''),coalesce(to_jsonb(u)->>'name','') FROM "user" u WHERE id=$1"#).bind(owner).fetch_one(&app.host).await.map_err(|_|DB)?;
            for (key, value) in [
                ("OpenWebUI-User-Email", email.as_str()),
                ("OpenWebUI-User-Id", owner),
                ("OpenWebUI-User-Name", &name),
                ("OpenWebUI-File-Id", id),
            ] {
                let value = value
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || " äöüÄÖÜß+-=._:/@".contains(*c))
                    .collect::<String>();
                tags.push(key, &value);
            }
        }
        self.store
            .put_opts(
                &object,
                Bytes::from(data).into(),
                PutOptions {
                    tags,
                    ..Default::default()
                },
            )
            .await
            .map_err(|_| STORAGE)?;
        Ok(location)
    }
    pub async fn discard(&self, location: &str, id: &str) {
        if let Ok(path) = self.object(location, id) {
            let _ = self.store.delete(&path).await;
        }
    }
    pub async fn stage(
        &self,
        files: &mut [Value],
        images: &std::collections::HashMap<usize, Vec<u8>>,
    ) -> Api<TempDir> {
        let cache = TempDir::new().map_err(|_| DB)?;
        for (i, file) in files.iter_mut().enumerate() {
            if images.contains_key(&i) {
                continue;
            }
            let key = self.object(
                file["path"].as_str().ok_or(CHANGED)?,
                file["id"].as_str().ok_or(CHANGED)?,
            )?;
            let remote = self.store.get(&key).await.map_err(|_| STORAGE)?;
            let expected = remote.meta.size;
            if expected == 0
                || expected > files::MAX_BYTES as u64
                || file["size"].as_u64().is_some_and(|s| s != expected)
            {
                return Err(CHANGED);
            }
            let dest = cache.path().join(i.to_string());
            let mut output = tokio::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&dest)
                .await
                .map_err(|_| DB)?;
            let mut stream = remote.into_stream();
            let mut seen = 0;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|_| STORAGE)?;
                seen += chunk.len() as u64;
                if seen > expected {
                    return Err(CHANGED);
                }
                output.write_all(&chunk).await.map_err(|_| DB)?;
            }
            if seen != expected {
                return Err(CHANGED);
            }
            output.flush().await.map_err(|_| DB)?;
            file["path"] = json!(dest);
        }
        Ok(cache)
    }
}
pub(super) async fn snapshot(
    app: &App,
    mut files: Vec<Value>,
    images: std::collections::HashMap<usize, Vec<u8>>,
) -> Api<files::Snapshot> {
    let staged = if let Some(cloud) = &app.cloud {
        Some(cloud.stage(&mut files, &images).await?)
    } else {
        None
    };
    let uploads = staged
        .as_ref()
        .map(TempDir::path)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| app.uploads.clone());
    let root = app.sources.clone();
    let ns = app.scope.namespace.clone();
    tokio::task::spawn_blocking(move || {
        let _hold_cache = staged;
        files::Snapshot::with_images(&root, &uploads, &ns, &files, &images)
    })
    .await
    .map_err(|_| DB)?
    .map_err(Into::into)
}

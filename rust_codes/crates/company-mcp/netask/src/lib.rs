//! Authenticated Netask EIP reads and confirmed private calendar imports.
mod calendar_attachments;
pub mod calendar_delivery;
pub mod calendar_edits;
pub mod calendar_preview;
mod calendar_projects;
mod calendar_supersession;
pub mod calendar_wire;
mod login_wire;
mod parse;
pub use parse::{
    calendar_detail_rows as decode_calendar_detail, unescape as decode_calendar_field,
};
#[cfg(feature = "python")]
mod python;
use fernet::Fernet;
use regex::Regex;
use reqwest::{Client, RequestBuilder, Url, cookie::Jar};
use serde::Deserialize;
use serde_json::Value;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{
    env,
    fs::OpenOptions,
    io::{Cursor, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use zeroize::{ZeroizeOnDrop, Zeroizing};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("EIP 設定或私人金鑰無效。")]
    Configuration,
    #[error("EIP 本人帳號、已保存憑證或綁定版本已變更。")]
    Binding,
    #[error("EIP 登入或工作階段無法確認。")]
    Authentication,
    #[error("EIP 網路或資料庫暫時無法使用。")]
    Unavailable,
    #[error("EIP 資料格式或查詢範圍無效。")]
    Invalid,
    #[error("EIP 資料超過大小限制。")]
    Limit,
}
pub type Result<T> = std::result::Result<T, Error>;
const ORIGIN: &str = "http://eip.jiedar.com.tw";
static EVENT_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?;[0-9]+$")
        .unwrap()
});
#[derive(Clone)]
pub struct AccountStore {
    db: PgPool,
    key_file: PathBuf,
    origin: Url,
}
#[derive(Deserialize, ZeroizeOnDrop)]
struct Saved {
    account: String,
    password: String,
}
#[derive(Deserialize, ZeroizeOnDrop)]
struct Envelope {
    owner: String,
    value: Saved,
}
impl AccountStore {
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn for_loopback_test(db: PgPool, key_file: PathBuf, port: u16) -> Self {
        Self {
            db,
            key_file,
            origin: Url::parse(&format!("http://127.0.0.1:{port}")).unwrap(),
        }
    }

    /// The pool must have its search_path set to the deployment's EIP schema.
    pub fn using_pool(db: PgPool, key_file: PathBuf) -> Self {
        Self {
            db,
            key_file,
            origin: Url::parse(ORIGIN).unwrap(),
        }
    }
    pub fn key_path() -> Result<PathBuf> {
        env::var_os("EIP_AUTOMATION_KEY_FILE")
            .map(PathBuf::from)
            .or_else(|| {
                env::var_os("HOME").map(|x| {
                    PathBuf::from(x).join(".local/state/ai-gateway/secrets/eip-automation.key")
                })
            })
            .ok_or(Error::Configuration)
    }
    pub async fn from_env() -> Result<Self> {
        let dsn = env::var("EIP_DATABASE_URL")
            .or_else(|_| env::var("DATABASE_URL"))
            .map_err(|_| Error::Configuration)?;
        let schema = env::var("EIP_DB_SCHEMA").unwrap_or_else(|_| "eip".into());
        if schema.len() > 63
            || !(schema == "eip"
                || schema.strip_prefix("eip_").is_some_and(|x| {
                    !x.is_empty()
                        && x.bytes()
                            .all(|v| v.is_ascii_lowercase() || v.is_ascii_digit() || v == b'_')
                }))
        {
            return Err(Error::Configuration);
        }
        let options = PgConnectOptions::from_str(&dsn)
            .map_err(|_| Error::Configuration)?
            .options([
                ("search_path", schema.as_str()),
                ("statement_timeout", "30000"),
            ]);
        let db = PgPoolOptions::new()
            .max_connections(6)
            .acquire_timeout(Duration::from_secs(5))
            .connect_with(options)
            .await
            .map_err(|_| Error::Unavailable)?;
        Ok(Self::using_pool(db, Self::key_path()?))
    }
    /// Recheck the currently stored account binding without reading its password.
    pub async fn has_generation(&self, owner: &str, generation: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM accounts WHERE owner=$1 AND generation=$2 AND secret IS NOT NULL)")
            .bind(owner).bind(generation).fetch_one(&self.db).await.map_err(|_| Error::Unavailable)
    }
    fn decrypt(&self, owner: &str, encoded: &[u8]) -> Result<Envelope> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.key_file)
            .map_err(|_| Error::Configuration)?;
        let meta = file.metadata().map_err(|_| Error::Configuration)?;
        if !meta.is_file() || meta.mode() & 0o077 != 0 || meta.len() > 1024 {
            return Err(Error::Configuration);
        }
        let mut key = Zeroizing::new(String::new());
        file.take(1024)
            .read_to_string(&mut key)
            .map_err(|_| Error::Configuration)?;
        let cipher = Fernet::new(&key).ok_or(Error::Configuration)?;
        let raw = Zeroizing::new(
            cipher
                .decrypt(std::str::from_utf8(encoded).map_err(|_| Error::Binding)?)
                .map_err(|_| Error::Binding)?,
        );
        let val: Envelope = serde_json::from_slice(&raw).map_err(|_| Error::Binding)?;
        if val.owner != owner || val.value.account.is_empty() || val.value.password.is_empty() {
            return Err(Error::Binding);
        }
        Ok(val)
    }
    pub async fn session(&self, owner: &str, expected_generation: &str) -> Result<Session> {
        self.session_checked(owner,expected_generation,None).await
    }
    /// Operator checks must bind the explicitly authorised login before any remote request.
    pub async fn session_for_account(&self, owner: &str, generation: &str, account: &str) -> Result<Session> {
        if account.is_empty() {return Err(Error::Binding);}
        self.session_checked(owner,generation,Some(account)).await
    }
    async fn session_checked(&self, owner:&str,expected_generation:&str, expected_account:Option<&str>)->Result<Session>{
        let row: Option<(String, Option<Vec<u8>>)> =
            sqlx::query_as("SELECT identity,secret FROM accounts WHERE owner=$1 AND generation=$2")
                .bind(owner)
                .bind(expected_generation)
                .fetch_optional(&self.db)
                .await
                .map_err(|_| Error::Unavailable)?;
        let (identity, Some(secret)) = row.ok_or(Error::Binding)? else {
            return Err(Error::Binding);
        };
        let data = self.decrypt(owner, &secret)?;
        if expected_account.is_some_and(|name| name != data.value.account) {
            return Err(Error::Binding);
        }
        let binding = Binding {
            db: self.db.clone(),
            owner: owner.into(),
            generation: expected_generation.into(),
            identity,
        };
        Session::login(
            self.origin.clone(),
            Some(binding),
            &data.value.account,
            &data.value.password,
        )
        .await
    }
}
struct Binding {
    db: PgPool,
    owner: String,
    generation: String,
    identity: String,
}
pub struct Session {
    origin: Url,
    binding: Option<Binding>,
    identity: String,
    http: Client,
    ustr: Zeroizing<String>,
    upload_token: Mutex<Option<Zeroizing<String>>>,
    expires: std::time::Instant,
}
impl Session {
    /// Authenticate explicit credentials for a transient browser link. The host owns the WebUI session mapping.
    pub async fn manual_login(account: &str, password: &str) -> Result<Self> {
        Self::login(Url::parse(ORIGIN).unwrap(), None, account, password).await
    }
    #[cfg(any(test, feature = "test-fixtures"))]
    pub async fn manual_login_loopback(port: u16, account: &str, password: &str) -> Result<Self> {
        Self::login(
            Url::parse(&format!("http://127.0.0.1:{port}")).unwrap(),
            None,
            account,
            password,
        )
        .await
    }
    async fn login(
        origin: Url,
        binding: Option<Binding>,
        account: &str,
        password: &str,
    ) -> Result<Self> {
        if account.is_empty() || password.is_empty() {
            return Err(Error::Authentication);
        }
        let jar = Arc::new(Jar::default());
        let http = Client::builder()
            // The Netask landing page requires a User-Agent after a successful login RPC.
            .user_agent("ai-gateway-netask/1.0")
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .cookie_provider(jar.clone())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| Error::Configuration)?;
        let mut session = Session {
            origin,
            binding,
            identity: String::new(),
            expires: std::time::Instant::now() + Duration::from_secs(7200),
            http,
            ustr: Zeroizing::new(String::new()),
            upload_token: Mutex::new(None),
        };
        let page = session.get("/login", 4_000_000).await?;
        let csrf = login_wire::csrf(&page)?;
        let result = session
            .rpc(
                "Office3Login",
                1,
                false,
                &login_wire::login_form(account, password),
            )
            .await?;
        let (ustr, identity) = login_wire::identity(&result)?;
        if session
            .binding
            .as_ref()
            .is_some_and(|x| x.identity != identity)
        {
            return Err(Error::Binding);
        }
        session.identity = identity.to_owned();
        session.ustr = Zeroizing::new(ustr.to_owned());
        let url = session.url("/tw/findex.php")?;
        let landing = session
            .response(
                session
                    .http
                    .post(url)
                    .form(&login_wire::landing_form(&csrf, ustr)),
                4_000_000,
            )
            .await?;
        if let Some(token) = login_wire::upload_token(&landing) {
            *session
                .upload_token
                .get_mut()
                .map_err(|_| Error::Unavailable)? = Some(Zeroizing::new(token));
        }
        jar.add_cookie_str(&format!("u_str={ustr}; Path=/"), &session.origin);
        session.verify().await?;
        Ok(session)
    }
    pub fn identity(&self) -> &str {
        &self.identity
    }
    pub async fn verify(&self) -> Result<()> {
        if std::time::Instant::now() >= self.expires {
            return Err(Error::Authentication);
        }
        let Some(saved) = &self.binding else {
            return Ok(());
        };
        let still:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM accounts WHERE owner=$1 AND generation=$2 AND identity=$3 AND secret IS NOT NULL)").bind(&saved.owner).bind(&saved.generation).bind(&self.identity).fetch_one(&saved.db).await.map_err(|_|Error::Unavailable)?;
        if !still {
            return Err(Error::Binding);
        }
        Ok(())
    }
    fn url(&self, path: &str) -> Result<Url> {
        let url = self.origin.join(path).map_err(|_| Error::Invalid)?;
        if url.origin() != self.origin.origin()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(Error::Invalid);
        }
        Ok(url)
    }
    async fn response(&self, request: RequestBuilder, max: usize) -> Result<Vec<u8>> {
        let mut res = request.send().await.map_err(|_| Error::Unavailable)?;
        if !res.status().is_success() {
            return Err(
                if res.status().as_u16() == 401 || res.status().is_redirection() {
                    Error::Authentication
                } else {
                    Error::Unavailable
                },
            );
        }
        if res.url().origin() != self.origin.origin() {
            return Err(Error::Binding);
        }
        let mut offered = res.headers().get_all(reqwest::header::AUTHORIZATION).iter();
        if let Some(token) = offered
            .next()
            .filter(|_| offered.next().is_none())
            .and_then(|value| value.to_str().ok())
            .and_then(login_wire::response_upload_token)
        {
            // Header arrival orders rotating credentials independently of slow response bodies.
            *self.upload_token.lock().map_err(|_| Error::Unavailable)? =
                Some(Zeroizing::new(token.to_owned()));
        }
        let mut out = vec![];
        while let Some(chunk) = res.chunk().await.map_err(|_| Error::Unavailable)? {
            if out.len() + chunk.len() > max {
                return Err(Error::Limit);
            }
            out.extend_from_slice(&chunk)
        }
        Ok(out)
    }
    async fn get(&self, path: &str, max: usize) -> Result<Vec<u8>> {
        self.response(self.http.get(self.url(path)?), max).await
    }
    async fn rpc(
        &self,
        name: &str,
        success: u8,
        strict: bool,
        args: &[(&str, &str)],
    ) -> Result<Value> {
        let mut fields = vec![
            ("__rpcname", name),
            ("__style", "html"),
            ("charset", "utf8"),
            ("u_str", self.ustr.as_str()),
        ];
        fields.extend_from_slice(args);
        let body = self
            .response(
                self.http.post(self.url("/rpc2.php")?).form(&fields),
                4 * 1024 * 1024,
            )
            .await?;
        parse::rpc(
            std::str::from_utf8(&body).map_err(|_| Error::Invalid)?,
            success,
            strict,
        )
    }
    pub async fn documents(
        &self,
        folder: &str,
        start: Option<&str>,
        end: Option<&str>,
        page: u16,
    ) -> Result<Value> {
        if !parse::folder(folder) || page > 500 {
            return Err(Error::Invalid);
        }
        match (start, end) {
            (Some(a), Some(b)) => {
                parse::window(a, b, i64::MAX)?;
            }
            (None, None) if folder == "inbox" => {}
            _ => return Err(Error::Invalid),
        }
        self.verify().await?;
        let a = start.map(|v| format!("{v} 00:00:00")).unwrap_or_default();
        let b = end.map(|v| format!("{v} 23:59:59")).unwrap_or_default();
        let data = self
            .rpc(
                "List",
                0,
                false,
                &[
                    ("ap_name", "wf"),
                    ("__tag", "flow_list"),
                    ("curfolder", folder),
                    ("folder_id", "0"),
                    ("start_date", &a),
                    ("end_date", &b),
                    ("language", "tw"),
                    ("page", &page.to_string()),
                ],
            )
            .await?;
        let rows = parse::documents(&data, folder)?;
        self.verify().await?;
        Ok(rows)
    }
    /// Ask Netask's read-only CSV parser for a preview. No events are created.
    pub async fn stage_calendar(&self, csv: &[u8]) -> Result<Vec<Value>> {
        if csv.len() > 4 * 1024 * 1024 {
            return Err(Error::Limit);
        }
        self.verify().await?;
        let protected = std::str::from_utf8(csv)
            .map_err(|_| Error::Invalid)?
            .replace('%', "%25")
            .replace('+', "%2B");
        let file = reqwest::multipart::Part::bytes(protected.into_bytes())
            .file_name("calendar.csv")
            .mime_str("text/csv")
            .map_err(|_| Error::Configuration)?;
        let form = reqwest::multipart::Form::new()
            .text("__rpcname", "Common")
            .text("__style", "html")
            .text("charset", "utf8")
            .text("u_str", self.ustr.to_string())
            .text("ap_name", "CM_Import")
            .text("__tag", "import")
            .text("encoding", "UTF-8")
            .part("importfile", file);
        let raw = self
            .response(
                self.http.post(self.url("/rpc2.php")?).multipart(form),
                8 * 1024 * 1024,
            )
            .await?;
        let result = parse::rpc(
            std::str::from_utf8(&raw).map_err(|_| Error::Invalid)?,
            0,
            false,
        )?;
        let mut rows = Vec::new();
        for row in result.as_array().ok_or(Error::Invalid)?.iter().skip(1) {
            let cols = row
                .as_array()
                .filter(|r| r.len() == 29)
                .ok_or(Error::Invalid)?;
            if cols[..28].iter().all(|v| v.is_null() || v == "" || v == &0)
                && (cols[28] == "" || cols[28] == "0" || cols[28] == 0)
            {
                continue;
            }
            rows.push(row.clone());
        }
        self.verify().await?;
        Ok(rows)
    }

    pub async fn document_detail(&self, id: &str, folder: &str) -> Result<Value> {
        if !parse::folder(folder) || id.is_empty() || !id.bytes().all(|c| c.is_ascii_digit()) {
            return Err(Error::Invalid);
        }
        self.verify().await?;
        let data = self
            .rpc(
                "Detail",
                0,
                false,
                &[
                    ("ap_name", "wf"),
                    ("__tag", "flow_detail"),
                    ("flow_id", id),
                    ("folder", folder),
                    ("status", ""),
                ],
            )
            .await?;
        let detail = parse::document_detail(&data)?;
        self.verify().await?;
        Ok(detail)
    }
    /// Raw server-authenticated visible rows needed to distinguish shared and recurring events.
    pub async fn visible_calendar_rows(&self, start: &str, end: &str) -> Result<Value> {
        parse::window(start, end, 92)?;
        self.verify().await?;
        let result = self
            .rpc(
                "List",
                0,
                true,
                &[
                    ("ap_name", "cm"),
                    ("start_date", start),
                    ("end_date", end),
                    ("__tag", "event_list"),
                ],
            )
            .await?;
        self.verify().await?;
        Ok(result)
    }
    pub async fn visible_detail_rows(&self, id: &str) -> Result<Value> {
        if !EVENT_ID.is_match(id) {
            return Err(Error::Invalid);
        }
        self.verify().await?;
        let data = self
            .rpc(
                "Detail",
                0,
                true,
                &[("ap_name", "cm"), ("event_id", id), ("__tag", "viewdtl")],
            )
            .await?;
        self.verify().await?;
        Ok(Value::Array(
            data.as_array()
                .ok_or(Error::Invalid)?
                .iter()
                .skip(1)
                .cloned()
                .collect(),
        ))
    }
    /// One explicitly approved private event. No retry after the Update; the caller
    /// owns the durable unknown reservation. Verify the exact returned event by readback.
    pub async fn create_private_event(&self, line: &str) -> Result<(String, Value)> {
        self.verify().await?;
        let wire =
            calendar_wire::import_payload(line, &self.identity).map_err(|_| Error::Invalid)?;
        let fields = calendar_wire::validate(line, &self.identity)
            .map_err(|_| Error::Invalid)?
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        self.rpc(
            "Update",
            0,
            false,
            &[
                ("ap_name", "cm"),
                ("subitem", "import"),
                ("__tag", "import_ready"),
                ("language", "tw"),
                ("import_data", &wire),
            ],
        )
        .await?;
        let rows = self.visible_calendar_rows(&fields[1], &fields[1]).await?;
        let id = calendar_wire::committed_id(&rows, &fields, &self.identity)
            .map_err(|_| Error::Invalid)?;
        let detail = self.visible_detail_rows(&id).await?;
        calendar_wire::verify_detail(&detail, &fields, &self.identity, &id, "", None)
            .map_err(|_| Error::Invalid)?;
        Ok((id, detail))
    }
    pub async fn calendar(&self, start: &str, end: &str) -> Result<Value> {
        let (a, b) = parse::window(start, end, 92)?;
        self.verify().await?;
        let data = self
            .rpc(
                "List",
                0,
                false,
                &[
                    ("ap_name", "cm"),
                    ("start_date", start),
                    ("end_date", end),
                    ("__tag", "event_list"),
                ],
            )
            .await?;
        let items = parse::occurrences(&data, a, b)?;
        self.verify().await?;
        Ok(items)
    }
    pub async fn calendar_detail(&self, id: &str) -> Result<Value> {
        if !EVENT_ID.is_match(id) {
            return Err(Error::Invalid);
        }
        self.verify().await?;
        let data = self
            .rpc(
                "Detail",
                0,
                true,
                &[("ap_name", "cm"), ("event_id", id), ("__tag", "viewdtl")],
            )
            .await?;
        let item = parse::calendar_detail(&data, id)?;
        self.verify().await?;
        Ok(item)
    }
    /// Re-fetch the owned document/event and compare the attachment URL and filename before reading it.
    pub async fn document_attachment(
        &self,
        id: &str,
        folder: &str,
        name: &str,
        url: &str,
        max: usize,
    ) -> Result<Vec<u8>> {
        let details = self.document_detail(id, folder).await?;
        self.attachment(&details, name, url, max).await
    }
    pub async fn calendar_attachment(
        &self,
        id: &str,
        name: &str,
        url: &str,
        max: usize,
    ) -> Result<Vec<u8>> {
        let details = self.calendar_detail(id).await?;
        self.attachment(&details, name, url, max).await
    }
    async fn attachment(
        &self,
        details: &Value,
        name: &str,
        url: &str,
        max: usize,
    ) -> Result<Vec<u8>> {
        if !details["attachments"]
            .as_array()
            .ok_or(Error::Invalid)?
            .iter()
            .any(|v| v["name"] == name && v["url"] == url)
        {
            return Err(Error::Binding);
        }
        self.download(url, name, max.min(30 * 1024 * 1024)).await
    }
    async fn download(&self, url: &str, name: &str, max: usize) -> Result<Vec<u8>> {
        let current = self.url(url)?;
        if !current.path().starts_with("/fo/") && !current.path().starts_with("/fo1/") {
            return Err(Error::Invalid);
        }
        let suffix = Path::new(name)
            .extension()
            .and_then(|v| v.to_str())
            .ok_or(Error::Invalid)?
            .to_ascii_lowercase();
        self.verify().await?;
        let bytes = self
            .get(&url.replace("fo1/v", "fo1/d"), max)
            .await?;
        let ok = match suffix.as_str() {
            "pdf" => bytes.starts_with(b"%PDF-"),
            "doc" => {
                bytes.starts_with(&[0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1])
                    || bytes.starts_with(b"{\\rtf")
            }
            "docx" | "odt" => parse::office(&suffix, Cursor::new(&bytes))?,
            _ => false,
        };
        if !ok {
            return Err(Error::Invalid);
        }
        self.verify().await?;
        Ok(bytes)
    }
}
#[cfg(test)]
mod tests;

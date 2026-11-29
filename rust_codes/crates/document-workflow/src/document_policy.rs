//! Opt-in valves for an external WebUI which has no document Function script.
//! Model ACLs and the authenticated browser session remain mandatory at the caller.
use crate::Result;
use crate::group_analysis::Settings;
use serde::Deserializer as _;
use serde::de::{Error as _, MapAccess, Visitor};
use serde_json::{Map, Value};
use std::{
    ffi::CString,
    fmt,
    fs::File,
    io::Read,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Component, Path},
};

const ALLOWED: &[&str] = &[
    "instruction_planning_enabled",
    "instruction_plan_timeout_seconds",
    "instruction_plan_max_input_characters",
    "instruction_plan_max_output_tokens",
    "instruction_plan_model",
    "cloud_ocr_text_model",
    "cloud_ocr_text_reasoning_effort",
    "cloud_ocr_text_max_output_tokens",
    "cloud_ocr_text_timeout_seconds",
    "cloud_ocr_text_max_input_characters",
    "eip_source_window_characters",
    "eip_large_sources",
    "cloud_max_events",
    "calendar_default_private",
    "calendar_default_priority",
    "calendar_default_completed",
    "document_analysis_cache_enabled",
    "paddleocr_vl_base_url",
    "paddleocr_vl_timeout_seconds",
    "paddleocr_vl_max_new_tokens",
    "max_pdf_size_mb",
    "max_pdf_pages",
    "max_ocr_pages",
    "ocr_chunk_pages",
    "max_batch_pdf_total_size_mb",
    "max_batch_pdf_total_pages",
    "max_batch_pdf_count",
    "max_image_count",
    "max_image_total_size_mb",
    "max_image_pixels_per_image",
    "max_image_total_pixels",
    "calendar_ai_preparation_reminders",
];
fn invalid() -> Box<dyn std::error::Error + Send + Sync> {
    crate::invalid("原生公文處理器的系統設定無效。")
}
pub fn read(path: &Path) -> Result<Value> {
    if !path.is_absolute() {
        return Err(invalid());
    }
    let mut file = File::open("/").map_err(|_| invalid())?;
    let uid = unsafe { libc::geteuid() };
    let mut parts = path.components().skip(1).peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(part) = part else {
            return Err(invalid());
        };
        let name = CString::new(part.as_bytes()).map_err(|_| invalid())?;
        let dir = parts.peek().is_some();
        let flags = libc::O_RDONLY
            | libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | libc::O_NONBLOCK
            | if dir { libc::O_DIRECTORY } else { 0 };
        // The parent descriptor stays open across this call. A renamed ancestor
        // or substituted symlink cannot redirect a later path component.
        let fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(invalid());
        }
        file = unsafe { File::from_raw_fd(fd) };
        let meta = file.metadata().map_err(|_| invalid())?;
        let sticky_root_dir = dir && meta.uid() == 0 && meta.mode() & libc::S_ISVTX != 0;
        if (meta.uid() != 0 && meta.uid() != uid)
            || (meta.mode() & 0o022 != 0 && !sticky_root_dir)
            || !dir && !meta.is_file()
        {
            return Err(invalid());
        }
    }
    let mut bytes = Vec::new();
    file.take(16385)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() > 16384 {
        return Err(invalid());
    }
    struct Fields;
    impl<'de> Visitor<'de> for Fields {
        type Value = Value;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("official document valves")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<Value, M::Error> {
            let mut fields = Map::new();
            while let Some((k, v)) = map.next_entry::<String, Value>()? {
                if !ALLOWED.contains(&k.as_str()) || fields.insert(k, v).is_some() {
                    return Err(M::Error::custom("unknown or duplicate field"));
                }
            }
            Ok(Value::Object(fields))
        }
    }
    let mut parser = serde_json::Deserializer::from_slice(&bytes);
    let valves = parser.deserialize_map(Fields).map_err(|_| invalid())?;
    parser.end().map_err(|_| invalid())?;
    Settings::from_valves(&valves).map_err(|_| invalid())?;
    crate::instruction_plan::Settings::from_valves(&valves).map_err(|_| invalid())?;
    Ok(valves)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{self, Permissions},
        os::unix::fs::{PermissionsExt, symlink},
    };
    #[test]
    fn operator_file_is_pinned_and_only_canonical_valves_are_accepted() {
        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), Permissions::from_mode(0o700)).unwrap();
        let dir = root.path().join("config");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("valves.json");
        fs::write(
            &path,
            r#"{"cloud_ocr_text_model":"gemini-3.8-flash","max_pdf_pages":2}"#,
        )
        .unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        assert_eq!(read(&path).unwrap()["max_pdf_pages"], 2);
        fs::set_permissions(&path, Permissions::from_mode(0o666)).unwrap();
        assert!(read(&path).is_err());
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        symlink(&path, root.path().join("alias")).unwrap();
        symlink(&dir, root.path().join("alias-dir")).unwrap();
        assert!(read(&root.path().join("alias")).is_err());
        assert!(read(&root.path().join("alias-dir/valves.json")).is_err());
        for bad in [
            r#"{"model_api_key":"secret"}"#,
            r#"{"paddleocr_vl_base_url":"https://external.example"}"#,
            r#"{"max_pdf_pages":2,"max_pdf_pages":3}"#,
            r#"{"cloud_ocr_text_model":"unapproved"}"#,
            r#"{"document_analysis_cache_enabled":false}"#,
            r#"{}{}"#,
        ] {
            fs::write(&path, bad).unwrap();
            assert!(read(&path).is_err(), "{bad}");
        }
        fs::write(&path, "{}").unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o777)).unwrap();
        assert!(read(&path).is_err());
    }
}

/// Snapshot the installed policy and authorise every model in its WebUI model chain.
#[derive(Clone, Debug, PartialEq)]
pub struct UploadPolicy {
    pub subject: String,
    pub valves: Value,
    pub revision: String,
    legacy_revisions: Vec<String>,
}
impl UploadPolicy {
    pub fn accepts_revision(&self, revision: &str) -> bool {
        self.revision == revision || self.legacy_revisions.iter().any(|s| s == revision)
    }

    pub async fn load(db: &sqlx::PgPool, owner: &str) -> Result<Self> {
        use sha2::{Digest, Sha256};
        use sqlx::Row;
        const MODEL: &str = "official_document_processor";
        let denied = || crate::invalid("目前帳號未獲准使用此公文處理器。");
        let row = sqlx::query(
            r#"SELECT u.oauth::jsonb#>>'{oidc,sub}' AS subject,
            f.id, f.type, f.content, f.is_active, f.valves::jsonb AS valves
            FROM "user" u LEFT JOIN function f ON f.id=$2
            WHERE u.id=$1 AND u.role IN ('user','admin')
              AND jsonb_typeof(u.oauth::jsonb#>'{oidc,sub}')='string'
              AND NOT EXISTS(SELECT 1 FROM "user" x WHERE x.id<>u.id
                AND x.oauth::jsonb#>>'{oidc,sub}'=u.oauth::jsonb#>>'{oidc,sub}') "#,
        )
        .bind(owner)
        .bind(MODEL)
        .fetch_optional(db)
        .await?
        .ok_or_else(denied)?;
        let subject: String = row.try_get("subject")?;
        if subject.is_empty() || subject.trim() != subject || subject.chars().count() > 255 {
            return Err(denied());
        }
        let mut seen = std::collections::HashSet::new();
        let mut model = Some(MODEL.to_owned());
        while let Some(id) = model.filter(|s| !s.is_empty()) {
            if seen.len() == 64 || !seen.insert(id.clone()) {
                return Err(denied());
            }
            match sqlx::query_as::<_, (bool, Option<String>)>(webui_identity::MODEL_READ)
                .bind(owner)
                .bind(id)
                .bind(true)
                .fetch_optional(db)
                .await?
            {
                Some((true, base)) => model = base,
                _ => return Err(denied()),
            }
        }
        let mut legacy_revisions = Vec::new();
        let (raw, source) = if row.try_get::<Option<String>, _>("id")?.is_some() {
            let content: String = row.try_get("content")?;
            let hash = format!("{:x}", Sha256::digest(content.as_bytes()));
            if !row.try_get::<bool, _>("is_active")?
                || row.try_get::<String, _>("type")? != "pipe"
                || !matches!(
                    hash.as_str(),
                    "91171c3eb039478794089b727cc3a668a26b7393ebaec313cb1a455030c4e652"
                        | "dc8cb879bc31323dbe4b1b6cb9ed7d54bdb1392b1024eb9d2e3e01db7afc9740"
                        | "1f7924959f6af622d4b258e02a54e2af96dda82fc494f31809cfaabd47760088"
                )
            {
                return Err(denied());
            }
            // Reviewed implementation trees of the checkout and installed production release.
            for implementation in [
                "a052c1ab1224aff0f7b4f4aac1f4acac4e3da729ad5683130f7aa53f6e6ca2d1",
                "93acd6a46e4adbb66e85f897c194ee416d419cfb30f4931f7cd42bf022abf0e8",
            ] {
                legacy_revisions.push(format!(
                    "{:x}",
                    Sha256::digest(format!("{content}\0{implementation}").as_bytes())
                ));
            }
            (
                row.try_get::<Option<Value>, _>("valves")?
                    .unwrap_or_else(|| serde_json::json!({})),
                hash,
            )
        } else {
            if !webui_identity::administrator_owns_model(db, MODEL).await? {
                return Err(denied());
            }
            let path = std::env::var_os("RUST_EIP_DOCUMENT_VALVES_FILE").ok_or_else(denied)?;
            (read(Path::new(&path))?, "standalone".to_string())
        };
        let mut valves: Value = serde_json::from_str(include_str!("upload_valve_defaults.json"))?;
        valves
            .as_object_mut()
            .unwrap()
            .extend(raw.as_object().ok_or_else(denied)?.clone());
        Settings::from_valves(&valves)?;
        let revision = format!(
            "{:x}",
            Sha256::digest(format!("rust-webui-upload-v1\0{source}\0{valves}"))
        );
        Ok(Self {
            subject,
            valves,
            revision,
            legacy_revisions,
        })
    }
}

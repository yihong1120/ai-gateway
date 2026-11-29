//! Resource bindings frozen into queued jobs.
use crate::source_snapshots::Error;
use reqwest::Url;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use serde_json::Value;
use std::{
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
};
type Api<T> = Result<T, Error>;
const DB: Error = Error(503, "無法讀取 NAS 金鑰。");
pub fn billing_ready(base: &str, key: &str) -> bool {
    if key.trim().is_empty() || key.contains(';') || base.contains(';') {
        return false;
    }
    Url::parse(base).is_ok_and(|u| {
        u.host().is_some()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
            && (u.scheme() == "https"
                || (u.scheme() == "http"
                    && matches!(u.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))))
    })
}
pub fn nas_check(
    path: &std::path::Path,
    endpoint: &str,
    owner: &str,
    id: &str,
    encrypted: Vec<u8>,
) -> Api<()> {
    let mut encrypted = zeroize::Zeroizing::new(encrypted);
    let failed = || Error(409, "NAS 綁定已解除、變更或失效；請重新綁定並另開工作。");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| DB)?;
    let md = file.metadata().map_err(|_| DB)?;
    if !md.is_file() || md.permissions().mode() & 0o077 != 0 {
        return Err(DB);
    }
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    file.take(33).read_to_end(&mut bytes).map_err(|_| DB)?;
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &bytes).map_err(|_| DB)?);
    let nonce = Nonce::try_assume_unique_for_key(encrypted.get(..12).ok_or_else(failed)?)
        .map_err(|_| failed())?;
    let plain = key
        .open_in_place(
            nonce,
            Aad::from(format!("{owner}:{id}").as_bytes()),
            &mut encrypted[12..],
        )
        .map_err(|_| failed())?;
    let data: Value = serde_json::from_slice(plain).map_err(|_| failed())?;
    if data["url"].as_str() != Some(endpoint.trim_end_matches('/')) || endpoint.is_empty() {
        return Err(Error(409, "NAS 端點已變更，請重新綁定。"));
    }
    Ok(())
}
pub fn revisions(p: &Value) -> Vec<String> {
    let mut list: Vec<String> = p["nas_binding_revisions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if list.is_empty() {
        list.extend(p["nas_binding_revision"].as_str().map(str::to_owned));
    }
    list.sort();
    list
}

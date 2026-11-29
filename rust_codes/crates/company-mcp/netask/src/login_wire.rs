//! Fixed Netask login form and response checks, also used with the WebUI host's
//! existing per-owner cookie jar.
use super::{Error, Result};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

static TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"name=["']_token["'][^>]*value=["']([^"']+)"#).unwrap());
static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"u([0-9]+),").unwrap());
static UPLOAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"localStorage\.setItem\(\s*['"]token['"]\s*,\s*JSON\.stringify\(\s*['"]([^'"]+)"#)
        .unwrap()
});

fn valid_upload_token(token: &str) -> Option<&str> {
    let value = token.trim_end_matches('=');
    (!value.is_empty()
        && token.len() <= 16_384
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b)))
    .then_some(token)
}

/// Netask may send a bare token or the HTTP Bearer scheme on an authenticated response.
pub(super) fn response_upload_token(header: &str) -> Option<&str> {
    let trimmed = header.trim_matches([' ', '\t']);
    let token = if let Some((scheme, value)) = trimmed.split_once([' ', '\t']) {
        if !scheme.eq_ignore_ascii_case("Bearer") {
            return None;
        }
        value.trim_start_matches([' ', '\t'])
    } else {
        if trimmed.eq_ignore_ascii_case("Bearer") {
            return None;
        }
        trimmed
    };
    valid_upload_token(token)
}

pub(super) fn upload_token(page: &[u8]) -> Option<String> {
    UPLOAD
        .captures(&String::from_utf8_lossy(page))
        .and_then(|m| m.get(1))
        .and_then(|m| valid_upload_token(m.as_str()).map(str::to_owned))
}

pub(super) fn csrf(page: &[u8]) -> Result<String> {
    let page = std::str::from_utf8(page).map_err(|_| Error::Authentication)?;
    let value = TOKEN.captures(page).ok_or(Error::Authentication)?;
    Ok(html_escape::decode_html_entities(&value[1]).into_owned())
}
pub(super) fn login_form<'a>(account: &'a str, password: &'a str) -> [(&'static str, &'a str); 4] {
    [
        ("login_name", account),
        ("login_passwd", password),
        ("GroupName", "imageol"),
        ("ProjName", "WEBOFFICE3"),
    ]
}
pub(super) fn identity(result: &Value) -> Result<(&str, &str)> {
    let session = result[2][1]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 4096
                && s.is_ascii()
                && !s.bytes().any(|c| c <= 32 || matches!(c, b';' | b'\x7f'))
        })
        .ok_or(Error::Authentication)?;
    let user = ID
        .captures(session)
        .and_then(|m| m.get(1))
        .ok_or(Error::Authentication)?
        .as_str();
    Ok((session, user))
}
pub(super) fn landing_form<'a>(csrf: &'a str, session: &'a str) -> [(&'static str, &'a str); 4] {
    [
        ("_token", csrf),
        ("ustr", session),
        ("lang", "tw"),
        ("sms_open", ""),
    ]
}

#[cfg(feature = "python")]
mod python {
    use super::*;
    use pyo3::{exceptions::PyValueError, prelude::*};
    use std::collections::HashMap;
    fn err(_: Error) -> PyErr {
        PyValueError::new_err("EIP 登入或工作階段無法確認。")
    }
    #[pyfunction]
    fn csrf_token(page: &[u8]) -> PyResult<String> {
        csrf(page).map_err(err)
    }
    #[pyfunction]
    fn login_request(account: &str, password: &str) -> HashMap<String, String> {
        let mut form: HashMap<_, _> = login_form(account, password)
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        for (k, v) in [
            ("__rpcname", "Office3Login"),
            ("__style", "html"),
            ("charset", "utf8"),
            ("u_str", ""),
        ] {
            form.insert(k.into(), v.into());
        }
        form
    }
    #[pyfunction]
    fn landing_request(
        page: &[u8],
        csrf: &str,
    ) -> PyResult<(String, String, HashMap<String, String>)> {
        let text = std::str::from_utf8(page).map_err(|_| err(Error::Authentication))?;
        let parsed = crate::parse::rpc(text, 1, false).map_err(err)?;
        let (session, owner) = identity(&parsed).map_err(err)?;
        Ok((
            session.to_owned(),
            owner.to_owned(),
            landing_form(csrf, session)
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        ))
    }
    #[pyfunction]
    fn upload_session(page: &[u8]) -> Option<String> {
        upload_token(page)
    }
    pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
        module.add_function(wrap_pyfunction!(csrf_token, module)?)?;
        module.add_function(wrap_pyfunction!(login_request, module)?)?;
        module.add_function(wrap_pyfunction!(landing_request, module)?)?;
        module.add_function(wrap_pyfunction!(upload_session, module)?)
    }
}
#[cfg(feature = "python")]
pub(super) fn register(module: &pyo3::Bound<'_, pyo3::types::PyModule>) -> pyo3::PyResult<()> {
    python::register(module)
}

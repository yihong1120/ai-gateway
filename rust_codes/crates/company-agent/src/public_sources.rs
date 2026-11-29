//! Display only URLs suitable for public source attribution.
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC};
use reqwest::Url;
use std::net::Ipv4Addr;
pub const URI: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b':')
    .remove(b'/')
    .remove(b'?')
    .remove(b'=')
    .remove(b'&')
    .remove(b'%')
    .remove(b'#')
    .remove(b'@')
    .remove(b'+');
pub fn public_host(raw: &str) -> Option<String> {
    if raw.len() > 8192
        || raw.chars().count() > 2048
        || raw
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    let host = url.host_str()?.trim_end_matches('.');
    let authority = raw.split_once("://")?.1.split(['/', '?', '#']).next()?;
    if !matches!(url.scheme(), "https" | "http")
        || authority.contains('@')
        || !matches!(url.port(), None | Some(80 | 443))
        || !host.contains('.')
        || [
            ".local",
            ".localhost",
            ".internal",
            ".lan",
            ".home",
            ".test",
            ".invalid",
        ]
        .iter()
        .any(|s| host.ends_with(s))
    {
        return None;
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        let [a, b, c, _] = ip.octets();
        if a == 0
            || a >= 224
            || ip.is_private()
            || ip.is_link_local()
            || ip.is_loopback()
            || ip.is_documentation()
            || a == 100 && (64..128).contains(&b)
            || a == 198 && matches!(b, 18 | 19)
            || a == 192 && b == 0 && c == 0 && !matches!(ip.octets()[3], 9 | 10)
            || a == 192 && b == 88 && c == 99
        {
            return None;
        }
    }
    if url.query_pairs().any(|(key, _)| {
        [
            "token",
            "password",
            "secret",
            "signature",
            "api_key",
            "apikey",
            "credential",
        ]
        .iter()
        .any(|s| key.to_ascii_lowercase().contains(s))
    }) {
        return None;
    }
    Some(host.to_owned())
}

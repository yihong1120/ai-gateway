use super::{
    document::{content_match, read_data, spreadsheet, supports},
    Error,
};
use crate::synology::{binding::Credentials, relative, Session};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
mod presentation;
pub use presentation::{PresentationCache, PresentationProgress};
const BINDING: Error = Error::Denied(
    "binding_changed",
    "NAS 綁定已解除、變更或失效，請建立新工作。",
);
const PATH: Error = Error::Denied("resource_unavailable", "NAS 位置或檔案資訊無法核對。");
const REMOTE: Error = Error::Denied(
    "resource_unavailable",
    "NAS 拒絕操作、連線中斷或清單不完整。",
);
const TOO_LARGE: Error = Error::Denied("result_too_large", "NAS 回應超過大小上限。");

impl From<crate::synology::Error> for Error {
    fn from(error: crate::synology::Error) -> Self {
        use crate::synology::Error as Nas;
        match error {
            Nas::Config => Error::Unavailable,
            Nas::Remote | Nas::Login => REMOTE,
            Nas::Path => PATH,
            Nas::TooLarge => TOO_LARGE,
            Nas::Binding => BINDING,
        }
    }
}
fn mounted(row: &Value) -> bool {
    !matches!(
        &row["additional"]["mount_point_type"],
        Value::Null | Value::Bool(false)
    ) && row["additional"]["mount_point_type"] != ""
}
fn contained(real: &Value, base: &str) -> bool {
    real.as_str().is_some_and(|p| {
        p.starts_with(&format!("{base}/")) && !p.split('/').any(|x| matches!(x, "." | ".."))
    })
}
fn root_name(rev: &str, share: &str) -> String {
    format!(
        "nas_{}_{}",
        &rev[..8],
        &format!("{:x}", Sha256::digest(share))[..16]
    )
}

async fn list_rows(
    session: &Session,
    share: &str,
    base: &str,
    args: &Value,
) -> Result<Value, Error> {
    let path = args["path"].as_str().unwrap_or("");
    if !path.is_empty() {
        relative(path)?;
        if path.split('/').any(|p| p.starts_with(['@', '#'])) {
            return Err(PATH);
        }
    }
    let full = if path.is_empty() {
        share.into()
    } else {
        format!("{share}/{path}")
    };
    let parent = session.info(&full).await?;
    let r = &parent["additional"]["real_path"];
    if parent["isdir"] != true
        || mounted(&parent)
        || if path.is_empty() {
            r != base
        } else {
            !contained(r, base)
        }
    {
        return Err(PATH);
    }
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let limit = args["limit"].as_u64().unwrap_or(50) as usize;
    let page = session.listing(&full, offset, limit).await?;
    let rows = page["files"]
        .as_array()
        .filter(|r| r.len() <= limit)
        .ok_or(REMOTE)?;
    let mut entries = vec![];
    for r in rows {
        let n = r["name"].as_str().ok_or(PATH)?;
        relative(n)?;
        if !n.contains('/')
            && !n.starts_with(['@', '#'])
            && r["path"] == format!("{full}/{n}")
            && !mounted(r)
            && contained(&r["additional"]["real_path"], base)
        {
            entries.push(json!({"name":n,"path":if path.is_empty(){n.to_owned()}else{format!("{path}/{n}")},"is_directory":r["isdir"]==true}));
        }
    }
    let end = offset + rows.len();
    let more = page["total"]
        .as_u64()
        .map_or(rows.len() == limit, |total| (end as u64) < total);
    Ok(
        json!({"entries":entries,"next_offset":if more && !rows.is_empty(){Some(end)}else{None},"filtered":entries.len()!=rows.len()}),
    )
}
async fn scan(session: &Session, share: &str, base: &str, args: &Value) -> Result<Value, Error> {
    let mut pending = VecDeque::from([(String::new(), 0usize)]);
    let mut found = vec![];
    let mut visited = 0usize;
    let mut calls = 0usize;
    let until = Instant::now() + Duration::from_secs(30);
    let mut incomplete = false;
    'directories: while let Some((prefix, depth)) = pending.pop_front() {
        let mut offset = 0;
        let full = if prefix.is_empty() {
            share.to_owned()
        } else {
            format!("{share}/{prefix}")
        };
        loop {
            if visited >= 300 || calls >= 20 || Instant::now() >= until {
                incomplete = true;
                break 'directories;
            }
            let limit = 100.min(300 - visited);
            let page = session.listing(&full, offset, limit).await?;
            calls += 1;
            let rows = page["files"]
                .as_array()
                .filter(|r| r.len() <= limit)
                .ok_or(REMOTE)?;
            for r in rows {
                visited += 1;
                let name = r["name"].as_str().ok_or(PATH)?;
                relative(name)?;
                if name.contains('/')
                    || name.starts_with(['@', '#'])
                    || r["path"] != format!("{full}/{name}")
                {
                    continue;
                }
                if mounted(r) || !contained(&r["additional"]["real_path"], base) {
                    incomplete = true;
                    continue;
                }
                let path = if prefix.is_empty() {
                    name.to_owned()
                } else {
                    format!("{prefix}/{name}")
                };
                if r["isdir"] == true {
                    if depth < 8 {
                        pending.push_back((path, depth + 1))
                    } else {
                        incomplete = true
                    }
                } else {
                    found.push((
                        path,
                        r["additional"]["size"].clone(),
                        r["additional"]["time"]["mtime"]
                            .as_i64()
                            .unwrap_or(0)
                            .checked_mul(1_000_000_000)
                            .ok_or(REMOTE)?,
                    ));
                }
            }
            offset += rows.len();
            if offset as u64 >= page["total"].as_u64().unwrap_or(0) {
                break;
            }
            if rows.is_empty() {
                incomplete = true;
                break;
            }
        }
    }
    use unicode_casefold::UnicodeCaseFold;
    found.sort_by(|a, b| a.0.cmp(&b.0));
    let query = args["query"]
        .as_str()
        .ok_or(PATH)?
        .case_fold()
        .collect::<String>();
    let limit = args["limit"].as_u64().unwrap_or(10) as usize;
    let mut results = vec![];
    let mut skipped = 0;
    let mut examined = 0;
    for (path, bytes, mtime) in found {
        if results.len() >= limit {
            incomplete = true;
            break;
        }
        if args["mode"] == "content" {
            let request = json!({"root":args["root"],"path":path,"start":0,"limit":50});
            if !supports(&request) {
                skipped += 1;
                continue;
            }
            if examined >= 12 || Instant::now() >= until {
                incomplete = true;
                break;
            }
            examined += 1;
            let data = verified_bytes(session, share, base, &path).await?;
            let (location, partial) = content_match(&request, &path, &data, &query).await?;
            incomplete |= partial;
            if let Some(location) = location {
                results
                    .push(json!({"path":path,"bytes":bytes,"mtime_ns":mtime,"location":location}));
            }
        } else if path
            .as_str()
            .case_fold()
            .collect::<String>()
            .contains(&query)
        {
            results.push(json!({"path":path,"bytes":bytes,"mtime_ns":mtime}))
        }
    }
    Ok(
        json!({"root":args["root"],"matches":results,"incomplete":incomplete || skipped>0,"skipped":skipped,"search_type":"literal","notice":"字面搜尋，不代表已比對所有語意或找到最新核定版本。可換查詢詞或指定 read_file。"}),
    )
}

async fn read_text(
    session: &Session,
    share: &str,
    base: &str,
    args: &Value,
) -> Result<Value, Error> {
    if !supports(args) {
        return Err(Error::Denied(
            "invalid_arguments",
            "此格式尚未支援一般文件閱讀。",
        ));
    }
    let path = args["path"].as_str().ok_or(PATH)?;
    let bytes = verified_bytes(session, share, base, path).await?;
    read_data(args, path, &bytes).await
}
pub async fn perform(
    session: &Session,
    rev: &str,
    cred: &Credentials,
    tool: &str,
    args: &Value,
) -> Result<Value, Error> {
    session
        .api("SYNO.FileStation.Info", "get", "2", &[])
        .await?;
    let shares = session.shares().await?;
    if tool == "nas_roots" {
        return Ok(json!(shares.into_iter().map(|p|json!({"name":root_name(rev,&p),"label":&p[1..],"can_publish":false,"source":"NAS","connection":cred.label()})).collect::<Vec<_>>()));
    }
    let (share, base) =
        verified_share(session, rev, shares, args["root"].as_str().ok_or(PATH)?).await?;
    let real = base.as_str();
    match tool {
        "read_spreadsheet" => {
            let path = args["path"].as_str().ok_or(PATH)?;
            let data = verified_bytes(session, &share, real, path).await?;
            spreadsheet(args, path, &data).await
        }
        "nas_read" => read_text(session, &share, real, args).await,
        "nas_list" => list_rows(session, &share, real, args).await,
        "nas_search" => scan(session, &share, real, args).await,
        _ => Err(PATH),
    }
}
pub async fn verified_bytes(
    session: &Session,
    share: &str,
    base: &str,
    path: &str,
) -> Result<Vec<u8>, Error> {
    let (full, before) = file_info(session, share, base, path).await?;
    let size = before["size"]
        .as_u64()
        .filter(|n| *n <= 20_000_000)
        .ok_or(TOO_LARGE)? as usize;
    let bytes = session.download(&full, size).await?;
    if bytes.len() != size {
        return Err(PATH);
    }
    verify_file(session, &full, &before).await?;
    Ok(bytes)
}

async fn file_info(
    session: &Session,
    share: &str,
    base: &str,
    path: &str,
) -> Result<(String, Value), Error> {
    relative(path)?;
    if path.split('/').any(|p| p.starts_with(['@', '#'])) {
        return Err(PATH);
    }
    let full = format!("{share}/{path}");
    let info = session.info(&full).await?;
    let extra = &info["additional"];
    if info["isdir"] != false
        || mounted(&info)
        || !contained(&extra["real_path"], base)
        || !extra["size"].is_u64()
    {
        return Err(PATH);
    }
    Ok((full, extra.clone()))
}

fn same_version(before: &Value, after: &Value) -> bool {
    before["size"] == after["size"]
        && before["real_path"] == after["real_path"]
        && before["time"]["mtime"] == after["time"]["mtime"]
        && before["time"]["ctime"] == after["time"]["ctime"]
}

async fn verify_file(session: &Session, full: &str, before: &Value) -> Result<(), Error> {
    let after = session.info(full).await?;
    let actual = &after["additional"];
    if after["isdir"] != false || mounted(&after) || !same_version(before, actual) {
        return Err(PATH);
    }
    Ok(())
}
async fn verified_share(
    session: &Session,
    rev: &str,
    shares: Vec<String>,
    root: &str,
) -> Result<(String, String), Error> {
    let share = shares
        .into_iter()
        .find(|p| root_name(rev, p) == root)
        .ok_or(PATH)?;
    let info = session.info(&share).await?;
    let real = info["additional"]["real_path"]
        .as_str()
        .filter(|r| r.starts_with('/') && !r.split('/').any(|x| matches!(x, "." | "..")))
        .ok_or(PATH)?
        .trim_end_matches('/');
    if info["isdir"] != true || mounted(&info) || real.is_empty() {
        return Err(PATH);
    }
    Ok((share, real.to_owned()))
}
pub async fn read_bytes(
    session: &Session,
    rev: &str,
    root: &str,
    path: &str,
) -> Result<Vec<u8>, Error> {
    session
        .api("SYNO.FileStation.Info", "get", "2", &[])
        .await?;
    let (share, base) = verified_share(session, rev, session.shares().await?, root).await?;
    verified_bytes(session, &share, &base, path).await
}

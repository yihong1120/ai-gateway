//! Reconcile read-only CM_Import rows with the source CSV before preparing a write.
use crate::calendar_wire;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
type Check<T> = Result<T, &'static str>;
fn field<'a>(row: &'a Value, key: &str) -> Check<&'a str> {
    row[key].as_str().ok_or("CSV 欄位無效。")
}
pub fn candidates(
    row: &Value,
    mut staged: Vec<String>,
    user: &str,
    clocks: (&str, &str),
    previous: Option<(&str, &str)>,
) -> Check<(String, Option<String>)> {
    if staged.len() != 29
        || [("Subject", 0), ("Start Date", 1), ("End Date", 3)]
            .iter()
            .any(|(k, i)| row[*k] != staged[*i])
    {
        return Err("EIP 解析主旨或日期與 CSV 不符，已停止匯入。");
    }
    let expected = field(row, "Description")?.replace("\r\n", "\n");
    let actual = staged[19].replace("%0D%0A", "\n").replace("\r\n", "\n");
    if staged[5] != field(row, "All day event")?
        || actual != expected && actual != expected.to_ascii_uppercase()
    {
        return Err("EIP 解析全天設定或說明與 CSV 不符，已停止匯入。");
    }
    if actual != expected {
        staged[19] = expected.replace('\n', "\r\n")
    }
    if staged[5] == "假" {
        let start = calendar_wire::minutes(&staged[2], false)?;
        let end = calendar_wire::minutes(&staged[4], true)?;
        if start != calendar_wire::minutes(clocks.0, false)?
            || end != calendar_wire::minutes(clocks.1, true)?
        {
            return Err("EIP 解析時間與 CSV 不符，已停止匯入。");
        }
        if staged[1] == staged[3] && end.parse::<u16>().ok() < start.parse::<u16>().ok() {
            return Err("行程結束時間早於開始時間，請先修正 CSV。");
        }
    }
    for (key, i) in [
        ("Categories", 21),
        ("Priority", 20),
        ("Custom Field1", 23),
        ("Custom Field2", 24),
        ("Custom Field3", 25),
        ("Custom Field4", 26),
        ("Custom Field5", 27),
    ] {
        if field(row, key)? != staged[i] {
            return Err("EIP 解析分類或自訂欄位與 CSV 不符，已停止匯入。");
        }
    }
    let line = calendar_wire::import_line(staged.clone(), user)?;
    let old = match previous {
        None => None,
        Some((a, b)) => {
            let source = &row["_source_interval"];
            staged[1] = field(source, "Start Date")?.into();
            staged[3] = field(source, "End Date")?.into();
            staged[19] = field(source, "Description")?
                .replace("\r\n", "\n")
                .replace('\n', "\r\n");
            staged[2] = a.into();
            staged[4] = b.into();
            Some(calendar_wire::import_line(staged, user)?)
        }
    };
    Ok((line, old))
}
pub fn alias_versions(line: &str) -> Check<Vec<String>> {
    let mut parts: Vec<String> = line.split(',').map(str::to_owned).collect();
    if parts.len() < 22 {
        return Err("匯入序列不完整。");
    }
    for i in [0, 13, 18, 19, 21] {
        parts[i] = parts[i].replace("%2B", "+")
    }
    let old = parts.join(",");
    let mut versions = vec![line.to_owned(), format!("{line}\n")];
    if old != line {
        versions.push(old.clone());
        versions.push(format!("{old}\n"));
    }
    Ok(versions)
}
pub fn keys(
    aliases: Vec<Vec<String>>,
    states: &HashMap<String, String>,
    prior: &[String],
    initial: bool,
) -> Check<Vec<(usize, String)>> {
    if prior.iter().any(|k| states.contains_key(k)) {
        return Err("既有跨日行程已有匯入紀錄，須核對原行程後才能分段；未重送或新增重複行程。");
    }
    let mut seen = HashSet::new();
    let mut picked = Vec::new();
    for (i, ids) in aliases.iter().enumerate() {
        let unknown = ids
            .iter()
            .find(|k| states.get(*k).is_some_and(|v| v == "unknown"));
        let preferred = initial
            .then(|| ids.get(1).filter(|k| states.contains_key(*k)))
            .flatten();
        let first = ids.iter().find(|k| states.contains_key(*k));
        let key = unknown
            .or(preferred)
            .or(first)
            .or_else(|| if initial { ids.first() } else { None });
        if let Some(k) = key {
            if !initial || seen.insert(k) {
                picked.push((i, k.clone()))
            }
        }
    }
    Ok(picked)
}

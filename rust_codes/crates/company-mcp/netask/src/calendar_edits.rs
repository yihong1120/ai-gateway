//! Build and verify the EIP edit used to assign a project or attach PDF files.
use crate::{calendar_wire as wire, parse::unescape};
use chrono::{Datelike, NaiveDate};
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::BTreeSet, sync::LazyLock};
use unicode_normalization::UnicodeNormalization;

type Check<T> = Result<T, &'static str>;
const PRIVATE: &str = "行程不屬於可修復的本人私人匯入資料，未變更。";
const SHAPE: &str = "僅可修復無附件與回報紀錄的私人匯入行程。";
const START: &str = "修復不得變更原行程開始日期、時間或全天設定。";
const UPLOAD: &str = "EIP 附件上傳資料不符合安全格式，未更新行程。";
const MEMBER: &str = "EIP 專案成員格式不符，未更新行程。";
static DAY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^new Date\(([0-9]{4}),\s*([0-9]+),\s*([0-9]+),\s*0,\s*0,\s*0\)$").unwrap()
});
static HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^工程名稱\s*[:：]\s*([^\r\n]+?)\s*$").unwrap());
static PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{1,3}\s*[-－]\s*").unwrap());
static USER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Ru\d+$").unwrap());

pub fn source_project(description: &str) -> Option<String> {
    if description.chars().count() > 20_000 {
        return None;
    }
    let mut all = HEADING.captures_iter(description).filter_map(|m| {
        let s = m.get(1)?.as_str().trim();
        (!s.is_empty() && !s.chars().any(|c| c < ' ')).then(|| s.to_owned())
    });
    let first = all.next()?;
    all.next().is_none().then_some(first)
}
pub fn project_name(raw: &str) -> String {
    let normalized: String = raw
        .nfkc()
        .filter(|c| !matches!(*c, '\u{200b}' | '\u{feff}'))
        .collect();
    PREFIX
        .replace(normalized.trim(), "")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}
fn empty_row(detail: &Value) -> Check<&Vec<Value>> {
    let rows = detail.as_array().filter(|v| v.len() == 2).ok_or(SHAPE)?;
    if rows[1] != json!([0]) && rows[1] != json!(["0"]) {
        return Err(SHAPE);
    }
    rows[0].as_array().filter(|r| r.len() >= 43).ok_or(SHAPE)
}
pub struct Event<'a> {
    pub line: &'a str,
    pub owner: &'a str,
    pub id: &'a str,
    pub project: &'a str,
    pub sharing: Option<&'a [String]>,
}
impl Event<'_> {
    fn verify(&self, detail: &Value, project: &str, sharing: Option<&[String]>) -> Check<()> {
        let fields = wire::validate(self.line, self.owner)?
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        wire::verify_detail(detail, &fields, self.owner, self.id, project, sharing)?;
        Ok(())
    }
    pub fn edit(&self, detail: &Value, fresh: bool) -> Check<Value> {
        let f = wire::validate(self.line, self.owner)?;
        if !fresh {
            return Err("行程已變更，停止修復；請重新核對。");
        }
        let r = empty_row(detail)?;
        let acl = r[15].as_str().ok_or(PRIVATE)?;
        let owner_group = format!("Ru{}", self.owner);
        let matches = match self.sharing {
            Some(names) => {
                acl.split(',').collect::<BTreeSet<_>>()
                    == names.iter().map(String::as_str).collect()
            }
            None => acl.trim().is_empty() || acl.trim() == owner_group,
        };
        if !matches
            || r[0] != self.id
            || r[2] != self.owner
            || r[4] != self.project
            || r[6] != ""
            || r[7] != ""
            || r[22] != "0"
            || r[23] != "0"
            || !default_reminder(r)
            || unescape(r[8].as_str().ok_or(PRIVATE)?).map_err(|_| PRIVATE)?
                != unescape(f[0]).map_err(|_| PRIVATE)?
        {
            return Err(PRIVATE);
        }
        let date = NaiveDate::parse_from_str(f[1], "%Y-%m-%d").map_err(|_| START)?;
        let js = DAY.captures(r[9].as_str().ok_or(START)?).ok_or(START)?;
        if js[1].parse::<i32>() != Ok(date.year())
            || js[2].parse::<u32>() != Ok(date.month0())
            || js[3].parse::<u32>() != Ok(date.day())
            || r[10] != f[5]
            || f[5] == "0" && r[11] != f[2]
        {
            return Err(START);
        }
        let mut params = json!({"ap_name":"cm","__tag":"edit_event","event_id":self.id,"type":"0",
            "proj_id":self.project,"task_id":"","subject":f[0],"all_day":f[5],"dateY":f[1].split('-').next(),
            "dateM":date.month().to_string(),"dateD":date.day().to_string(),"importance":r[13],"content":f[19],
            "pub":self.sharing.map(|s|s.join(",")).unwrap_or(owner_group),"repeat_op1":"0","repeat_op2":"0","repeat_enddate":f[1],
            "status":wire::escape(&unescape(r[16].as_str().ok_or(PRIVATE)?).map_err(|_|PRIVATE)?),
            "complete":if r[17]=="" {json!("0")} else {r[17].clone()},"cword":"","isMailtoShared":"","mfrom":self.owner,"mto":"",
            "public":"0","remind_now":"0","remind_alert":"0","remind_who":"0000","update_history":"0"});
        if f[5] != "1" {
            params["start_time"] = json!(f[2]);
            params["end_time"] = json!(f[4]);
        }
        if !self.project.is_empty() {
            params["original_project_id"] = json!(self.project);
        }
        for (i, value) in r[37..42].iter().enumerate() {
            params[format!("user_def_value[{i}]")] = value.clone();
        }
        Ok(params)
    }
    pub fn assign(&self, before: &Value) -> Check<Value> {
        if self.project.is_empty()
            || !self.project.bytes().all(|b| b.is_ascii_digit())
            || self.project.bytes().all(|b| b == b'0')
        {
            return Err("EIP 專案識別碼格式不符，未更新行程。");
        }
        self.verify(before, "", None)?;
        let initial = Event {
            project: "",
            sharing: None,
            ..*self
        };
        let mut params = initial.edit(before, true)?;
        if let Some(sharing) = self.sharing {
            if sharing.is_empty() || !sharing.iter().all(|s| USER.is_match(s)) {
                return Err(MEMBER);
            }
            params["pub"] = json!(sharing.join(","));
        }
        params["proj_id"] = json!(self.project);
        Ok(params)
    }
    pub fn assigned(&self, before: &Value, after: &Value) -> Check<Value> {
        self.verify(before, "", None)?;
        let new =
            empty_row(after).map_err(|_| "EIP 專案更新後詳細資料格式不符，請人工核對；未重送。")?;
        if new[0] != self.id
            || new[2] != self.owner
            || new[4] != self.project
            || new[6] != ""
            || new[7] != ""
        {
            return Err("EIP 專案更新回讀不符，請人工核對；未重送。");
        }
        self.verify(after, self.project, self.sharing)?;
        const PROTECTED: [usize; 18] = [
            0, 2, 6, 7, 8, 9, 10, 13, 14, 16, 17, 22, 23, 37, 38, 39, 40, 41,
        ];
        const CHANGED: &str = "EIP 專案更新意外變更行程內容，請人工核對；未重送。";
        for i in PROTECTED {
            let normalize = |v: &Value| {
                unescape(v.as_str().ok_or(CHANGED)?)
                    .map(|s| s.replace("\r\n", "\n"))
                    .map_err(|_| CHANGED)
            };
            if normalize(&before[0][i])? != normalize(&new[i])? {
                return Err(CHANGED);
            }
        }
        if !default_reminder(new) {
            return Err("EIP 專案更新改變提醒設定，請人工核對；未重送。");
        }
        Ok(
            json!({"event_id":self.id,"project_id":self.project,"detail_verified":true,"sharing":self.sharing}),
        )
    }
    pub fn attached(&self, after: &Value, files: &[Value]) -> Check<Value> {
        const MISMATCH: &str = "EIP 行程附件回讀不符，請人工核對；未重送。";
        self.verify(after, self.project, self.sharing)?;
        let detail = after.as_array().ok_or(MISMATCH)?;
        let count = after[1]
            .get(0)
            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
            .ok_or(MISMATCH)? as usize;
        if !(1..=10).contains(&files.len()) || count != files.len() || detail.len() < count + 2 {
            return Err(MISMATCH);
        }
        // Netask Detail describes each attachment in one seven-field row.
        // Match the owner, file ID, name and URL together and consume each row once.
        let mut rows = detail[2..count + 2]
            .iter()
            .map(|v| v.as_array().filter(|r| r.len() == 7).ok_or(MISMATCH))
            .collect::<Check<Vec<_>>>()?;
        let mut verified = vec![];
        for file in files {
            let pos = rows
                .iter()
                .position(|r| {
                    r[0] == self.owner
                        && r[1] == file["id"]
                        && r[2] == file["filename"]
                        && r[3] == file["url"]
                })
                .ok_or(MISMATCH)?;
            rows.swap_remove(pos);
            verified.push(json!({"filename":file["filename"],"size":file["size"]}));
        }
        Ok(json!({"event_id":self.id,"files":verified,"attachment_verified":true}))
    }
    pub fn attach(&self, before: &Value, site: &str, files: &[Value]) -> Check<Value> {
        if !(1..=10).contains(&files.len()) {
            return Err("行事曆附件數量不符合限制，未更新行程。");
        }
        let mut tuples = vec![];
        for file in files {
            let id = file["id"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| file["id"].as_u64().map(|n| n.to_string()))
                .filter(|s| !s.is_empty())
                .ok_or(UPLOAD)?;
            let name = file["filename"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(UPLOAD)?;
            let url = file["url"]
                .as_str()
                .filter(|u| u.starts_with("/fo/") || u.starts_with("/fo1/"))
                .ok_or(UPLOAD)?;
            if !file["size"].as_u64().is_some_and(|n| n > 0) {
                return Err(UPLOAD);
            }
            tuples.push((id, name, url));
        }
        if site.is_empty() || !site.bytes().all(|b| b.is_ascii_digit()) {
            return Err("EIP 附件站台資料不正確，未更新行程。");
        }
        let mut params = self.edit(before, true)?;
        for (i, (id, name, url)) in tuples.iter().enumerate() {
            for (key, value) in [
                ("ownerid", self.owner),
                ("id", id),
                ("siteid", site),
                ("name", *name),
                ("url", *url),
                ("oid", "undefined"),
            ] {
                params[format!("att_{key}[{i}]")] = json!(value);
            }
        }
        params["update_history"] = json!("1");
        Ok(params)
    }
}
fn default_reminder(row: &[Value]) -> bool {
    (row[31] == "" || row[31] == "0")
        && (row[33] == "" || row[33] == "0")
        && (row[32] == "" || row[32] == "0000")
}

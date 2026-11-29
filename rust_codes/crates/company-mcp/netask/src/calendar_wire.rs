//! Encode Netask's private calendar import records and verify the returned event detail.
use chrono::NaiveDate;
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::BTreeSet, fmt::Write, sync::LazyLock};

type Check<T> = Result<T, &'static str>;
const INVALID: &str = "私人行事曆寫入序列不符，未送出。";
const TIME: &str = "EIP 時間格式無法安全轉換，請先調整 CSV（精確到分鐘）。";
const DETAIL: &str = "已送出行程，但詳細資料／時間／私人設定核對不符，請人工核對；未重送。";
static DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^new Date\(([0-9]{4}),\s*([0-9]+),\s*([0-9]+),\s*0,\s*0,\s*0\)$").unwrap()
});
static CLOCK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(上午|下午)([0-9]{2}):([0-9]{2}):00$").unwrap());
pub fn escape(text: &str) -> String {
    let mut serialized = String::new();
    for code in text.encode_utf16() {
        if code <= 127
            && ((code as u8).is_ascii_alphanumeric() || b"@*_+-./".contains(&(code as u8)))
        {
            serialized.push(code as u8 as char)
        } else if code < 256 {
            write!(serialized, "%{code:02X}").unwrap()
        } else {
            write!(serialized, "%u{code:04X}").unwrap()
        }
    }
    serialized
}
pub fn minutes(value: &str, end: bool) -> Check<String> {
    if value.is_empty() {
        return Ok(String::new());
    }
    let value = value.replace(' ', "");
    if end && value == "上午24:00:00" {
        return Ok("1440".into());
    }
    let parts = CLOCK.captures(&value).ok_or(TIME)?;
    let pm = &parts[1] == "下午";
    let hour: u16 = parts[2].parse().map_err(|_| TIME)?;
    let minute: u16 = parts[3].parse().map_err(|_| TIME)?;
    if hour > 12 || hour == 0 && !pm || minute > 59 {
        return Err(TIME);
    }
    Ok(((hour % 12 + if pm { 12 } else { 0 }) * 60 + minute).to_string())
}
fn valid_owner(user: &str) -> bool {
    !user.is_empty() && user.bytes().all(|b| b.is_ascii_digit())
}
pub fn import_line(mut values: Vec<String>, user: &str) -> Check<String> {
    if values.len() != 29 || !valid_owner(user) {
        return Err("EIP 匯入欄位格式不符，已停止匯入。");
    }
    match values[28].as_str() {
        "" | "0" => {}
        "1" => return Err("EIP 拒絕匯入：行事曆主旨超過 600 字元限制；未送出寫入。"),
        _ => return Err("EIP 檢查到不合格的行程欄位，請修正 CSV。"),
    }
    if !matches!(values[5].as_str(), "真" | "假")
        || (values[5] == "假" && (values[2].is_empty() || values[4].is_empty()))
    {
        return Err("EIP 未解析出完整行程時間，未執行寫入。");
    }
    values[19] = values[19].replace("%0D%0A", "\r\n");
    for i in [0, 13, 18, 19, 21] {
        values[i] = escape(&values[i]).replace('+', "%2B")
    }
    for i in [1, 3, 7] {
        values[i] = values[i].replace('/', "-")
    }
    for i in [2, 4, 8] {
        values[i] = minutes(&values[i], i == 4)?
    }
    for i in [5, 6] {
        values[i] = if values[i] == "真" { "1" } else { "0" }.into();
    }
    values[14] = "1".into();
    values[20] = match values[20].as_str() {
        "高" => "2",
        "普通" => "1",
        "低" | "" => "0",
        _ => "",
    }
    .into();
    if values[20].is_empty() || values.iter().any(|x| x.contains([',', '\r', '\n', '\0'])) {
        return Err("EIP 匯入序列含不支援的值，未執行寫入。");
    }
    values.extend([format!("Ru{user}"), String::new(), format!("Ru{user}")]);
    Ok(values.join(","))
}
pub fn validate<'a>(line: &'a str, user: &str) -> Check<Vec<&'a str>> {
    let f: Vec<_> = line.split(',').collect();
    let owner = format!("Ru{user}");
    if !valid_owner(user)
        || f.len() != 32
        || line.contains(['\r', '\n', '\0'])
        || f[14] != "1"
        || f[29..] != [&owner, "", &owner]
    {
        return Err(INVALID);
    }
    if f[1] != f[3] {
        return Err("EIP 行程必須先分為單日資料，未送出跨日行程。");
    }
    Ok(f)
}
pub fn verify_detail(
    detail: &Value,
    f: &[String],
    user: &str,
    id: &str,
    project: &str,
    sharing: Option<&[String]>,
) -> Check<Value> {
    let row = detail
        .get(0)
        .and_then(Value::as_array)
        .filter(|r| r.len() >= 43)
        .ok_or("已送出行程，但詳細資料格式不符，請人工核對；未重送。")?;
    if f.len() != 32 {
        return Err(INVALID);
    }
    let date = DATE
        .captures(row[9].as_str().ok_or(DETAIL)?)
        .ok_or(DETAIL)?;
    let month: u32 = date[2].parse().map_err(|_| DETAIL)?;
    let day = NaiveDate::from_ymd_opt(
        date[1].parse().map_err(|_| DETAIL)?,
        month.checked_add(1).ok_or(DETAIL)?,
        date[3].parse().map_err(|_| DETAIL)?,
    )
    .ok_or(DETAIL)?;
    let acl = row[15].as_str().ok_or(DETAIL)?;
    let owner = format!("Ru{user}");
    let share_ok = match sharing {
        None => acl.is_empty() || acl == owner,
        Some(list) => {
            acl.split(',').collect::<BTreeSet<_>>() == list.iter().map(String::as_str).collect()
        }
    };
    let unescape = |s: &str| super::parse::unescape(s).map_err(|_| DETAIL);
    if !share_ok
        || row[0] != id
        || row[2] != user
        || row[4] != project
        || row[13] != f[20]
        || day.to_string() != f[1]
        || unescape(row[8].as_str().ok_or(DETAIL)?)? != unescape(&f[0])?
        || unescape(row[14].as_str().ok_or(DETAIL)?)?.replace("\r\n", "\n")
            != unescape(&f[19])?.replace("\r\n", "\n")
        || row[10] != f[5]
        || f[5] == "0" && (row[11] != f[2] || row[12] != f[4])
    {
        return Err(DETAIL);
    }
    Ok(json!({"event_id":id,"detail_verified":true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_wire_and_time_are_exact() {
        let mut row = vec![String::new(); 29];
        row[0] = "📋 A+1".into();
        row[1] = "2026/11/27".into();
        row[3] = row[1].clone();
        row[2] = "上午 12:00:00".into();
        row[4] = "上午24:00:00".into();
        row[5] = "假".into();
        let line = import_line(row, "12").unwrap();
        let f = validate(&line, "12").unwrap();
        assert_eq!(f[0], "%uD83D%uDCCB%20A%2B1");
        assert_eq!(f[2], "0");
        assert_eq!(f[4], "1440");
        assert_eq!(f[14], "1");
        assert!(validate(&line, "13").is_err());
    }
}

/// Preserve the receipt spelling, padding midnight only on the outgoing RPC.
pub fn import_payload(line: &str, user: &str) -> Check<String> {
    let mut f = validate(line, user)?;
    if f[5] == "0" {
        for i in [2, 4] {
            if f[i] == "0" {
                f[i] = "0000".into()
            }
        }
    }
    Ok(f.join(","))
}
pub fn committed_id(rows: &Value, fields: &[String], user: &str) -> Check<String> {
    const FORMAT: &str = "匯入後清單格式不符，請人工核對；未重送。";
    const UNIQUE: &str = "匯入後無法確認唯一行程，請人工核對；未重送。";
    if fields.len() != 32 {
        return Err(INVALID);
    }
    let list = rows.as_array().ok_or(FORMAT)?;
    if list.len() > 501 {
        return Err("匯入後清單過大，請人工核對；未重送。");
    }
    let subject = super::parse::unescape(&fields[0]).map_err(|_| FORMAT)?;
    let mut found = None;
    for item in list.iter().skip(1) {
        let row = item
            .as_array()
            .filter(|r| matches!(r.len(), 20 | 21))
            .ok_or(FORMAT)?;
        if row[0] == user
            && super::parse::unescape(row[6].as_str().ok_or(FORMAT)?).map_err(|_| FORMAT)?
                == subject
            && row[8] == fields[5]
            && (fields[5] == "1" || row[9] == fields[2] && row[10] == fields[4])
        {
            if found.is_some() {
                return Err(UNIQUE);
            }
            found = Some(row[2].as_str().ok_or(FORMAT)?.to_owned());
        }
    }
    found.ok_or(UNIQUE)
}

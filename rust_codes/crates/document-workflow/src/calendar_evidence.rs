//! Evidence and calendar identity shared by manual preview and hourly reconciliation.
use crate::presentation::{identity_title, normalized, work};
use chrono::NaiveDate;
#[cfg(feature = "python")]
use pyo3::{exceptions::PyValueError, prelude::*};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};
type Check<T> = Result<T, &'static str>;

const GENERIC: [&str; 10] = [
    "本案事項",
    "後續處理",
    "依規定辦理",
    "配合辦理",
    "相關事項",
    "本案辦理事項",
    "其他待辦",
    "辦理本案",
    "事項追蹤",
    "公文處理",
];
pub(super) static INSTANCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:第[0-9一二三四五六七八九十百]+次|\d{2,4}年\s*\d{1,2}月(?:份)?|[A-Za-z]+-?\d+(?:-\d+)?)").unwrap()
});
static OLD_LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("原訂|原定|原排定|原安排|原預定").unwrap());
static OLD_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:原訂|原定|原排定|原安排|原預定)(?:於|在|為|時間|日期|召開|辦理|之|的|[：:（(\s])*(\d{2,4})\s*(?:年|[./-])\s*(\d{1,2})\s*(?:月|[./-])\s*(\d{1,2})日?").unwrap()
});
fn cjk(c: char) -> bool {
    ('\u{3400}'..='\u{9fff}').contains(&c) || "，。；：、（）「」『』".contains(c)
}
fn canonical(raw: &str) -> String {
    let text = normalized(raw);
    let mut words = text.split_whitespace();
    let mut previous = words.next().unwrap_or("");
    let mut result = previous.to_owned();
    for word in words {
        let left = previous.chars().next_back().unwrap();
        let right = word.chars().next().unwrap();
        if !(cjk(left) && (cjk(right) || right.is_ascii_digit())
            || left.is_ascii_digit() && cjk(right))
        {
            result.push(' ');
        }
        result.push_str(word);
        previous = word;
    }
    result
}
#[derive(Hash, PartialEq, Eq)]
pub(super) enum Description {
    Literal(String),
    Source(Vec<String>, String),
}
pub(super) fn description(raw: &str) -> Description {
    let text = normalized(raw);
    if let Some((heading, source)) = text.split_once("\n\n公文內容：\n") {
        let facts = heading
            .split('\n')
            .filter(|l| {
                ["工程名稱：", "地點：", "辦理人／單位："]
                    .iter()
                    .any(|p| l.starts_with(p))
            })
            .map(str::to_owned)
            .collect();
        Description::Source(facts, source.into())
    } else {
        Description::Literal(text)
    }
}
pub(super) fn concrete(value: &str) -> bool {
    value.chars().count() >= 4 && !GENERIC.contains(&value)
}
#[derive(Deserialize, serde::Serialize, Clone)]
pub(super) struct Event {
    pub(super) title: String,
    pub(super) description: String,
    pub(super) custom_fields: [String; 5],
    pub(super) start_date: String,
    pub(super) end_date: String,
    pub(super) start_time: String,
    pub(super) end_time: String,
    pub(super) all_day: String,
    #[serde(default)]
    pub(super) priority: String,
}
impl Event {
    pub(super) fn source(&self) -> Option<String> {
        match description(&self.description) {
            Description::Source(_, quoted) => Some(canonical(&quoted)),
            Description::Literal(s)
                if (s.starts_with("主旨：") || s.starts_with("主旨:"))
                    && (s.contains("說明：") || s.contains("說明:")) =>
            {
                Some(canonical(&s))
            }
            _ => None,
        }
    }
    pub(super) fn facts(&self) -> BTreeMap<String, String> {
        let mut result = BTreeMap::new();
        if let Description::Source(facts, _) = description(&self.description) {
            for fact in facts {
                if let Some((key, value)) = fact.split_once('：') {
                    result.insert(key.into(), normalized(value));
                }
            }
        }
        if !self.custom_fields[3].is_empty() {
            result
                .entry("辦理人／單位".into())
                .or_insert_with(|| normalized(&self.custom_fields[3]));
        }
        result
    }
    pub(super) fn project(&self) -> String {
        identity_title(&self.title)
            .1
            .unwrap_or_else(|| self.facts().remove("工程名稱").unwrap_or_default())
    }
    pub(super) fn duty(&self, project: &str) -> String {
        let (title, generated) = identity_title(&self.title);
        let project = generated.as_deref().unwrap_or(project);
        let mut title = if generated.is_some() {
            title
        } else {
            work(&title)
        };
        if generated.is_none() && !project.is_empty() {
            for (l, r) in [('「', '」'), ('『', '』'), ('“', '”'), ('"', '"')] {
                if let Some(rest) = title.strip_prefix(&format!("{l}{project}{r}")) {
                    title = format!("{project}{rest}");
                    break;
                }
            }
        }
        normalized(title.strip_prefix(project).unwrap_or(&title))
    }
    pub(super) fn stable(&self) -> Value {
        let (_, Some(project)) = identity_title(&self.title) else {
            return Value::Null;
        };
        let Some(quoted) = self.source() else {
            return Value::Null;
        };
        let work = self.duty("");
        if project.is_empty()
            || quoted.is_empty()
            || self.custom_fields[0].is_empty()
            || !concrete(&work)
        {
            return Value::Null;
        }
        json!({"contract":"calendar-source-work-v1","project":project,"work":work,"source_sha256":format!("{:x}",Sha256::digest(quoted.as_bytes())),
            "facts":self.facts(),"dates":[self.start_date,self.end_date],"all_day":self.all_day,
            "times":if self.all_day=="1"{json!([])}else{json!([self.start_time,self.end_time])},
            "custom_fields":self.custom_fields.each_ref().map(|v|normalized(v))})
    }
    pub(super) fn original_days(&self) -> Check<BTreeSet<String>> {
        let text = self
            .source()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| canonical(&self.description));
        let mut days = BTreeSet::new();
        if !["改期", "延期", "提前", "改訂", "變更日期"]
            .iter()
            .any(|s| text.contains(s))
        {
            return Ok(days);
        }
        const INVALID: &str = "來源中的原訂日期無效，請先核對；未新增行程。";
        let date = NaiveDate::parse_from_str(&self.start_date, "%Y-%m-%d").map_err(|_| INVALID)?;
        let parsed: Vec<_> = OLD_DATE.captures_iter(&text).collect();
        if parsed.len() != OLD_LABEL.find_iter(&text).count() {
            return Err("改期來源的原訂日期不完整，請人工核對；未新增行程。");
        }
        for matched in parsed {
            let y: i32 = matched[1].parse().map_err(|_| INVALID)?;
            let prev = NaiveDate::from_ymd_opt(
                if y < 1911 { y + 1911 } else { y },
                matched[2].parse().map_err(|_| INVALID)?,
                matched[3].parse().map_err(|_| INVALID)?,
            )
            .ok_or(INVALID)?;
            if (date - prev).num_days().abs() > 366 {
                return Err("改期跨度超出一年核對範圍，請人工確認；未新增行程。");
            }
            if prev != date {
                days.insert(prev.to_string());
            }
        }
        if days.len() > 2 {
            return Err("來源包含多筆原訂日期，無法唯一核對；未新增行程。");
        }
        Ok(days)
    }
    pub(super) fn compatible(&self, other: &Self) -> bool {
        let left = self.facts();
        let right = other.facts();
        let disagrees = |a: &str, b: &str| !a.is_empty() && !b.is_empty() && a != b;
        !["工程名稱", "地點", "辦理人／單位"].iter().any(|k| {
            disagrees(
                left.get(*k).map_or("", String::as_str),
                right.get(*k).map_or("", String::as_str),
            )
        }) && ![2, 3]
            .iter()
            .any(|&k| disagrees(&self.custom_fields[k], &other.custom_fields[k]))
    }
    pub(super) fn same_duty(&self, other: &Self, exact: bool) -> bool {
        let Some(source) = self.source().filter(|s| !s.is_empty()) else {
            return false;
        };
        if other.source().as_deref() != Some(&source) || !self.compatible(other) {
            return false;
        }
        let (a, b) = (self.project(), other.project());
        let project = if a.is_empty() { &b } else { &a };
        if project.is_empty()
            || !a.is_empty() && !b.is_empty() && a != b
            || (a.is_empty() || b.is_empty()) && !source.contains(&canonical(project))
        {
            return false;
        }
        let (x, y) = (self.duty(project), other.duty(project));
        if !concrete(&x) || !concrete(&y) {
            return false;
        }
        let instances = |t: &str| {
            INSTANCE
                .find_iter(t)
                .map(|m| m.as_str().to_owned())
                .collect::<BTreeSet<_>>()
        };
        let (l, r) = (instances(&x), instances(&y));
        if !l.is_empty() && !r.is_empty() && l != r {
            return false;
        }
        x == y || !exact && (x.contains(&y) || y.contains(&x))
    }
    pub(super) fn same_schedule(&self, other: &Self) -> bool {
        self.same_day(other) && self.same_duty(other, true)
    }
    fn same_day(&self, other: &Self) -> bool {
        self.start_date == self.end_date
            && self.start_date == other.start_date
            && self.end_date == other.end_date
    }
    pub(super) fn clock_compatible(&self, other: &Self) -> bool {
        self.same_day(other)
            && self.all_day == other.all_day
            && (self.all_day == "1"
                || self.start_time == other.start_time
                    && (self.end_time == other.end_time
                        || [self, other]
                            .iter()
                            .all(|e| e.description.contains("原文未載明結束時間"))))
    }
    pub(super) fn manual_preferred(&self, other: &Self) -> bool {
        crate::presentation::split_title(&self.title).is_some()
            && crate::presentation::split_title(&other.title).is_none()
            && self.same_schedule(other)
    }
    pub(super) fn compare(&self, other: &Self) -> bool {
        let slot = self.start_date == self.end_date
            && self.start_date == other.start_date
            && self.end_date == other.end_date
            && self.all_day == other.all_day
            && (self.all_day == "1"
                || self.start_time == other.start_time && self.end_time == other.end_time);
        let rhs = description(&other.description);
        slot && identity_title(&self.title) == identity_title(&other.title)
            && (!normalized(&self.custom_fields[0]).is_empty()
                || !self.description.trim().is_empty())
            && (rhs == description(&self.description)
                || rhs == description(&self.description.to_ascii_uppercase()))
            && self.custom_fields.each_ref().map(|v| normalized(v))
                == other.custom_fields.each_ref().map(|v| normalized(v))
            && self.priority == other.priority
    }
}
#[cfg(feature = "python")]
#[pyfunction]
#[pyo3(signature=(op, left, right=None))]
pub fn calendar_evidence(
    py: Python<'_>,
    op: &str,
    left: &str,
    right: Option<&str>,
) -> PyResult<String> {
    let bad = || PyValueError::new_err("行程來源資料不完整，未新增。");
    py.allow_threads(|| {
        if op == "canonical" {
            return Ok(json!(canonical(left)).to_string());
        }
        let lhs: Event = serde_json::from_str(left).map_err(|_| bad())?;
        let result = match op {
            "stable" => lhs.stable(),
            "original_days" => json!(lhs.original_days().map_err(PyValueError::new_err)?),
            "source" => json!(lhs.source()),
            "facts" => json!(lhs.facts()),
            "compare" | "same_duty" | "possible_duty" | "compatible" | "clock_compatible"
            | "same_schedule" | "manual_preferred" => {
                let rhs = serde_json::from_str(right.ok_or_else(bad)?).map_err(|_| bad())?;
                json!(match op {
                    "compare" => lhs.compare(&rhs),
                    "compatible" => lhs.compatible(&rhs),
                    "clock_compatible" => lhs.clock_compatible(&rhs),
                    "same_schedule" => lhs.same_schedule(&rhs),
                    "manual_preferred" => lhs.manual_preferred(&rhs),
                    _ => lhs.same_duty(&rhs, op == "same_duty"),
                })
            }
            _ => return Err(bad()),
        };
        Ok(result.to_string())
    })
}

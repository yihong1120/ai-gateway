//! Resolve model suggestions only after checking their cited evidence against both server snapshots.
use crate::{
    calendar_evidence::{Description, Event, INSTANCE, concrete, description},
    presentation::{identity_title, normalized, split_title},
};
use chrono::NaiveDate;
#[cfg(feature = "python")]
use pyo3::{exceptions::PyValueError, prelude::*};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;

type Check<T> = Result<T, &'static str>;
static PUNCT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\p{P}\x1c-\x1f]+").unwrap());
static FULL_DATE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d{2,4}年\d{1,2}月\d{1,2}日").unwrap());
static MONTH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d{2,4})年\s*(\d{1,2})月").unwrap());
static ORDINAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"第([0-9一二三四五六七八九十百]+)次").unwrap());
static PROJECT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^工程名稱：([^\r\n]+)").unwrap());

fn compact(value: &str) -> String {
    let folded: String = value.nfkc().case_fold().collect();
    PUNCT.replace_all(&folded, "").into_owned()
}
fn tokens<'s>(re: &Regex, text: &'s str) -> BTreeSet<&'s str> {
    re.find_iter(text).map(|m| m.as_str()).collect()
}
#[derive(Deserialize)]
struct Candidate {
    event_id: String,
    event: Event,
    comparison: String,
    #[serde(default)]
    shared: bool,
}
#[derive(Deserialize)]
struct Context {
    incoming: Event,
    candidates: Vec<Candidate>,
}
#[derive(Deserialize)]
struct Review {
    candidates: Vec<Assessment>,
}
#[derive(Deserialize)]
struct Proof {
    kind: String,
    incoming_quote: String,
    existing_quote: String,
}
#[derive(Deserialize)]
struct Assessment {
    candidate_index: usize,
    relation: Relation,
    reason: String,
    incoming_quote: String,
    existing_quote: String,
    #[serde(default)]
    identity_evidence: Vec<Proof>,
    #[serde(default)]
    difference_evidence: Vec<Proof>,
}
#[derive(Deserialize, Copy, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Relation {
    Duplicate,
    Revision,
    Distinct,
    Uncertain,
}
struct Pair<'a> {
    left: &'a Event,
    right: &'a Event,
}
impl Pair<'_> {
    fn in_text(&self, left: &str, right: &str) -> bool {
        [(self.left, left), (self.right, right)]
            .iter()
            .all(|(e, q)| {
                !q.trim().is_empty() && (e.title.contains(q) || e.description.contains(q))
            })
    }
    fn identity(&self, proof: &[Proof]) -> Check<bool> {
        let kinds = proof
            .iter()
            .map(|v| v.kind.as_str())
            .collect::<BTreeSet<_>>();
        if proof.len() != 3 || kinds != BTreeSet::from(["work", "project", "instance"]) {
            return Ok(false);
        }
        let mut pairs = BTreeSet::new();
        for p in proof {
            if !self.in_text(&p.incoming_quote, &p.existing_quote) {
                return Err("AI 事件身分引用不在原文中，未新增。");
            }
            let (a, b) = (compact(&p.incoming_quote), compact(&p.existing_quote));
            if p.kind != "work" && a != b {
                let dates = tokens(&FULL_DATE, &a);
                if p.kind != "instance" || dates.len() != 1 || dates != tokens(&FULL_DATE, &b) {
                    return Ok(false);
                }
            }
            if p.kind == "instance"
                && !a
                    .chars()
                    .any(|v| v.is_ascii_digit() || "一二三四五六七八九十百".contains(v))
            {
                return Ok(false);
            }
            pairs.insert((a, b));
        }
        Ok(pairs.len() == 3)
    }
    fn compatible(&self) -> bool {
        let (l, r) = (self.left, self.right);
        let (a, b) = (
            normalized(&l.custom_fields[3]),
            normalized(&r.custom_fields[3]),
        );
        if !a.is_empty() && !b.is_empty() && a != b {
            return false;
        }
        let terms = |e: &Event| {
            let parsed = split_title(&e.title);
            let heading = PROJECT
                .captures(&e.description)
                .and_then(|v| v.get(1))
                .map_or("", |m| m.as_str());
            let name = parsed
                .and_then(|(_, p)| p)
                .filter(|s| !s.is_empty())
                .unwrap_or(heading);
            let work: String = parsed.map_or(e.title.as_str(), |(w, _)| w).nfkc().collect();
            (compact(name), work)
        };
        let ((a, x), (b, y)) = (terms(l), terms(r));
        if !a.is_empty() && !b.is_empty() && a != b {
            return false;
        }
        for pattern in [&*MONTH, &*ORDINAL] {
            let groups = |s: &str| {
                pattern
                    .captures_iter(s)
                    .map(|c| {
                        c.iter()
                            .skip(1)
                            .flatten()
                            .map(|m| m.as_str().to_owned())
                            .collect::<Vec<_>>()
                    })
                    .collect::<BTreeSet<_>>()
            };
            let (a, b) = (groups(&x), groups(&y));
            if !a.is_empty() && !b.is_empty() && a.is_disjoint(&b) {
                return false;
            }
        }
        true
    }
    fn same_source_work(&self) -> bool {
        let (l, r) = (self.left, self.right);
        let title = identity_title(&l.title);
        if title.1.as_deref().is_none_or(str::is_empty)
            || title != identity_title(&r.title)
            || l.custom_fields[0].is_empty()
            || l.custom_fields[..3] != r.custom_fields[..3]
            || l.start_date != r.start_date
            || l.end_date != r.end_date
            || l.all_day != r.all_day
            || l.all_day != "1" && (l.start_time != r.start_time || l.end_time != r.end_time)
            || !self.compatible()
        {
            return false;
        }
        let (Description::Source(a, x), Description::Source(b, y)) =
            (description(&l.description), description(&r.description))
        else {
            return false;
        };
        let facts = |list: &[String], prefix: &str| {
            list.iter()
                .filter(|s| s.starts_with(prefix))
                .cloned()
                .collect::<Vec<_>>()
        };
        let (parties_a, parties_b) = (facts(&a, "辦理人／單位："), facts(&b, "辦理人／單位："));
        !x.trim().is_empty()
            && x == y
            && facts(&a, "地點：") == facts(&b, "地點：")
            && (parties_a.is_empty() || parties_b.is_empty() || parties_a == parties_b)
    }
    fn duplicate(&self, proof: &[Proof]) -> Check<bool> {
        let (l, r) = (self.left, self.right);
        if !self.compatible() {
            return Ok(false);
        }
        let same_dates =
            l.start_date == r.start_date && l.end_date == r.end_date && l.all_day == r.all_day;
        let exact_clock =
            l.all_day == "1" || l.start_time == r.start_time && l.end_time == r.end_time;
        if same_dates && l.custom_fields == r.custom_fields && exact_clock {
            return Ok(true);
        }
        if !self.identity(proof)? || !same_dates {
            return Ok(false);
        }
        Ok(exact_clock
            || l.start_time == r.start_time
                && [l, r]
                    .iter()
                    .all(|e| e.description.contains("原文未載明結束時間")))
    }
    fn revision(&self, proof: &[Proof]) -> Check<bool> {
        let (l, r) = (self.left, self.right);
        if !self.compatible()
            || l.custom_fields[0].is_empty()
            || r.custom_fields[0].is_empty()
            || l.custom_fields[..2] == r.custom_fields[..2]
        {
            return Ok(false);
        }
        let day = |s: &str| {
            NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| "行程來源資料不完整，未新增。")
        };
        if (day(&l.start_date)? - day(&r.start_date)?).num_days().abs() > 15
            && !l.original_days()?.contains(&r.start_date)
        {
            return Ok(false);
        }
        self.identity(proof)
    }
    fn different(&self, proof: &[Proof]) -> Check<bool> {
        let (l, r) = (self.left, self.right);
        if proof
            .iter()
            .any(|p| !self.in_text(&p.incoming_quote, &p.existing_quote))
        {
            return Err("不同事項的差異證據引用不在原文中，未新增。");
        }
        let project = l.project();
        let project = if project.is_empty() {
            r.project()
        } else {
            project
        };
        let (x, y) = (l.duty(&project), r.duty(&project));
        if !concrete(&x) || !concrete(&y) {
            return Ok(false);
        }
        for p in proof {
            let supported = match p.kind.as_str() {
                "work" => {
                    x != y
                        && INSTANCE.replace_all(&x, "") != INSTANCE.replace_all(&y, "")
                        && l.source().is_some_and(|s| s.contains(&x))
                        && r.source().is_some_and(|s| s.contains(&y))
                        && p.incoming_quote.contains(&x)
                        && p.existing_quote.contains(&y)
                }
                "instance" => {
                    let (a, b) = (tokens(&INSTANCE, &l.title), tokens(&INSTANCE, &r.title));
                    !l.original_days()?.contains(&r.start_date)
                        && a.is_disjoint(&b)
                        && a.iter().any(|v| p.incoming_quote.contains(v))
                        && b.iter().any(|v| p.existing_quote.contains(v))
                }
                "party" | "location" => {
                    let key = if p.kind == "party" {
                        "辦理人／單位"
                    } else {
                        "地點"
                    };
                    let (a, b) = (l.facts(), r.facts());
                    a.get(key).zip(b.get(key)).is_some_and(|(x, y)| {
                        !x.is_empty()
                            && !y.is_empty()
                            && x != y
                            && p.incoming_quote.contains(x)
                            && p.existing_quote.contains(y)
                    })
                }
                _ => false,
            };
            if supported {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn decision(&self, c: &Candidate, a: &Assessment) -> Check<Relation> {
        use Relation::*;
        if a.reason.trim().is_empty() {
            return Err("AI 行程核對缺少判斷理由，未自動新增。");
        }
        if !self.in_text(&a.incoming_quote, &a.existing_quote) {
            return Err("AI 行程核對引用不在原文中，未自動新增。");
        }
        let (l, r) = (self.left, self.right);
        let proof = &a.identity_evidence;
        let mut relation = if c.comparison == "same" {
            Duplicate
        } else {
            a.relation
        };
        if relation == Duplicate && !self.duplicate(proof)? {
            let tentative = l.all_day != r.all_day
                && l.start_date == r.start_date
                && [l, r].iter().any(|e| {
                    e.all_day == "0"
                        && e.description.contains("AI 暫排")
                        && e.description.contains("待確認欄位：開始時間、結束時間")
                });
            relation = if tentative && self.revision(proof)? {
                Revision
            } else {
                Uncertain
            };
        }
        if relation == Revision {
            if !self.revision(proof)? {
                return Ok(Uncertain);
            }
            if self.duplicate(proof)? {
                return Ok(Duplicate);
            }
        }
        if relation == Distinct {
            let proven = self.different(&a.difference_evidence)?;
            if self.same_source_work()
                || (l.start_date == l.end_date
                    && l.start_date == r.start_date
                    && l.end_date == r.end_date
                    && l.same_duty(r, false))
                || !proven
            {
                return Ok(Uncertain);
            }
        }
        Ok(relation)
    }
}
fn apply(context: Context, check: Review) -> Check<Value> {
    let n = check.candidates.len();
    let mut indexed: BTreeMap<_, _> = check
        .candidates
        .into_iter()
        .map(|r| (r.candidate_index, r))
        .collect();
    let bad = "AI 行程核對漏項或重複，未自動新增。";
    if n != context.candidates.len() || n != indexed.len() {
        return Err(bad);
    }
    let (mut dup, mut rev, mut reasons) = (Vec::new(), Vec::new(), Vec::new());
    let mut uncertain = false;
    for (i, c) in context.candidates.iter().enumerate() {
        let a = indexed.remove(&i).ok_or(bad)?;
        match (Pair {
            left: &context.incoming,
            right: &c.event,
        })
        .decision(c, &a)?
        {
            Relation::Duplicate => dup.push(c),
            Relation::Revision => rev.push(c),
            Relation::Uncertain => uncertain = true,
            Relation::Distinct => {}
        }
        reasons.push(a.reason.trim().to_owned());
    }
    if uncertain {
        return Ok(
            json!({"status":"conflict","reason":"AI 已核對，但日期、對象或內容仍有矛盾／證據不足；未新增或覆寫行程。",
        "ai_review":{"method":"ai","decision":"review","reasons":reasons}}),
        );
    }
    let revision = dup.is_empty();
    let choices = if revision { &rev } else { &dup };
    if let Some(c) = choices.iter().min_by_key(|c| {
        (
            split_title(&c.event.title).is_some(),
            !c.shared,
            &c.event_id,
        )
    }) {
        let reason = if revision {
            "AI 已確認為同一事件的排程版本，未重複新增；原行程時間需核對，未自動覆寫。"
        } else {
            "AI 已確認為同一事項，沿用既有行程；分享、專案與附件維持原設定。"
        };
        return Ok(
            json!({"status":"existing","receipt":{"event_id":c.event_id,"detail_verified":true},"reason":reason,
            "ai_review":{"method":"ai","decision":"existing","reasons":reasons,"existing_matches":dup.len()+rev.len(),"shared_event":c.shared,"schedule_revision":revision}}),
        );
    }
    Ok(
        json!({"status":"new","reason":"AI 已確認為不同事項，可新增行程。","ai_review":{"method":"ai","decision":"new","reasons":reasons}}),
    )
}
pub(crate) fn verified(context: &Value, check: &Value) -> Check<Value> {
    let malformed = |_| "行程來源資料不完整，未新增。";
    apply(
        serde_json::from_value(context.clone()).map_err(malformed)?,
        serde_json::from_value(check.clone()).map_err(malformed)?,
    )
}

#[cfg(feature = "python")]
#[pyfunction]
pub fn apply_calendar_review(py: Python<'_>, context: &str, check: &str) -> PyResult<String> {
    py.allow_threads(|| {
        let malformed =
            |_: serde_json::Error| PyValueError::new_err("行程來源資料不完整，未新增。");
        let result = apply(
            serde_json::from_str(context).map_err(malformed)?,
            serde_json::from_str(check).map_err(malformed)?,
        )
        .map_err(PyValueError::new_err)?;
        Ok(result.to_string())
    })
}

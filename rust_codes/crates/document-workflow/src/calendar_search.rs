//! Reconcile imported dates against only the events returned by the owner's live EIP session.
use crate::{
    calendar_evidence::{Event, description},
    intervals::ALL_DAY_SEGMENT,
    presentation::{identity_title, normalized},
};
use chrono::{NaiveDate, TimeDelta};
use company_netask::{calendar_wire, decode_calendar_field};
#[cfg(feature = "python")]
use pyo3::{exceptions::PyValueError, prelude::*};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::LazyLock,
};
type Check<T> = Result<T, &'static str>;
const LIST: &str = "EIP 既有行程清單無法完整核對，未新增；請人工確認。";
const DETAIL: &str = "EIP 既有行程詳細資料不完整，未新增。";
static DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^new Date\(\s*([0-9]{4}),\s*([0-9]+),\s*([0-9]+),\s*0,\s*0,\s*0\s*\)$").unwrap()
});
pub(super) fn day(raw: &Value) -> Check<String> {
    const BAD: &str = "EIP 行程日期格式不完整，未新增。";
    let m = DATE.captures(raw.as_str().ok_or(BAD)?).ok_or(BAD)?;
    let month = m[2]
        .parse::<u32>()
        .map_err(|_| BAD)?
        .checked_add(1)
        .ok_or(BAD)?;
    NaiveDate::from_ymd_opt(
        m[1].parse().map_err(|_| BAD)?,
        month,
        m[3].parse().map_err(|_| BAD)?,
    )
    .map(|d| d.to_string())
    .ok_or(BAD)
}
fn field(v: &Value) -> Check<String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        _ => Err(DETAIL),
    }
}
fn decode(s: &str) -> Check<String> {
    decode_calendar_field(s).map_err(|_| DETAIL)
}
pub(super) fn incoming(fields: &[&str]) -> Check<Event> {
    Ok(Event {
        title: decode(fields[0])?,
        description: decode(fields[19])?,
        custom_fields: std::array::from_fn(|i| fields[23 + i].into()),
        start_date: fields[1].into(),
        end_date: fields[3].into(),
        start_time: fields[2].into(),
        end_time: fields[4].into(),
        all_day: fields[5].into(),
        priority: fields[20].into(),
    })
}
pub(super) fn existing(r: &[Value], date: String) -> Check<Event> {
    let customs = r[37..42]
        .iter()
        .map(field)
        .collect::<Check<Vec<_>>>()?
        .try_into()
        .map_err(|_| DETAIL)?;
    Ok(Event {
        title: decode(&field(&r[8])?)?,
        description: decode(&field(&r[14])?)?,
        custom_fields: customs,
        start_date: date.clone(),
        end_date: date,
        start_time: field(&r[11])?,
        end_time: field(&r[12])?,
        all_day: field(&r[10])?,
        priority: field(&r[13])?,
    })
}
fn related(left: &str, right: &str) -> bool {
    let (a, b) = (identity_title(left), identity_title(right));
    if a == b {
        return true;
    }
    let a: Vec<_> = a.0.chars().collect();
    let b: Vec<_> = b.0.chars().collect();
    let left_pairs: HashSet<_> = a.windows(2).collect();
    let right_pairs: HashSet<_> = b.windows(2).collect();
    if left_pairs.intersection(&right_pairs).take(4).count() < 4 {
        return false;
    }
    // SequenceMatcher with autojunk disabled. Equal longest blocks choose the
    // earliest offset in a, then b. Subranges exclude the chosen block.
    let mut positions: HashMap<char, Vec<usize>> = HashMap::new();
    for (i, &c) in b.iter().enumerate() {
        positions.entry(c).or_default().push(i);
    }
    let mut stack = vec![(0, a.len(), 0, b.len())];
    let mut matching = 0;
    while let Some((a0, a1, b0, b1)) = stack.pop() {
        let mut prev = HashMap::new();
        let mut best = (a0, b0, 0);
        for (i, c) in a.iter().enumerate().take(a1).skip(a0) {
            let mut row = HashMap::new();
            for &j in positions
                .get(c)
                .into_iter()
                .flatten()
                .filter(|&&j| j >= b0 && j < b1)
            {
                let length = 1 + prev.get(&j).copied().unwrap_or(0);
                row.insert(j + 1, length);
                if length > best.2 {
                    best = (i + 1 - length, j + 1 - length, length);
                }
            }
            prev = row;
        }
        let (i, j, n) = best;
        if n > 0 {
            matching += n;
            if a0 < i && b0 < j {
                stack.push((a0, i, b0, j));
            }
            if i + n < a1 && j + n < b1 {
                stack.push((i + n, a1, j + n, b1));
            }
        }
    }
    matching * 200 >= 45 * (a.len() + b.len())
}
fn siblings(a: &Event, b: &Event) -> bool {
    if a.all_day != "1" || b.all_day != "1" {
        return false;
    }
    let (left, right) = (
        a.description.replace("\r\n", "\n"),
        b.description.replace("\r\n", "\n"),
    );
    let (Some(x), Some(y)) = (
        ALL_DAY_SEGMENT.captures(&left),
        ALL_DAY_SEGMENT.captures(&right),
    ) else {
        return false;
    };
    if x[1] != y[1]
        || x[2] != y[2]
        || x[3] == y[3]
        || x[3] != a.start_date.replace('-', "/")
        || y[3] != b.start_date.replace('-', "/")
    {
        return false;
    }
    let l = &left[..x.get(0).unwrap().start()];
    let r = &right[..y.get(0).unwrap().start()];
    identity_title(&a.title) == identity_title(&b.title)
        && a.custom_fields.each_ref().map(|v| normalized(v))
            == b.custom_fields.each_ref().map(|v| normalized(v))
        && (l == r || l.to_ascii_uppercase() == r)
}
struct Source {
    event: Event,
    original: BTreeSet<String>,
}
struct Query {
    target: String,
    start: String,
    end: String,
}
struct Visible {
    owner: String,
    id: String,
    date: String,
    title: String,
}
#[cfg_attr(feature = "python", pyclass(name = "VisibleCalendarSearch"))]
pub struct Search {
    owner: String,
    sources: Vec<Source>,
    queries: Vec<Query>,
    query: usize,
    listings: HashMap<String, Vec<Visible>>,
    seen: HashMap<String, HashSet<(String, String)>>,
    details: HashMap<String, Value>,
    source: usize,
    row: usize,
    candidates: Vec<Value>,
    results: Vec<Value>,
    pending: Option<String>,
}
impl Search {
    pub fn prepare(owner: String, lines: Vec<String>) -> Check<Self> {
        if !(1..=100).contains(&lines.len()) {
            return Err("既有行程核對數量超出範圍。");
        }
        let mut sources = vec![];
        let mut keys = HashSet::new();
        let mut days = vec![];
        for line in lines {
            let f = calendar_wire::validate(&line, &owner)?;
            let event = incoming(&f)?;
            let key = (
                f[1..6].join(","),
                identity_title(&event.title),
                description(&event.description),
                event.custom_fields.clone(),
            );
            if !keys.insert(key) {
                return Err("本批 CSV 含相同來源與時段的重複行程，請先核對；本批未新增。");
            }
            if !days.contains(&event.start_date) {
                days.push(event.start_date.clone());
            }
            sources.push(Source {
                original: event.original_days()?,
                event,
            });
        }
        let mut queries = vec![];
        for target in days {
            let d = NaiveDate::parse_from_str(&target, "%Y-%m-%d").map_err(|_| LIST)?;
            let span = TimeDelta::days(15);
            let start = d.checked_sub_signed(span).ok_or(LIST)?.to_string();
            let end = d.checked_add_signed(span).ok_or(LIST)?.to_string();
            let olds: BTreeSet<_> = sources
                .iter()
                .filter(|s| s.event.start_date == target)
                .flat_map(|s| s.original.iter())
                .filter(|d| d.as_str() < start.as_str() || d.as_str() > end.as_str())
                .collect();
            if olds.len() > 2 {
                return Err("同日來源包含過多原訂日期，請分批核對；未新增行程。");
            }
            queries.push(Query {
                target: target.clone(),
                start,
                end,
            });
            queries.extend(olds.into_iter().map(|d| Query {
                target: target.clone(),
                start: d.clone(),
                end: d.clone(),
            }));
        }
        Ok(Self {
            owner,
            sources,
            queries,
            query: 0,
            source: 0,
            row: 0,
            pending: None,
            listings: HashMap::new(),
            seen: HashMap::new(),
            details: HashMap::new(),
            candidates: vec![],
            results: vec![],
        })
    }
    fn listing(&mut self, raw: Value) -> Check<()> {
        let q = &self.queries[self.query];
        let rows = raw
            .as_array()
            .filter(|a| !a.is_empty() && a.len() <= 501)
            .ok_or(LIST)?;
        let mut query_ids = HashSet::new();
        let seen = self.seen.entry(q.target.clone()).or_default();
        let listing = self.listings.entry(q.target.clone()).or_default();
        for value in &rows[1..] {
            let r = value
                .as_array()
                .filter(|a| matches!(a.len(), 20 | 21))
                .ok_or(LIST)?;
            let date = day(&r[7])?;
            if date < q.start || date > q.end {
                return Err("EIP 行程超出查詢區間，未新增。");
            }
            let owner = field(&r[0])?;
            let id = field(&r[2])?;
            if owner.is_empty() || !owner.bytes().all(|c| c.is_ascii_digit()) || id.is_empty() {
                return Err("EIP 既有行程擁有人／識別碼不完整，未新增。");
            }
            let key = (id.clone(), date.clone());
            if !query_ids.insert(key.clone()) {
                return Err("EIP 行程清單重複／分頁不完整，未新增。");
            }
            if seen.insert(key) {
                listing.push(Visible {
                    owner,
                    id,
                    date,
                    title: decode(&field(&r[6])?)?,
                });
            }
        }
        self.query += 1;
        Ok(())
    }
    fn next(&mut self) -> Check<Value> {
        if let Some(q) = self.queries.get(self.query) {
            return Ok(json!({"op":"list","start":q.start,"end":q.end}));
        }
        while let Some(s) = self.sources.get(self.source) {
            let list = self.listings.get(&s.event.start_date).ok_or(LIST)?;
            while let Some(v) = list.get(self.row) {
                if v.date != s.event.start_date
                    && !s.original.contains(&v.date)
                    && !related(&v.title, &s.event.title)
                {
                    self.row += 1;
                    continue;
                }
                let Some(detail) = self.details.get(&v.id) else {
                    if self.details.len() >= 100 {
                        return Err("EIP 同日待核對行程過多，未新增；請分批或人工確認。");
                    }
                    self.pending = Some(v.id.clone());
                    return Ok(json!({"op":"detail","id":v.id}));
                };
                let r = detail
                    .get(0)
                    .and_then(Value::as_array)
                    .filter(|v| v.len() >= 43)
                    .ok_or(DETAIL)?;
                if r[0] != v.id || field(&r[2])? != v.owner {
                    return Err("EIP 既有行程擁有人與可見清單不符，未新增。");
                }
                let recurring = !matches!(field(&r[22])?.as_str(), "" | "0");
                self.row += 1;
                if recurring && v.date != s.event.start_date {
                    continue;
                }
                let actual = day(&r[9])?;
                if actual != v.date && !recurring {
                    return Err("EIP 清單與詳細資料日期不符，請重新核對；未新增。");
                }
                let e = existing(r, v.date.clone())?;
                if !recurring && siblings(&s.event, &e) {
                    continue;
                }
                if r[2] != v.owner {
                    return Err("EIP 既有行程擁有人不符，未認領或新增行程。");
                }
                self.candidates.push(json!({"event_id":v.id,"comparison":if s.event.compare(&e){"same"}else{"conflict"},
                    "event":e,"shared":v.owner!=self.owner,"owner_id":v.owner}));
            }
            let candidates = std::mem::take(&mut self.candidates);
            self.results.push(match candidates.as_slice(){
                []=>json!({"status":"new"}),
                [one] if one["comparison"]=="same"=>json!({"status":"existing","receipt":{"event_id":one["event_id"],"detail_verified":true}}),
                _=>json!({"status":"conflict","reason":"EIP 已有多筆相似行程，或原行程與本次時間、內容不同；請核對原行程，未另建新行程。",
                    "review_context":{"incoming":s.event,"candidates":candidates}}),
            });
            self.row = 0;
            self.source += 1;
        }
        Ok(json!({"result":self.results}))
    }
}
impl Search {
    /// Return the next bounded owner-visible list/detail request or final matches.
    pub fn step(&mut self, response: Option<Value>) -> Check<Value> {
        if let Some(data) = response {
            if let Some(key) = self.pending.take() {
                self.details.insert(key, data);
            } else if self.query < self.queries.len() {
                self.listing(data)?;
            } else {
                return Err(LIST);
            }
        }
        self.next()
    }
}

pub fn managed_title(title: &str) -> bool {
    crate::presentation::split_title(title).is_some()
}
/// Content-based alias compatible with existing calendar write receipts.
pub fn stable_alias(owner: &str, line: &str) -> Check<Value> {
    Ok(incoming(&calendar_wire::validate(line, owner)?)?.stable())
}

/// CSV parsing already validated the 12/24-hour clocks. Netask uses a localized clock.
pub fn clocks(row: &crate::CalendarRow) -> crate::Result<(String, String)> {
    let one = |column| -> crate::Result<String> {
        Ok(crate::calendar::clock(row, column)?
            .map(|m| crate::calendar::display_clock(m, false))
            .unwrap_or_default())
    };
    Ok((one(crate::START_TIME)?, one(crate::END_TIME)?))
}
#[cfg(feature = "python")]
#[pymethods]
impl Search {
    #[new]
    fn new(owner: String, lines: Vec<String>) -> PyResult<Self> {
        Self::prepare(owner, lines).map_err(PyValueError::new_err)
    }
    #[pyo3(signature=(response=None))]
    fn advance(&mut self, py: Python<'_>, response: Option<&str>) -> PyResult<String> {
        py.allow_threads(|| {
            let data = response
                .map(serde_json::from_str)
                .transpose()
                .map_err(|_| PyValueError::new_err(LIST))?;
            Ok(self.step(data).map_err(PyValueError::new_err)?.to_string())
        })
    }
}

/// Query only authenticated listings and their referenced event details.
pub async fn visible(
    session: &company_netask::Session,
    lines: Vec<String>,
) -> crate::Result<Vec<Value>> {
    if lines.is_empty() {
        return Ok(vec![]);
    }
    let mut plan = Search::prepare(session.identity().into(), lines).map_err(crate::invalid)?;
    let mut response = None;
    loop {
        let cmd = plan.step(response.take()).map_err(crate::invalid)?;
        if let Some(done) = cmd["result"].as_array() {
            return Ok(done.clone());
        }
        let value = match cmd["op"].as_str() {
            Some("list") => {
                session
                    .visible_calendar_rows(
                        cmd["start"]
                            .as_str()
                            .ok_or_else(|| crate::invalid("行程核對資料不完整。"))?,
                        cmd["end"]
                            .as_str()
                            .ok_or_else(|| crate::invalid("行程核對資料不完整。"))?,
                    )
                    .await
            }
            Some("detail") => {
                session
                    .visible_detail_rows(
                        cmd["id"]
                            .as_str()
                            .ok_or_else(|| crate::invalid("行程核對資料不完整。"))?,
                    )
                    .await
            }
            _ => return Err(crate::invalid("行程核對資料不完整。")),
        };
        response = Some(value?);
    }
}

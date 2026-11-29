use super::{Actor, ApiError, INCOMPLETE, Settings, Shared, UPSTREAM, actor};
use crate::aggregate::{Accounting, Fact, Models, Totals, budget, count, money, timestamp};
use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, Days, Duration, NaiveDate, SecondsFormat, TimeZone, Utc};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use std::collections::{BTreeMap, HashMap, HashSet};

const DIRECTORY: ApiError = ApiError(503, "ai_usage_directory_unavailable");
const NO_SELECTION: ApiError = ApiError(404, "ai_usage_selection_not_found");

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Summary,
    Users,
    Records,
    Unattributed,
}

pub fn routes() -> Router<Shared> {
    let mut router = Router::new();
    for (path, view) in [
        ("summary", View::Summary),
        ("users", View::Users),
        ("records", View::Records),
        ("unattributed-records", View::Unattributed),
    ] {
        router = router.route(
            &format!("/v1/admin/usage/{path}"),
            get(handle).layer(Extension(view)),
        );
    }
    router
}

type Params = BTreeMap<String, String>;

fn invalid(field: &str, input: &str, kind: &str, message: &str, context: Value) -> Response {
    let mut detail = json!({"type":kind,"loc":["query",field],"msg":message,"input":input});
    if !context.is_null() {
        detail["ctx"] = context;
    }
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"detail":[detail]})),
    )
        .into_response()
}

fn integer(
    q: &Params,
    field: &str,
    upper: Option<i64>,
    strict: bool,
) -> Result<Option<i64>, Response> {
    let Some(raw) = q.get(field) else {
        return Ok(None);
    };
    let n = raw.trim().parse::<i64>().map_err(|_| {
        invalid(
            field,
            raw,
            "int_parsing",
            "Input should be a valid integer, unable to parse string as an integer",
            Value::Null,
        )
    })?;
    if n < 1 {
        let (kind, message, context) = if strict {
            (
                "greater_than",
                "Input should be greater than 0",
                json!({"gt":0}),
            )
        } else {
            (
                "greater_than_equal",
                "Input should be greater than or equal to 1",
                json!({"ge":1}),
            )
        };
        return Err(invalid(field, raw, kind, message, context));
    }
    if let Some(max) = upper.filter(|max| n > *max) {
        return Err(invalid(
            field,
            raw,
            "less_than_equal",
            &format!("Input should be less than or equal to {max}"),
            json!({"le":max}),
        ));
    }
    Ok(Some(n))
}

fn choice<'a>(q: &'a Params, field: &str, allowed: &[&str]) -> Result<Option<&'a str>, Response> {
    let Some(raw) = q.get(field) else {
        return Ok(None);
    };
    if allowed.contains(&raw.as_str()) {
        return Ok(Some(raw));
    }
    let (last, first) = allowed.split_last().unwrap();
    let expected = format!(
        "{} or '{last}'",
        first
            .iter()
            .map(|s| format!("'{s}'"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    Err(invalid(
        field,
        raw,
        "literal_error",
        &format!("Input should be {expected}"),
        json!({"expected":expected}),
    ))
}

#[derive(Clone)]
struct Window {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    today: bool,
    period: Value,
}

fn window(app: &Settings, q: &Params) -> Result<Window, Response> {
    let today = Utc::now().with_timezone(&app.zone).date_naive();
    let date = |key: &str| {
        q.get(key)
            .map(|s| {
                NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| {
                    invalid(
                        key,
                        s,
                        "date_from_datetime_parsing",
                        "Input should be a valid date or datetime",
                        Value::Null,
                    )
                })
            })
            .transpose()
    };
    let (start, end) = match (date("start_date")?, date("end_date")?) {
        (None, None) => Ok((today, today)),
        (Some(a), Some(b)) if a > b => Err("ai_usage_invalid_date_range"),
        (Some(_), Some(b)) if b > today => Err("ai_usage_future_date_not_allowed"),
        (Some(a), Some(b)) if (b - a).num_days() >= i64::from(app.max_days) => {
            Err("ai_usage_date_range_too_long")
        }
        (Some(a), Some(b)) => Ok((a, b)),
        _ => Err("ai_usage_date_range_required"),
    }
    .map_err(|code| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"detail":{"code":code,"max_range_days":app.max_days}})),
        )
            .into_response()
    })?;
    let midnight = |d: NaiveDate| {
        app.zone
            .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
            .earliest()
            .ok_or_else(|| UPSTREAM.into_response())
    };
    let a = midnight(start)?;
    let b = midnight(
        end.checked_add_days(Days::new(1))
            .ok_or_else(|| UPSTREAM.into_response())?,
    )?;
    let is_today = start == today && end == today;
    Ok(Window {
        start: a.to_utc(),
        end: b.to_utc(),
        today: is_today,
        period: json!({"date":start,"start_date":start,"end_date":end,"timezone":app.zone.name(),"started_at":a.to_rfc3339_opts(SecondsFormat::Secs,true),"reset_at":b.to_rfc3339_opts(SecondsFormat::Secs,true),"is_today":is_today}),
    })
}

struct User {
    id: i32,
    identity: Value,
    status: String,
    subject: Option<String>,
}

struct Directory {
    users: Vec<User>,
    members: HashMap<String, Vec<usize>>,
    excluded: HashSet<String>,
    complete: bool,
    selection: Value,
}

impl Directory {
    async fn load(
        db: &PgPool,
        app: &Settings,
        a: Actor,
        group: Option<i64>,
        user: Option<i64>,
        source: Option<&str>,
    ) -> Result<Self, ApiError> {
        if !a.super_admin && group.is_some() && group != a.group.map(i64::from) {
            return Err(ApiError(403, "ai_usage_scope_forbidden"));
        }
        let group = if a.super_admin {
            group
        } else {
            a.group.map(i64::from)
        };
        if let Some(id) = group {
            let visible:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM group_info g JOIN users u ON u.group_id=g.id WHERE g.id::bigint=$1 AND u.tenant_id=$2)")
                .bind(id).bind(a.tenant).fetch_one(db).await.map_err(|_|DIRECTORY)?;
            if !visible {
                return Err(NO_SELECTION);
            }
        }
        let rows=sqlx::query("SELECT u.id,u.username,u.status,u.group_id,g.name AS group_name, concat(p.family_name,p.middle_name,p.given_name) AS display_name,i.provider_user_id AS subject FROM users u LEFT JOIN group_info g ON g.id=u.group_id LEFT JOIN user_profiles p ON p.user_id=u.id LEFT JOIN user_identities i ON i.user_id=u.id AND i.provider=$1 WHERE u.tenant_id=$2 AND ($3::bigint IS NULL OR u.group_id=$3) AND ($4::bigint IS NULL OR u.id=$4) ORDER BY u.id")
            .bind(&app.provider).bind(a.tenant).bind(group).bind(user).fetch_all(db).await.map_err(|_|DIRECTORY)?;
        if user.is_some() && rows.is_empty() {
            return Err(NO_SELECTION);
        }
        let mut users = Vec::new();
        let mut members: HashMap<String, Vec<usize>> = HashMap::new();
        for row in rows {
            let id: i32 = row.get("id");
            let username: String = row.get("username");
            let name: String = row.get("display_name");
            let subject = row
                .get::<Option<String>, _>("subject")
                .filter(|s| !s.is_empty());
            if let Some(s) = &subject {
                members.entry(s.clone()).or_default().push(users.len())
            }
            let identity = json!({"user_id":id,"username":username,"display_name":if name.trim().is_empty(){username.as_str()}else{name.trim()},"group_id":row.get::<Option<i32>,_>("group_id"),"group_name":row.get::<Option<String>,_>("group_name")});
            users.push(User {
                id,
                identity,
                status: row.get("status"),
                subject,
            })
        }
        let complete =
            a.super_admin && app.tenant == Some(a.tenant) && group.is_none() && user.is_none();
        let excluded = if complete {
            sqlx::query_scalar::<_,String>("SELECT i.provider_user_id FROM user_identities i JOIN users u ON u.id=i.user_id WHERE i.provider=$1 AND u.tenant_id <> $2")
                .bind(&app.provider).bind(a.tenant).fetch_all(db).await.map_err(|_|DIRECTORY)?.into_iter().collect()
        } else {
            HashSet::new()
        };
        let selection = json!({"scope":if a.super_admin{"all_groups"}else{"own_group"},"group_id":group,"user_id":user,"source":source,"group_attribution":"current_membership"});
        Ok(Self {
            users,
            members,
            excluded,
            complete,
            selection,
        })
    }
}

struct Event {
    fact: Fact,
    owner: Option<String>,
    category: &'static str,
    reference: Option<String>,
}

async fn collect(
    app: &Settings,
    dir: &Directory,
    window: &Window,
    mut visit: impl FnMut(Event),
) -> Result<(), ApiError> {
    if !dir.complete && dir.members.is_empty() {
        return Ok(());
    }
    let mut remaining = app.max_pages;
    let mut pending = vec![(window.start, window.end)];
    while let Some((start, end)) = pending.pop() {
        let mut events = Vec::new();
        let mut page = 1u32;
        loop {
            if remaining == 0 {
                return Err(INCOMPLETE);
            }
            remaining -= 1;
            let params = [
                ("start_date", start.format("%Y-%m-%d %H:%M:%S").to_string()),
                ("end_date", end.format("%Y-%m-%d %H:%M:%S").to_string()),
                ("page", page.to_string()),
                ("page_size", app.page_size.to_string()),
                ("sort_by", "startTime".into()),
                ("sort_order", "asc".into()),
            ];
            let payload = app
                .client
                .get(&app.endpoint)
                .bearer_auth(&app.reader)
                .header("accept", "application/json")
                .query(&params)
                .send()
                .await
                .map_err(|_| UPSTREAM)?
                .error_for_status()
                .map_err(|_| UPSTREAM)?
                .json::<Value>()
                .await
                .map_err(|_| UPSTREAM)?;
            if payload["total_is_capped"] == true {
                let span = (end - start).num_seconds();
                if span <= 1 {
                    return Err(INCOMPLETE);
                }
                let middle = start + Duration::seconds(span / 2);
                pending.push((middle, end));
                pending.push((start, middle));
                break;
            }
            let rows = payload["data"].as_array().ok_or(UPSTREAM)?;
            for row in rows.iter().filter(|r| r.is_object()) {
                let account = Accounting::new(row, &app.document_key);
                let owner = account.owner();
                if owner.is_some_and(|s| dir.excluded.contains(s))
                    || (!dir.complete && !owner.is_some_and(|s| dir.members.contains_key(s)))
                {
                    continue;
                }
                let started = timestamp(
                    row.get("startTime")
                        .filter(|s| !s.is_null() && **s != "")
                        .unwrap_or(&row["start_time"]),
                )
                .ok_or(UPSTREAM)?;
                if started < start || started >= end {
                    continue;
                }
                let fact = Fact::new(row, started, &app.local, &account);
                let reference = match &row["request_id"] {
                    Value::String(s) if !s.is_empty() => Some(s.clone()),
                    Value::Number(n) if n.as_f64() != Some(0.0) => Some(n.to_string()),
                    _ => None,
                };
                events.push(Event {
                    fact,
                    owner: owner.map(str::to_owned),
                    category: account.category(),
                    reference,
                })
            }
            let done = match count(&payload["total_pages"]) {
                Some(n) if n > u64::from(app.max_pages) => return Err(INCOMPLETE),
                Some(n) => u64::from(page) >= n.max(1),
                None => rows.len() < app.page_size as usize,
            };
            if done {
                events.into_iter().for_each(&mut visit);
                break;
            }
            page += 1
        }
    }
    Ok(())
}

#[derive(Default)]
struct ByOwner {
    total: Totals,
    user: Totals,
    service: Totals,
    sources: BTreeMap<&'static str, Totals>,
}
impl ByOwner {
    fn add(&mut self, f: &Fact) {
        self.total.add(&f.units);
        if f.billed {
            self.user.add(&f.units)
        } else {
            self.service.add(&f.units)
        }
        self.sources.entry(f.source).or_default().add(&f.units);
    }
    fn sources(&self) -> Vec<Value> {
        self.sources
            .iter()
            .map(|(s, t)| json!({"source":s,"totals":t.totals()}))
            .collect()
    }
}

fn py_string(s: &str) -> String {
    let mut encoded = String::new();
    for c in serde_json::to_string(s).unwrap().chars() {
        if (' '..='~').contains(&c) {
            encoded.push(c)
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                encoded.push_str(&format!("\\u{unit:04x}"))
            }
        }
    }
    encoded
}

// The accounting id is part of the API. Preserve Python's sorted JSON,
// ASCII escaping, whitespace and float exponent spelling for legacy rows.
fn fallback_reference(f: &Fact) -> String {
    let record = f.record();
    let sorted = record
        .as_object()
        .unwrap()
        .iter()
        .collect::<BTreeMap<_, _>>();
    let fields = sorted
        .into_iter()
        .map(|(k, v)| {
            let encoded = match v {
                Value::String(s) => py_string(s),
                Value::Number(n) if n.is_f64() => {
                    let s = format!("{:?}", n.as_f64().unwrap());
                    match s.split_once('e') {
                        Some((mantissa, pow)) => {
                            format!("{mantissa}e{:+03}", pow.parse::<i32>().unwrap())
                        }
                        None => s,
                    }
                }
                _ => v.to_string(),
            };
            format!("{}: {encoded}", py_string(k))
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{{fields}}}")
}

fn append(v: &mut Value, extra: &Value) {
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone())
}

struct Details {
    fact: Fact,
    members: Vec<usize>,
}
struct Unattributed {
    fact: Fact,
    id: String,
    reason: &'static str,
    category: &'static str,
}

#[derive(Default)]
struct Data {
    models: Models,
    selected: ByOwner,
    attributed: Totals,
    unattributed: Totals,
    by_owner: HashMap<String, ByOwner>,
    budgets: HashMap<String, Decimal>,
    categories: BTreeMap<&'static str, Totals>,
    records: Vec<Details>,
    unresolved: Vec<Unattributed>,
}

impl Data {
    fn add(
        &mut self,
        event: Event,
        dir: &Directory,
        view: View,
        source: Option<&str>,
        category: Option<&str>,
    ) {
        let Event {
            fact,
            owner,
            category: event_category,
            reference,
        } = event;
        if view == View::Users && fact.billed {
            if let Some(s) = &owner {
                *self.budgets.entry(s.clone()).or_default() += fact.units.spend
            }
        }
        if source.is_some_and(|s| s != fact.source) {
            return;
        }
        if view == View::Summary {
            self.selected.add(&fact);
            self.models.add(&fact)
        }
        if let Some((subject, members)) = owner
            .as_ref()
            .and_then(|s| dir.members.get(s).map(|m| (s, m)))
        {
            self.attributed.add(&fact.units);
            if view == View::Users {
                self.by_owner.entry(subject.clone()).or_default().add(&fact)
            }
            if view == View::Records {
                self.records.push(Details {
                    fact,
                    members: members.clone(),
                })
            }
        } else {
            self.unattributed.add(&fact.units);
            self.categories
                .entry(event_category)
                .or_default()
                .add(&fact.units);
            if view == View::Unattributed && category.is_none_or(|c| c == event_category) {
                let reference = reference.unwrap_or_else(|| fallback_reference(&fact));
                let id = format!("{:x}", Sha256::digest(reference.as_bytes()))[..24].to_owned();
                self.unresolved.push(Unattributed {
                    fact,
                    id,
                    reason: if owner.is_some() {
                        "identity_not_linked"
                    } else {
                        "missing_identity"
                    },
                    category: event_category,
                })
            }
        }
    }

    fn render(
        mut self,
        dir: Directory,
        window: Window,
        view: View,
        page: usize,
        size: usize,
        category: Option<&str>,
        limit: Decimal,
    ) -> Value {
        let linked = dir.users.iter().filter(|u| u.subject.is_some()).count();
        let coverage = json!({"scope":if dir.complete{"gateway_ledger"}else{"attributed_users"},"includes_unattributed":dir.complete,"attributed_record_count":self.attributed.requests,"unattributed_record_count":self.unattributed.requests});
        let mut response = json!({"period":window.period,"selection":dir.selection,"coverage":coverage,"unattributed_totals":self.unattributed.totals()});
        if view == View::Summary {
            let categories = self
                .categories
                .iter()
                .map(|(c, t)| json!({"category":c,"totals":t.totals()}))
                .collect::<Vec<_>>();
            append(
                &mut response,
                &json!({"user_count":dir.users.len(),"linked_user_count":linked,"unlinked_user_count":dir.users.len()-linked,"models":self.models.render(),"totals":self.selected.total.totals(),"user_totals":self.selected.user.totals(),"service_totals":self.selected.service.totals(),"sources":self.selected.sources(),"attributed_totals":self.attributed.totals(),"unattributed_categories":categories}),
            );
            return response;
        }
        let start = (page - 1).saturating_mul(size);
        let (total, items): (usize, Vec<Value>) = match view {
            View::Users => {
                let total = dir.users.len();
                let empty = ByOwner::default();
                let items=dir.users.into_iter().skip(start).take(size).map(|u|{
                    let subject=u.subject.as_deref().unwrap_or(""); let totals=self.by_owner.get(subject).unwrap_or(&empty);
                    let used=self.budgets.get(subject).copied().unwrap_or_default();
                    let mut item=u.identity;
                    append(&mut item,&json!({"account_status":u.status,"ai_identity_linked":u.subject.is_some(),"budget":if window.today && u.subject.is_some(){budget(limit,used)}else{Value::Null},"totals":totals.total.totals(),"user_totals":totals.user.totals(),"service_totals":totals.service.totals(),"sources":totals.sources()}));
                    item
                }).collect();
                (total, items)
            }
            View::Records => {
                let mut indexed: Vec<_> = self
                    .records
                    .iter()
                    .flat_map(|d| d.members.iter().map(|&i| (&d.fact, &dir.users[i])))
                    .collect();
                indexed.sort_by(|(a, u), (b, v)| {
                    b.started
                        .cmp(&a.started)
                        .then_with(|| u.id.cmp(&v.id))
                        .then_with(|| a.model.cmp(&b.model))
                        .then_with(|| a.provider.cmp(&b.provider))
                        .then_with(|| a.units.tokens.cmp(&b.units.tokens))
                        .then_with(|| money(a.units.spend).total_cmp(&money(b.units.spend)))
                });
                let total = indexed.len();
                let items = indexed
                    .into_iter()
                    .skip(start)
                    .take(size)
                    .map(|(f, u)| {
                        let mut r = f.record();
                        append(&mut r, &u.identity);
                        r
                    })
                    .collect();
                (total, items)
            }
            View::Unattributed => {
                self.unresolved.sort_by(|a, b| {
                    b.fact
                        .started
                        .cmp(&a.fact.started)
                        .then_with(|| a.id.cmp(&b.id))
                });
                response["category"] = json!(category);
                if let Some(c) = category {
                    response["unattributed_totals"] =
                        self.categories.get(c).cloned().unwrap_or_default().totals()
                }
                let total = self.unresolved.len();
                let items=self.unresolved.into_iter().skip(start).take(size).map(|u|{let mut r=u.fact.record();append(&mut r,&json!({"accounting_id":u.id,"attribution_reason":u.reason,"category":u.category}));r}).collect();
                (total, items)
            }
            View::Summary => unreachable!(),
        };
        append(
            &mut response,
            &json!({"page":page,"page_size":size,"total":total,"has_more":start.saturating_add(size)<total,"items":items}),
        );
        response
    }
}

async fn handle(
    State(app): State<Shared>,
    h: HeaderMap,
    Extension(view): Extension<View>,
    Query(q): Query<Params>,
) -> Result<Json<Value>, Response> {
    let a = actor(&app, &h).await.map_err(IntoResponse::into_response)?;
    if !a.manage {
        return Err(ApiError(403, "ai_usage_admin_required").into_response());
    }
    let group = integer(&q, "group_id", None, true)?;
    let user = integer(&q, "user_id", None, true)?;
    let source = choice(
        &q,
        "source",
        &[
            "openwebui",
            "official_document",
            "company_agent",
            "company_ai",
            "unknown",
        ],
    )?;
    let window = window(&app, &q)?;
    let dir = Directory::load(app.db.as_ref().unwrap(), &app, a, group, user, source)
        .await
        .map_err(IntoResponse::into_response)?;
    if view == View::Unattributed && !dir.complete {
        return Err(ApiError(403, "ai_usage_unattributed_forbidden").into_response());
    }
    let category = if view == View::Unattributed {
        choice(
            &q,
            "category",
            &[
                "document_service",
                "identity_not_linked",
                "system_operation",
                "failed_request",
                "missing_identity",
            ],
        )?
    } else {
        None
    };
    let (page, size) = if view == View::Summary {
        (1, 50)
    } else {
        (
            integer(&q, "page", None, false)?.unwrap_or(1) as usize,
            integer(&q, "page_size", Some(100), false)?.unwrap_or(50) as usize,
        )
    };
    let mut data = Data::default();
    collect(&app, &dir, &window, |e| {
        data.add(e, &dir, view, source, category)
    })
    .await
    .map_err(IntoResponse::into_response)?;
    Ok(Json(data.render(
        dir, window, view, page, size, category, app.budget,
    )))
}

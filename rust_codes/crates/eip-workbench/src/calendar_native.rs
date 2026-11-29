//! Stage using the user's Netask session, verify the returned rows against the
//! owned CSV, and search visible lists/details before showing a calendar preview.
use super::*;
use company_netask::calendar_preview;
use document_workflow::calendar_reconciliation::{self, Reviewer};
use document_workflow::{CalendarRow, CsvFormat, HEADERS, calendar_search};

fn bad(msg: &'static str) -> Error {
    Error(400, msg.into())
}

fn fields(row: &CalendarRow) -> Value {
    Value::Object(
        HEADERS
            .iter()
            .zip(row)
            .map(|(k, v)| (k.to_string(), json!(v)))
            .collect(),
    )
}
pub(crate) fn python_json(v: &Value) -> String {
    match v {
        Value::Array(values) => format!(
            "[{}]",
            values
                .iter()
                .map(python_json)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(values) => {
            let mut keys: Vec<_> = values.keys().collect();
            keys.sort();
            format!(
                "{{{}}}",
                keys.into_iter()
                    .map(|k| format!("{}: {}", json!(k), python_json(&values[k])))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        _ => v.to_string(),
    }
}
pub(super) fn key(identity: &str, data: Value) -> String {
    format!(
        "{:x}",
        Sha256::digest(python_json(&json!([identity, data])).as_bytes())
    )
}
fn aliases(identity: &str, line: &str) -> Result<Vec<String>> {
    Ok(calendar_preview::alias_versions(line)
        .map_err(bad)?
        .into_iter()
        .map(|v| key(identity, json!({"import":v})))
        .collect())
}
pub(super) async fn search(session: &Session, lines: Vec<String>) -> Result<Vec<Value>> {
    calendar_search::visible(session, lines)
        .await
        .map_err(|_| Error::invalid("無法完整核對可見的 EIP 行程。"))
}
fn format(name: &str) -> Result<CsvFormat> {
    match name {
        "plain" => Ok(CsvFormat::Plain),
        "netask-urlencoded-v1" => Ok(CsvFormat::NetaskUrlencodedV1),
        _ => Err(Error::invalid("不支援的 CSV 編碼。")),
    }
}
pub(super) async fn verified(
    journal: &document_workflow::calendar_journal::Journal,
    session: &Session,
    bytes: &[u8],
    encoding: CsvFormat,
) -> Result<Vec<Value>> {
    let parsed = document_workflow::parse_with_origins(bytes, encoding, None)
        .map_err(|_| Error::invalid("行事曆 CSV 格式或內容無效。"))?;
    let rows = parsed.iter().map(|(r, _)| r.clone()).collect::<Vec<_>>();
    let wire = document_workflow::transport_csv(&rows)
        .map_err(|_| Error::invalid("行事曆 CSV 格式無效。"))?;
    let staged = session
        .stage_calendar(&wire)
        .await
        .map_err(|_| Error::host())?;
    if staged.len() != rows.len() {
        return Err(bad("EIP 解析筆數與 CSV 不符，已停止匯入。"));
    }
    let mut prior = vec![];
    let mut events = vec![];
    let mut groups = vec![];
    for ((row, src), remote) in parsed.into_iter().zip(staged) {
        let mut object = fields(&row);
        let clock = calendar_search::clocks(&row).map_err(|_| bad("CSV 時間無效。"))?;
        let old = src
            .as_ref()
            .map(|r| {
                object["_source_interval"] = fields(r);
                calendar_search::clocks(r)
            })
            .transpose()
            .map_err(|_| bad("CSV 時間無效。"))?;
        let cells = remote
            .as_array()
            .ok_or_else(Error::host)?
            .iter()
            .map(|v| match v {
                Value::String(s) => Ok(s.clone()),
                Value::Number(n) => Ok(n.to_string()),
                Value::Null => Ok(String::new()),
                _ => Err(Error::host()),
            })
            .collect::<Result<Vec<_>>>()?;
        let (line, previous) = calendar_preview::candidates(
            &object,
            cells,
            session.identity(),
            (&clock.0, &clock.1),
            old.as_ref().map(|(a, b)| (a.as_str(), b.as_str())),
        )
        .map_err(bad)?;
        if let Some(previous) = previous {
            prior.extend(aliases(session.identity(), &previous)?);
        }
        let mut names = aliases(session.identity(), &line)?;
        let facts = calendar_search::stable_alias(session.identity(), &line).map_err(bad)?;
        if !facts.is_null() {
            names.push(key(
                session.identity(),
                json!({"calendar_event_facts":facts}),
            ));
        }
        let mut seen = HashSet::new();
        names.retain(|v| seen.insert(v.clone()));
        groups.push(names.clone());
        events.push(json!({"line":line,"row":object,"aliases":names}));
    }
    let all = prior
        .iter()
        .cloned()
        .chain(groups.iter().flatten().cloned())
        .collect::<Vec<_>>();
    let states = journal.statuses(&all)
        .await
        .map_err(|_| Error::host())?;
    Ok(calendar_preview::keys(groups, &states, &prior, true)
        .map_err(bad)?
        .into_iter()
        .map(|(i, k)| {
            let mut e = events[i].take();
            e["key"] = json!(k);
            e
        })
        .collect())
}
async fn file(
    app: &App,
    h: &HeaderMap,
    owner: &str,
    id: &str,
) -> Result<(Value, Vec<u8>, CsvFormat)> {
    let (m, data) = app.file_bytes(h, owner, id, 4 * 1024 * 1024).await?;
    if !m["filename"]
        .as_str()
        .is_some_and(|s| s.to_lowercase().ends_with(".csv"))
    {
        return Err(Error::invalid("請選擇自己擁有的行事曆 CSV。"));
    }
    let encoding = format(m["meta"]["calendar_csv_format"].as_str().unwrap_or("plain"))?;
    Ok((m, data, encoding))
}
pub(super) async fn local_csv(
    app: &App,
    owner: &str,
    id: &str,
) -> Result<(Value, Vec<u8>, CsvFormat)> {
    let (m, bytes) = crate::document_jobs::local_outputs::read(app, owner, id).await?;
    if bytes.len() > 4 * 1024 * 1024
        || !m["filename"]
            .as_str()
            .is_some_and(|s| s.to_lowercase().ends_with(".csv"))
        || m["meta"]["file_hash"] != format!("{:x}", Sha256::digest(&bytes))
    {
        return Err(Error::stale());
    }
    let encoding = format(m["meta"]["calendar_csv_format"].as_str().unwrap_or("plain"))?;
    Ok((m, bytes, encoding))
}
pub(super) async fn draft(
    app: &App,
    h: &HeaderMap,
    owner: &str,
    link: &Link,
    source: &Value,
    pin: Option<&Artifact>,
) -> Result<Value> {
    let session = app.live.current(app, owner, link).await?;
    let mut file_pin = Value::Null;
    let (raw, encoding) = if let Some(pin) = pin {
        if link.binding.as_deref() != Some(&pin.revision) {
            return Err(bad("EIP 綁定已變更；舊帳號的行事曆不能匯入新帳號。"));
        }
        let body = STANDARD
            .decode(source["encoded"].as_str().ok_or_else(Error::host)?)
            .map_err(|_| Error::host())?;
        let encoding = format(source["csv_format"].as_str().ok_or_else(Error::host)?)?;
        let decoded_size = document_workflow::decoded_csv_size(&body, encoding)
            .map_err(|_| Error::invalid("行事曆 CSV 格式或內容無效。"))?;
        if decoded_size > 1_048_576 {
            return Err(Error::invalid("CSV 超過 1 MiB。"));
        }
        (body, encoding)
    } else {
        let id = source["file_id"].as_str().ok_or_else(Error::host)?;
        let (metadata, body, encoding) = file(app, h, owner, id).await?;
        file_pin = json!({"id":id,"sha":format!("{:x}",Sha256::digest(&body)),"sources":metadata["meta"]["eip_group_source_ids"]});
        (body, encoding)
    };
    let mut events = verified(&app.calendar.journal, &session, &raw, encoding).await?;
    replay(app, Some(h), owner, &session, &file_pin, &mut events).await?;
    lookup(app, &session, &mut events, pin.is_none()).await?;
    let check = || app.live.current(app, owner, link);
    resolve_events(&mut events, None, &check).await?;
    app.live.current(app, owner, link).await?;
    let account = app.live.view(app, owner).await?["account"].clone();
    let mut items = vec![];
    for event in &mut events {
        let mut row = event["row"].clone();
        row.as_object_mut()
            .ok_or_else(Error::host)?
            .retain(|k, _| !k.starts_with('_'));
        let mut item = json!({"row":row,"status":event["status"]});
        if pin.is_none() {
            item["reason"] = json!(event["match"]["reason"].as_str().unwrap_or(""));
        }
        items.push(item);
        event["file_pin"] = file_pin.clone();
    }
    let mut result = json!({"events":items,"prepared":events,"account":account});
    if pin.is_some() {
        result["notice"] = json!(
            "僅匯入本人 EIP 私人行事曆、不分享不寄信；工時、回報狀況、完成度不會寫入。預覽 10 分鐘有效。"
        );
    } else {
        result["visibility"] =
            json!("新增行程僅限目前 EIP 帳號本人（不分享、不寄信）；既有行程維持原設定");
        result["limitations"] = json!(
            "EIP 現有 CSV 匯入介面不讀取 Work Hour、Report Status、Completed；自訂欄位含逗號或換行時會停止匯入。"
        );
    }
    Ok(result)
}
async fn lookup(app: &App, session: &Session, events: &mut [Value], visible: bool) -> Result<()> {
    let groups: Vec<Vec<String>> = events
        .iter()
        .map(|e| serde_json::from_value(e["aliases"].clone()).map_err(|_| Error::host()))
        .collect::<Result<_>>()?;
    let keys = groups.iter().flatten().cloned().collect::<Vec<_>>();
    let states = app
        .calendar
        .journal
        .statuses(&keys)
        .await
        .map_err(|_| Error::host())?;
    for e in events.iter_mut() {
        e["status"] = json!("new");
        e["match"] = Value::Null;
    }
    for (i, k) in calendar_preview::keys(groups, &states, &[], false).map_err(bad)? {
        events[i]["key"] = json!(k);
        events[i]["status"] = json!(states[&k]);
    }
    if visible {
        let pending = events
            .iter_mut()
            .filter(|e| e["status"] == "new")
            .collect::<Vec<_>>();
        let lines = pending
            .iter()
            .map(|e| {
                e["line"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(Error::host)
            })
            .collect::<Result<_>>()?;
        let matches = search(session, lines).await?;
        if matches.len() != pending.len() {
            return Err(Error::host());
        }
        for (e, m) in pending.into_iter().zip(matches) {
            e["status"] = m["status"].clone();
            e["match"] = m;
        }
    }
    Ok(())
}

async fn resolve_matches<F, Fut>(
    matches: &mut [Value],
    reviewer: Option<&Reviewer<'_>>,
    allowed: &F,
) -> Result<()>
where
    F: Fn() -> Fut + Sync,
    Fut: Future<Output = Result<Arc<Session>>> + Send,
{
    calendar_reconciliation::resolve(matches, reviewer, || async {
        allowed()
            .await
            .map(|_| ())
            .map_err(|_| "文件或行事曆使用權已變更。".into())
    })
    .await
    .map_err(|_| bad("相似行程的證據核對未完成，請人工核對。"))
}

async fn resolve_events<F, Fut>(
    events: &mut [Value],
    reviewer: Option<&Reviewer<'_>>,
    allowed: &F,
) -> Result<()>
where
    F: Fn() -> Fut + Sync,
    Fut: Future<Output = Result<Arc<Session>>> + Send,
{
    let conflicts = events
        .iter_mut()
        .filter(|e| e["status"] == "conflict")
        .collect::<Vec<_>>();
    let mut matches = conflicts
        .iter()
        .map(|e| e["match"].clone())
        .collect::<Vec<_>>();
    resolve_matches(&mut matches, reviewer, allowed).await?;
    for (event, result) in conflicts.into_iter().zip(matches) {
        event["status"] = result["status"].clone();
        event["match"] = result;
    }
    Ok(())
}

fn project(desc: &str) -> String {
    use std::sync::LazyLock;
    use unicode_normalization::UnicodeNormalization;
    static HEADING: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?m)^工程名稱\s*[:：]\s*([^\r\n]+?)\s*$").unwrap());
    static PREFIX: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^\d{1,3}\s*[-－]\s*").unwrap());
    if desc.chars().count() > 20000 {
        return String::new();
    }
    let mut names = HEADING.captures_iter(desc).filter_map(|m| {
        let v = m.get(1)?.as_str().trim();
        (!v.is_empty() && !v.chars().any(|c| c < ' ')).then_some(v)
    });
    let Some(name) = names.next() else {
        return String::new();
    };
    if names.next().is_some() {
        return String::new();
    }
    let name = name
        .nfkc()
        .filter(|c| !matches!(c, '\u{200b}' | '\u{feff}'))
        .collect::<String>();
    PREFIX.replace(name.trim(), "").split_whitespace().collect()
}
fn slot(row: &Value) -> Result<Vec<String>> {
    let mut cells: CalendarRow = Default::default();
    for (k, value) in HEADERS.iter().zip(&mut cells) {
        *value = row[*k].as_str().ok_or_else(Error::host)?.into();
    }
    let (a, b) = calendar_search::clocks(&cells).map_err(|_| Error::host())?;
    Ok(vec![
        cells[2].replace('/', "-"),
        a,
        cells[5].replace('/', "-"),
        b,
        cells[9].clone(),
        project(&cells[11]),
    ])
}
fn ascii_json_array(words: &[String]) -> String {
    let json = python_json(&json!(words));
    let mut result = String::new();
    for c in json.chars() {
        if c.is_ascii() {
            result.push(c);
        } else {
            for u in c.encode_utf16(&mut [0; 2]) {
                result.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    result
}
pub(super) async fn replay(
    app: &App,
    h: Option<&HeaderMap>,
    owner: &str,
    s: &Session,
    pin: &Value,
    events: &mut [Value],
) -> Result<()> {
    let sources = &pin["sources"];
    if sources.is_null() || sources.as_array().is_some_and(Vec::is_empty) {
        return Ok(());
    }
    let ids = sources
        .as_array()
        .ok_or_else(|| bad("CSV 來源群組無效。"))?;
    let mut ids = ids
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| bad("CSV 來源群組無效。"))
        })
        .collect::<Result<Vec<_>>>()?;
    ids.sort();
    ids.dedup();
    let mut prints = Vec::new();
    for id in &ids {
        let m = match h {
            Some(headers) => app.owned_file(headers, owner, id).await?,
            None => {
                let (metadata, bytes) =
                    crate::document_jobs::local_outputs::read(app, owner, id).await?;
                if metadata["meta"]["file_hash"] != format!("{:x}", Sha256::digest(&bytes)) {
                    return Err(bad("公文來源已變更，請重新核對。"));
                }
                metadata
            }
        };
        prints.push(
            m["meta"]["file_hash"]
                .as_str()
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("file:{id}")),
        );
    }
    prints.sort();
    let scope = format!("{:x}", Sha256::digest(ascii_json_array(&prints).as_bytes()));

    let identity = s.identity();
    let batch = key(identity, json!({"source_batch":scope}));
    let slots = events
        .iter()
        .map(|e| slot(&e["row"]))
        .collect::<Result<Vec<_>>>()?;
    let signature = |v: &Vec<String>| key(identity, json!({"source":scope,"slot":v}));
    let keys: Vec<_> = slots.iter().map(&signature).collect();
    let mut sorted = keys.clone();
    sorted.sort();
    sorted.dedup();
    if sorted.len() != keys.len() {
        return Err(bad("同一來源含相同時段與工程的多筆候選，請先核對。"));
    }
    let manifest = key(identity, json!({"slots":sorted}));
    if app
        .calendar
        .journal
        .source_manifest(&batch)
        .await
        .map_err(|_| Error::host())?
        .is_some_and(|m| m != manifest)
    {
        return Err(bad("來源時段或工程與前次匯入不同，請先核對。"));
    }
    let db = app.webui.as_ref().ok_or_else(Error::host)?;
    // Exact source set and cardinality; never use caller-supplied storage paths or metadata.
    let prior:Vec<String>=sqlx::query_scalar("SELECT id FROM file WHERE user_id=$1 AND id<>$2 AND filename ILIKE '%.csv' AND jsonb_typeof(meta::jsonb->'eip_group_source_ids')='array' AND (meta::jsonb->'eip_group_source_ids')@>to_jsonb($3::text[]) AND (meta::jsonb->'eip_group_source_ids')<@to_jsonb($3::text[]) AND jsonb_array_length(CASE WHEN jsonb_typeof(meta::jsonb->'eip_group_source_ids')='array' THEN meta::jsonb->'eip_group_source_ids' ELSE '[]'::jsonb END)=cardinality($3)").bind(owner).bind(pin["id"].as_str().ok_or_else(Error::host)?).bind(&ids).fetch_all(db).await.map_err(|_|Error::host())?;
    let mut adopted = HashMap::<String, Vec<String>>::new();
    for id in prior {
        let (_, bytes, fmt) = match h {
            Some(headers) => file(app, headers, owner, &id).await?,
            None => local_csv(app, owner, &id).await?,
        };
        for old in verified(&app.calendar.journal, s, &bytes, fmt).await? {
            let names: Vec<String> =
                serde_json::from_value(old["aliases"].clone()).map_err(|_| Error::host())?;
            let known = app
                .calendar
                .journal
                .statuses(&names)
                .await
                .map_err(|_| Error::host())?;
            if known.is_empty() {
                continue;
            }
            let value = slot(&old["row"])?;
            let mut k = signature(&value);
            if !keys.contains(&k) && value[5].is_empty() {
                let similar: Vec<_> = slots
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| v[..5] == value[..5])
                    .map(|(i, _)| i)
                    .collect();
                if let [i] = similar.as_slice() {
                    k = keys[*i].clone();
                }
            }
            if !keys.contains(&k) {
                return Err(bad("舊 CSV 已有匯入紀錄且時程不一致，請人工核對。"));
            }
            adopted
                .entry(k)
                .or_default()
                .extend(names.into_iter().filter(|k| known.contains_key(k)));
        }
    }
    for (e, k) in events.iter_mut().zip(keys) {
        let names = e["aliases"].as_array_mut().ok_or_else(Error::host)?;
        for added in std::iter::once(k.clone()).chain(adopted.remove(&k).into_iter().flatten()) {
            if !names.iter().any(|n| n == &added) {
                names.push(json!(added));
            }
        }
        e["key"] = json!(k);
        e["source_batch"] = json!([batch, manifest]);
    }
    Ok(())
}

fn names(event: &Value) -> Result<Vec<String>> {
    serde_json::from_value(event["aliases"].clone()).map_err(|_| Error::host())
}
pub(super) async fn commit(
    app: &App,
    h: &HeaderMap,
    owner: &str,
    link: &Link,
    preview: &Preview,
) -> Result<Value> {
    let _gate = app.calendar.write_gate.lock().await;
    let _owner = app.live.lock(owner).lock().await;
    let _lock = app
        .calendar
        .journal
        .write_lock()
        .await
        .map_err(|_| Error::host())?;
    let file_pin = preview
        .events
        .get(0)
        .map(|e| &e["file_pin"])
        .filter(|p| !p.is_null());
    let allowed = || async {
        if app.owner(h).await? != owner || preview.expires <= now() {
            return Err(Error::stale());
        }
        if let Some(pin) = &preview.artifact {
            if link.binding.as_deref() != Some(pin.revision.as_str()) {
                return Err(Error::stale());
            }
            let (r, _) = artifact(app, owner, &pin.id).await?;
            if r.revision != pin.revision || r.sha != pin.sha {
                return Err(Error::stale());
            }
        }
        if let Some(pin) = file_pin {
            let id = pin["id"].as_str().ok_or_else(Error::host)?;
            let (m, bytes, _) = file(app, h, owner, id).await?;
            if pin["sha"] != format!("{:x}", Sha256::digest(&bytes))
                || m["meta"]["eip_group_source_ids"] != pin["sources"]
            {
                return Err(bad("CSV 版本已變更，請重新預覽。"));
            }
            if let Some(ids) = pin["sources"].as_array() {
                for id in ids {
                    app.owned_file(h, owner, id.as_str().ok_or_else(Error::host)?)
                        .await?;
                }
            }
        }
        app.live.current(app, owner, link).await
    };
    let s = allowed().await?;
    let mut events = preview.events.as_array().ok_or_else(Error::host)?.clone();
    if let Some(pin) = file_pin {
        let before = events
            .iter()
            .map(|e| e["source_batch"].clone())
            .collect::<Vec<_>>();
        replay(app, Some(h), owner, &s, pin, &mut events).await?;
        if !events
            .iter()
            .zip(before)
            .all(|(e, prior)| e["source_batch"] == prior)
        {
            return Err(bad("原始來源已變更，請重新預覽。"));
        }
    }
    let result = write_verified(app, &s, &mut events, &allowed, None).await?;
    Ok(result)
}

/// Called with the common PostgreSQL writer lock, for both manual and automatic imports.
pub(super) async fn write_verified<F, Fut>(
    app: &App,
    s: &Session,
    events: &mut [Value],
    allowed: &F,
    reviewer: Option<&Reviewer<'_>>,
) -> Result<Value>
where
    F: Fn() -> Fut + Sync,
    Fut: Future<Output = Result<Arc<Session>>> + Send,
{
    let event_keys = events
        .iter()
        .map(names)
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    let guard_cleanup = || async { allowed().await.map(|_| ()) };
    super::cleanup_locked(app, s, Some(&event_keys), &guard_cleanup).await?;
    let managed = app
        .catalog
        .managed_for_keys(s.identity(), event_keys)
        .await
        .map_err(|_| Error::host())?;
    // Re-read the owner's surviving managed events after possible supersession.
    // An externally edited, missing or ambiguous record must stop a new write.
    let managed_lines = managed
        .iter()
        .map(|r| {
            r["value"]["line"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(Error::host)
        })
        .collect::<Result<Vec<_>>>()?;
    let mut managed_matches = search(s, managed_lines).await?;
    resolve_matches(&mut managed_matches, reviewer, allowed).await?;
    for (record, m) in managed.iter().zip(managed_matches) {
        let id = record["event_id"].as_str().ok_or_else(Error::host)?;
        if m["status"] != "existing" || m["receipt"]["event_id"] != id {
            return Err(Error(
                409,
                "先前的行程需執行管理紀錄核對，請先人工核對。".into(),
            ));
        }
        let mut raw = s.visible_detail_rows(id).await.map_err(|_| Error::host())?;
        let token = raw
            .get_mut(0)
            .and_then(|r| r.get_mut(1))
            .ok_or_else(Error::host)?;
        *token = json!("");
        if raw != record["value"]["detail"] {
            return Err(Error(409, "先前的行程已變更，請先核對。".into()));
        }
    }
    lookup(app, s, events, true).await?;
    resolve_events(events, reviewer, allowed).await?;
    let guard = |events: &[Value]| -> Result<()> {
        if events.iter().any(|e| e["status"] == "unknown") {
            return Err(bad("先前匯入結果不明，請到 EIP 核對。"));
        }
        if events
            .iter()
            .any(|e| !matches!(e["status"].as_str(), Some("new" | "existing" | "done")))
        {
            return Err(bad("EIP 已有相似行程，請先人工核對。"));
        }
        Ok(())
    };
    guard(events)?;
    allowed().await?;
    for e in events.iter() {
        if let Some(p) = e["source_batch"].as_array() {
            if !app
                .calendar
                .journal
                .reserve_source(
                    p.first().and_then(Value::as_str).ok_or_else(Error::host)?,
                    p.get(1).and_then(Value::as_str).ok_or_else(Error::host)?,
                )
                .await
                .map_err(|_| Error::host())?
            {
                return Err(bad("來源行程清單已變更。"));
            }
        }
    }
    if reviewer.is_some() {
        super::automatic::prepare_projects(s, events).await?;
    }
    let mut created = 0;
    let mut skipped = 0;
    for e in events.iter_mut() {
        allowed().await?;
        if created > 0 && e["status"] != "done" {
            lookup(app, s, std::slice::from_mut(e), true).await?;
            resolve_events(std::slice::from_mut(e), reviewer, allowed).await?;
            guard(std::slice::from_ref(e))?;
            allowed().await?;
        }
        let keys = names(e)?;
        let id = e["key"].as_str().ok_or_else(Error::host)?;
        let line = e["line"].as_str().ok_or_else(Error::host)?;
        match app
            .calendar
            .journal
            .reserve_event(keys.clone())
            .await
            .map_err(|_| Error::host())?
            .as_str()
        {
            "done" => {
                if reviewer.is_some() {
                    let known = app
                        .calendar
                        .journal
                        .recorded_events(&keys)
                        .await
                        .map_err(|_| Error::host())?;
                    let mut visible = search(s, vec![line.to_owned()]).await?;
                    resolve_matches(&mut visible, reviewer, allowed).await?;
                    let live = visible
                        .first()
                        .filter(|m| {
                            m["status"] == "existing" && m["receipt"]["detail_verified"] == true
                        })
                        .and_then(|m| m["receipt"]["event_id"].as_str())
                        .ok_or_else(|| bad("既有行程無法核對，請到 EIP 確認。"))?;
                    match known.as_slice() {
                        [original] if original == live => {}
                        [original] => {
                            let detail = s
                                .visible_detail_rows(live)
                                .await
                                .map_err(|_| Error::host())?;
                            if !app
                                .catalog
                                .verified_replacement(s.identity(), original, detail)
                                .await
                                .map_err(|_| Error::host())?
                            {
                                return Err(bad("既有行程與收條不一致，請到 EIP 確認。"));
                            }
                        }
                        _ => return Err(bad("既有行程與收條不一致，請到 EIP 確認。")),
                    }
                    e["existing_event_id"] = json!(live);
                }
                skipped += 1;
                continue;
            }
            "reserved" => {}
            _ => return Err(bad("先前匯入結果不明，請到 EIP 核對。")),
        }
        let remote = if e["status"] == "existing" {
            if e["match"]["receipt"]["detail_verified"] != true {
                return Err(Error::host());
            }
            skipped += 1;
            e["match"]["receipt"]["event_id"]
                .as_str()
                .ok_or_else(Error::host)?
                .to_owned()
        } else {
            let managed = calendar_search::managed_title(
                e["row"]["Subject"].as_str().ok_or_else(Error::host)?,
            );
            if managed {
                app.catalog
                    .begin_managed_creation(s.identity(), id)
                    .await
                    .map_err(|_| Error::host())?;
            }
            allowed().await?;
            let (remote, detail) = s
                .create_private_event(line)
                .await
                .map_err(|_| bad("已送出行程，結果需要人工核對；不會重送。"))?;
            if managed {
                app.catalog
                    .register_managed_creation(
                        s.identity(),
                        &remote,
                        id,
                        line,
                        detail,
                        keys.clone(),
                    )
                    .await
                    .map_err(|_| Error::host())?;
            }
            created += 1;
            remote
        };
        if e["status"] == "existing" {
            e["existing_event_id"] = json!(&remote);
        } else {
            e["receipt"] = json!({"event_id": &remote, "detail_verified":true});
        }
        app.calendar
            .journal
            .done(&keys, Some(&remote))
            .await
            .map_err(|_| Error::host())?;
    }
    Ok(json!({"created":created,"skipped":skipped}))
}

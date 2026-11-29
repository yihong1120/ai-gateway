//! Private EIP query receipts and source handles are bound to owner, workspace and EIP generation.
use super::{json_text, Error};
fn invalid() -> Error {
    Error::Denied("invalid_arguments", "工具參數格式或範圍不符。")
}
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

const SOURCE: Error = Error::Denied("resource_unavailable", "EIP 來源與目前本人綁定或工作不符。");
const MAX: usize = 18_000;
const PLACEHOLDER: &str = "00000000000000000000000000000000";

impl From<company_netask::Error> for Error {
    fn from(e: company_netask::Error) -> Self {
        use company_netask::Error as N;
        match e {
            N::Invalid => invalid(),
            N::Binding | N::Authentication => SOURCE,
            N::Limit => Error::Denied("result_too_large", "EIP 結果超過大小上限，請縮小範圍。"),
            N::Unavailable | N::Configuration => Error::Unavailable,
        }
    }
}
pub type GrantCheck<'a> = futures::future::BoxFuture<'a, Result<(), Error>>;
pub trait Grant: Sync {
    fn check<'a>(&'a self, db: &'a mut PgConnection, revision: &'a str) -> GrantCheck<'a>;
}
pub struct Scope<'a> {
    pub db: &'a PgPool,
    pub accounts: &'a company_netask::AccountStore,
    pub schema: &'a str,
    pub owner: &'a str,
    pub id: &'a str,
    pub rev: String,
    pub grant: &'a dyn Grant,
}
impl Scope<'_> {
    async fn source(&self, handle: &str, kind: &str) -> Result<Value, Error> {
        let raw:Option<String>=sqlx::query_scalar("SELECT payload FROM eip_sources WHERE owner=$1 AND job=$2 AND handle=$3 AND revision=$4").bind(self.owner).bind(self.id).bind(handle).bind(&self.rev).fetch_optional(self.db).await?;
        let value: Value = serde_json::from_str(&raw.ok_or(SOURCE)?).map_err(|_| SOURCE)?;
        if value["kind"].as_str().unwrap_or("document") != kind {
            return Err(SOURCE);
        }
        Ok(value)
    }
    async fn remember(&self, db: &mut PgConnection, payload: &Value) -> Result<String, Error> {
        let handle = Uuid::new_v4().simple().to_string();
        sqlx::query(
            "INSERT INTO eip_sources(owner,job,handle,revision,payload) VALUES($1,$2,$3,$4,$5)",
        )
        .bind(self.owner)
        .bind(self.id)
        .bind(&handle)
        .bind(&self.rev)
        .bind(payload.to_string())
        .execute(db)
        .await?;
        Ok(handle)
    }
    async fn remote(&self) -> Result<company_netask::Session, Error> {
        Ok(self.accounts.session(self.owner, &self.rev).await?)
    }
    async fn recheck(&self, db: &mut PgConnection) -> Result<(), Error> {
        self.grant.check(db, &self.rev).await
    }
}
fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str, Error> {
    v[key].as_str().ok_or(SOURCE)
}
fn hash(data: &str) -> String {
    format!("{:x}", Sha256::digest(data))
}
async fn reserve(
    db: &PgPool,
    scope: &Scope<'_>,
    key: &str,
    name: &str,
    args: &Value,
) -> Result<Option<Value>, Error> {
    let mut tx = db.begin().await?;
    let lock = Sha256::digest(format!(
        "{}:job:{}",
        scope.schema,
        super::ascii_json(&json!([scope.owner, scope.id]).to_string())
    ));
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(i64::from_be_bytes(lock[..8].try_into().unwrap()))
        .execute(&mut *tx)
        .await?;
    scope.recheck(&mut tx).await?;
    let digest = hash(&json_text(args));
    let prior: Option<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT name,args_hash,result FROM tool_receipts WHERE owner=$1 AND job=$2 AND call_id=$3",
    )
    .bind(scope.owner)
    .bind(scope.id)
    .bind(key)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((t, h, result)) = prior {
        if t != name || digest != h || result.is_none() {
            return Err(Error::Denied(
                "outcome_unknown",
                "先前工具結果不明或參數改變，已停止重送。",
            ));
        }
        return serde_json::from_str(&result.unwrap())
            .map(Some)
            .map_err(|_| Error::Unavailable);
    }
    let groups: &[&str] = if name == "eip_read_attachment" {
        &["eip_read_attachment"]
    } else {
        &[
            "eip_query",
            "eip_attachments",
            "eip_calendar_query",
            "eip_calendar_detail",
        ]
    };
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tool_receipts WHERE owner=$1 AND job=$2 AND name=ANY($3)",
    )
    .bind(scope.owner)
    .bind(scope.id)
    .bind(groups)
    .fetch_one(&mut *tx)
    .await?;
    if count >= 24 {
        return Err(Error::Denied("operation_limit", "已達本工作工具呼叫上限。"));
    }
    sqlx::query("INSERT INTO tool_receipts(owner,job,call_id,name,args_hash,result) VALUES($1,$2,$3,$4,$5,NULL)").bind(scope.owner).bind(scope.id).bind(key).bind(name).bind(digest).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(None)
}
async fn calendar_page(
    scope: &Scope<'_>,
    db: &mut PgConnection,
    args: &Value,
    rows: &Value,
    prior: Option<&Value>,
) -> Result<Value, Error> {
    let list = rows.as_array().ok_or(SOURCE)?;
    let offset = prior
        .map(|p| p["offset"].as_u64().map(|n| n as usize).ok_or(SOURCE))
        .transpose()?
        .unwrap_or(0);
    if offset > list.len() {
        return Err(SOURCE);
    }
    let mut out = json!({"source":"eip_calendar","events":[],"count":list.len(),"total_count":list.len(),"next_page_handle":PLACEHOLDER,"scope":{"start":args["start"],"end":args["end"],"visibility":"personal_and_shared","timezone":"Asia/Taipei"},"notice":"行事曆清單，尚未讀取詳情或附件。用單筆 handle 查詳情；有 next_page_handle 可續讀，未讀完時不可宣稱已檢視全部。重複／跨日事項可能分日列出。未新增或修改行程。"});
    let mut size = json_text(&out).chars().count();
    let mut events = vec![];
    for row in &list[offset..] {
        let mut public = row.clone();
        public.as_object_mut().ok_or(SOURCE)?.remove("id");
        public["handle"] = json!(PLACEHOLDER);
        let extra = json_text(&public).chars().count() + if events.is_empty() { 0 } else { 2 };
        if size + extra > MAX {
            break;
        }
        let mut private = row.clone();
        private["kind"] = json!("calendar_event");
        public["handle"] = json!(scope.remember(db, &private).await?);
        events.push(public);
        size += extra;
    }
    out["count"] = json!(events.len());
    out["next_page_handle"] = if offset + events.len() < list.len() {
        if events.is_empty() {
            return Err(Error::Denied(
                "result_too_large",
                "單筆 EIP 行程超過結果大小上限。",
            ));
        }
        let id = match prior {
            Some(p) => field(p, "snapshot")?.to_owned(),
            None => {
                scope
                    .remember(db, &json!({"kind":"calendar_snapshot","rows":list}))
                    .await?
            }
        };
        let p = json!({"kind":"calendar_page","window":[args["start"],args["end"]],"snapshot":id,"offset":offset+events.len()});
        json!(scope.remember(db, &p).await?)
    } else {
        Value::Null
    };
    out["events"] = json!(events);
    Ok(out)
}
fn escaped(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]")
}
async fn document(scope: &Scope<'_>, args: &Value) -> Result<Value, Error> {
    let h = field(args, "handle")?;
    let rec = scope.source(h, "document").await?;
    let remote = scope.remote().await?;
    let detail = remote
        .document_detail(field(&rec, "id")?, field(&rec, "folder")?)
        .await?;
    let name = match field(&rec, "folder")? {
        "inbox" => "等待我處理的文件",
        "sign" => "簽核紀錄",
        "notify" => "通知紀錄",
        "sent" => "我送出的簽核",
        _ => return Err(SOURCE),
    };
    let atts=detail["attachments"].as_array().ok_or(SOURCE)?.iter().enumerate().map(|(i,v)|json!({"name":v["name"],"url":format!("/agents/eip/{}/{h}/attachments/{i}",scope.id)})).collect::<Vec<_>>();
    Ok(
        json!({"subject":rec["subject"],"date":rec["date"],"folder_name":name,"due_date":rec["due_date"].as_str().unwrap_or(""),"flow_number":rec["flow_number"].as_str().unwrap_or(""),"status":rec["status"].as_str().unwrap_or(""),"fields":detail["fields"],"attachments":atts}),
    )
}

pub async fn execute(
    scope: Scope<'_>,
    name: &str,
    args: &Value,
    receipt_id: Option<&str>,
) -> Result<Value, Error> {
    let id = scope.id;
    let mut db = scope.db.acquire().await?;
    scope.recheck(&mut db).await?;
    drop(db);
    if name == "eip_read_attachment" {
        return read_attachment(&scope, args).await;
    }
    if name == "eip_document_read" {
        return document(&scope, args).await;
    }
    let mut args = args.clone();
    if name == "eip_query" && args.get("page").is_none() {
        args["page"] = json!(0)
    }
    if name == "eip_calendar_query" && args["page_handle"].is_null() {
        args.as_object_mut().ok_or(invalid())?.remove("page_handle");
    }
    let mut plain = args.clone();
    plain.as_object_mut().ok_or(invalid())?.remove("workspace");
    let mut key = format!("mcp:{}", hash(&super::canonical(&json!([name, plain]))));
    let source = match name {
        "eip_attachments" => Some(scope.source(field(&args, "handle")?, "document").await?),
        "eip_calendar_detail" => {
            let h = field(&args, "handle")?;
            key = format!("eip_calendar_detail:{h}");
            Some(scope.source(h, "calendar_event").await?)
        }
        "eip_calendar_query" if args["page_handle"].is_string() => {
            let h = field(&args, "page_handle")?;
            let p = scope.source(h, "calendar_page").await?;
            if p["window"] != json!([args["start"], args["end"]]) {
                return Err(invalid());
            }
            key = format!("eip_calendar_page:{h}");
            Some(p)
        }
        _ => None,
    };
    if let Some(id) = receipt_id {
        key = id.to_owned();
    }
    if matches!(name, "eip_query" | "eip_calendar_query") {
        let a = field(&args, "start")?;
        let b = field(&args, "end")?;
        let parse =
            |s: &str| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| invalid());
        let (start, end) = (parse(a)?, parse(b)?);
        if a.len() != 10
            || b.len() != 10
            || start.to_string() != a
            || end.to_string() != b
            || !(0..=if name == "eip_query" { 366 } else { 92 }).contains(&(end - start).num_days())
        {
            return Err(invalid());
        }
    }
    if let Some(cached) = reserve(scope.db, &scope, &key, name, &args).await? {
        return Ok(cached);
    }
    let data = match name {
        "eip_query" => {
            scope
                .remote()
                .await?
                .documents(
                    field(&args, "folder")?,
                    Some(field(&args, "start")?),
                    Some(field(&args, "end")?),
                    args["page"].as_u64().ok_or(invalid())? as u16,
                )
                .await?
        }
        "eip_attachments" => {
            let record = source.as_ref().ok_or(SOURCE)?;
            scope
                .remote()
                .await?
                .document_detail(field(record, "id")?, field(record, "folder")?)
                .await?
        }
        "eip_calendar_detail" => {
            scope
                .remote()
                .await?
                .calendar_detail(field(source.as_ref().ok_or(SOURCE)?, "id")?)
                .await?
        }
        "eip_calendar_query" => match &source {
            Some(p) => scope
                .source(field(p, "snapshot")?, "calendar_snapshot")
                .await?["rows"]
                .clone(),
            None => {
                scope
                    .remote()
                    .await?
                    .calendar(field(&args, "start")?, field(&args, "end")?)
                    .await?
            }
        },
        _ => return Err(invalid()),
    };
    let mut tx = scope.db.begin().await?;
    scope.recheck(&mut tx).await?;
    let result = match name {
        "eip_query" => {
            let rows = data.as_array().filter(|r| r.len() <= 20).ok_or(SOURCE)?;
            let mut docs = vec![];
            for row in rows {
                let handle = scope.remember(&mut tx, row).await?;
                let url = format!("/agents/eip/{id}/{handle}");
                let label = escaped(field(row, "subject")?);
                docs.push(json!({"handle":handle,"subject":row["subject"],"date":row["date"],"folder":row["folder"],"view_url":url,"view_link":format!("[{label}]({url})")}));
            }
            json!({"documents":docs,"page":args["page"],"has_more":rows.len()==20,"scope":{"folder":args["folder"],"start":args["start"],"end":args["end"]},"notice":"只列本帳號此文件匣及日期範圍；文件匣日期不是公文期限。未讀附件，不代表已分析公文。"})
        }
        "eip_calendar_query" => {
            calendar_page(&scope, &mut tx, &args, &data, source.as_ref()).await?
        }
        "eip_attachments" | "eip_calendar_detail" => {
            let rows = data["attachments"]
                .as_array()
                .filter(|r| r.len() <= 50)
                .ok_or(SOURCE)?;
            let mut atts = vec![];
            let src = source.as_ref().ok_or(SOURCE)?;
            for row in rows {
                let h = scope
                    .remember(
                        &mut tx,
                        &json!({"kind":"attachment","doc":src,"attachment":row}),
                    )
                    .await?;
                atts.push(json!({"name":row["name"],"handle":h}));
            }
            if name == "eip_attachments" {
                json!({"attachments":atts,"workspace":"/agents","notice":"只列附件，尚未分析。查內容用 eip_read_attachment；明確要求產製 PDF/Word/CSV 才用 eip_process_attachments。可能更新 EIP 閱讀紀錄。"})
            } else {
                let mut event = src.clone();
                let obj = event.as_object_mut().ok_or(SOURCE)?;
                obj.remove("kind");
                obj.remove("id");
                event["subject"] = data["subject"].clone();
                event["description"] = data["description"].clone();
                json!({"source":"eip_calendar_detail","event":event,"attachments":atts,"notice":"已讀取本筆行程的事項內容與附件清單，尚未讀取附件正文。需要附件內容才使用 eip_read_attachment。行事曆時間與原文若有差異須分別說明；通知內容不代表會後紀錄。未新增或修改行程。"})
            }
        }
        _ => return Err(invalid()),
    };
    if json_text(&result).chars().count() > MAX {
        return Err(Error::Denied(
            "result_too_large",
            "EIP 結果過大，請縮小範圍。",
        ));
    }
    sqlx::query("UPDATE tool_receipts SET result=$1 WHERE owner=$2 AND job=$3 AND call_id=$4")
        .bind(result.to_string())
        .bind(scope.owner)
        .bind(id)
        .bind(&key)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(result)
}

async fn snapshot(
    scope: &Scope<'_>,
    handle: &str,
    src: &Value,
) -> Result<(String, Vec<u8>), Error> {
    let existing: Option<(String, Vec<u8>)> = sqlx::query_as(
        "SELECT sha,data FROM eip_read_inputs WHERE owner=$1 AND job=$2 AND handle=$3",
    )
    .bind(scope.owner)
    .bind(scope.id)
    .bind(handle)
    .fetch_optional(scope.db)
    .await?;
    if let Some((digest, bytes)) = existing {
        if bytes.len() > 20_000_000 || format!("{:x}", Sha256::digest(&bytes)) != digest {
            return Err(SOURCE);
        }
        return Ok((digest, bytes));
    }
    let remote = scope.remote().await?;
    let doc = &src["doc"];
    let att = &src["attachment"];
    let id = field(doc, "id")?;
    let name = field(att, "name")?;
    let url = field(att, "url")?;
    let data = if doc["kind"] == "calendar_event" {
        remote
            .calendar_attachment(id, name, url, 20_000_000)
            .await?
    } else {
        remote
            .document_attachment(id, field(doc, "folder")?, name, url, 20_000_000)
            .await?
    };
    let suffix = std::path::Path::new(name)
        .extension()
        .and_then(|v| v.to_str())
        .ok_or(SOURCE)?
        .to_ascii_lowercase();
    let private = tempfile::tempdir().map_err(|_| Error::Unavailable)?;
    let input = private.path().join(format!("input.{suffix}"));
    tokio::fs::write(&input, &data)
        .await
        .map_err(|_| Error::Unavailable)?;
    let pdf = document_workflow::office::normalize(&input, Some(20_000_000))
        .await
        .map_err(|_| Error::Denied("invalid_document", "無法以隔離轉換器確認附件 PDF。"))?;
    let bytes = tokio::fs::read(&pdf.path).await.map_err(|_| SOURCE)?;
    if bytes.is_empty() || bytes.len() > 20_000_000 {
        return Err(SOURCE);
    }
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let mut tx = scope.db.begin().await?;
    let hash = Sha256::digest(format!("{}:mutations", scope.schema));
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(i64::from_be_bytes(hash[..8].try_into().unwrap()))
        .execute(&mut *tx)
        .await?;
    scope.recheck(&mut tx).await?;
    let old: Option<(String, Vec<u8>)> = sqlx::query_as(
        "SELECT sha,data FROM eip_read_inputs WHERE owner=$1 AND job=$2 AND handle=$3",
    )
    .bind(scope.owner)
    .bind(scope.id)
    .bind(handle)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some((prior, data)) = old {
        if prior != digest || data != bytes {
            return Err(SOURCE);
        }
        return Ok((prior, data));
    }
    let size:i64=sqlx::query_scalar("SELECT COALESCE(sum(octet_length(data)),0)::bigint FROM eip_read_inputs WHERE owner=$1 AND job=$2").bind(scope.owner).bind(scope.id).fetch_one(&mut *tx).await?;
    if size + bytes.len() as i64 > 50_000_000 {
        return Err(Error::Denied(
            "resource_limit",
            "本工作唯讀附件合計超過 50 MB。",
        ));
    }
    sqlx::query("INSERT INTO eip_read_inputs(owner,job,handle,sha,data) VALUES($1,$2,$3,$4,$5)")
        .bind(scope.owner)
        .bind(scope.id)
        .bind(handle)
        .bind(&digest)
        .bind(&bytes)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok((digest, bytes))
}

async fn read_attachment(scope: &Scope<'_>, args: &Value) -> Result<Value, Error> {
    let handle = field(args, "handle")?;
    let source = scope.source(handle, "attachment").await?;
    let name = field(&source["attachment"], "name")?;
    if !std::path::Path::new(name)
        .extension()
        .and_then(|x| x.to_str())
        .is_some_and(|x| {
            ["doc", "docx", "pdf"]
                .iter()
                .any(|e| x.eq_ignore_ascii_case(e))
        })
    {
        return Err(SOURCE);
    }
    let mode = args["mode"].as_str().unwrap_or("text");
    let page = args["page"].as_u64().unwrap_or(1) as usize;
    let key = format!(
        "eip_read:{}",
        hash(&super::canonical(&json!([handle, mode, page])))
    );
    let signature = json!({"handle":handle,"mode":mode,"page":page});
    let mut cached = if let Some(result) =
        reserve(scope.db, scope, &key, "eip_read_attachment", &signature).await?
    {
        result
    } else {
        let (sha, bytes) = snapshot(scope, handle, &source).await?;
        let private = tempfile::tempdir().map_err(|_| Error::Unavailable)?;
        let file = private.path().join("input.pdf");
        tokio::fs::write(&file, &bytes)
            .await
            .map_err(|_| Error::Unavailable)?;
        let (raw, notice) = if mode == "ocr" {
            (super::pdf::ocr(&file,page).await?,"OCR 可能誤字或漏字；僅辨識文字／區塊位置，不代表圖片內容、施工尺寸或整份文件已完整驗證。")
        } else {
            (super::pdf::blocks(&file).await?, super::pdf::NOTICE)
        };
        let mut blocks = vec![];
        let mut size = 2;
        for row in raw {
            let text: Vec<char> = field(&row, "text")?.chars().collect();
            let location = field(&row, "location")?;
            let n = std::cmp::max(1, text.len());
            for offset in (0..n).step_by(4000) {
                let end = std::cmp::min(text.len(), offset + 4000);
                let b = json!({"location":format!("{location}/offset:{offset}"),"text":text[offset..end].iter().collect::<String>()});
                size += json_text(&b).chars().count() + if blocks.is_empty() { 0 } else { 2 };
                if size > 1_000_000 {
                    return Err(Error::Denied("result_too_large", "附件文字超過上限。"));
                }
                blocks.push(b);
            }
        }
        let value = json!({"handle":handle,"name":name,"sha256":sha,"mode":mode,"page":if mode=="ocr"{Some(page)}else{None},"blocks":blocks,"notice":notice});
        let mut tx = scope.db.begin().await?;
        scope.recheck(&mut tx).await?;
        sqlx::query("UPDATE tool_receipts SET result=$1 WHERE owner=$2 AND job=$3 AND call_id=$4")
            .bind(value.to_string())
            .bind(scope.owner)
            .bind(scope.id)
            .bind(&key)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        value
    };
    let start = args["start"].as_u64().unwrap_or(0) as usize;
    let limit = args["limit"].as_u64().unwrap_or(5) as usize;
    let all = cached["blocks"].as_array().ok_or(SOURCE)?;
    let total = all.len();
    let end = start.saturating_add(limit).min(total);
    cached["blocks"] = json!(all.get(start..end).unwrap_or_default());
    cached["total_blocks"] = json!(total);
    cached["next_start"] = json!((end < total).then_some(end));
    cached["scope"] = json!("本工作下載時的附件快照；不代表後續新版本。未產製文件或行事曆。");
    Ok(cached)
}

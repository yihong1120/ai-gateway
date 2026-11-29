//! Read a document through the saved owner's current EIP account and immutable job handle.
use super::*;
use company_netask::{Error, Session};

fn upstream(error: Error) -> Failure {
    match error {
        Error::Binding | Error::Authentication => invalid("EIP 帳號綁定或登入狀態已變更。"),
        Error::Invalid => invalid("EIP 文件資料無效。"),
        Error::Limit => Failure(StatusCode::PAYLOAD_TOO_LARGE, "EIP 附件超過大小限制。"),
        _ => Failure(StatusCode::SERVICE_UNAVAILABLE, "暫時無法讀取 EIP 文件。"),
    }
}
fn field<'a>(v: &'a Value, k: &str) -> Api<&'a str> {
    v.get(k).and_then(Value::as_str).ok_or(DB)
}
async fn read(s: &App, h: &HeaderMap, job: &str, handle: &str) -> Api<(Value, Session, Value)> {
    let owner = s.owner(h).await?;
    if handle.len() != 32
        || !handle
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err(invalid("EIP 文件連結無效。"));
    }
    let catalog = s.catalog.as_ref().ok_or(DB)?;
    let generation = catalog
        .account_generation(&owner)
        .await
        .map_err(|_| DB)?
        .ok_or(invalid("EIP 尚未綁定，請至帳號與連線重新連結。"))?;
    let doc:Value=sqlx::query_scalar("SELECT payload::jsonb FROM eip_sources WHERE owner=$1 AND job=$2 AND handle=$3 AND revision=$4").bind(&owner).bind(job).bind(handle).bind(&generation).fetch_optional(&s.db).await.map_err(|_|DB)?.ok_or(invalid("EIP 文件連結已失效或不屬於目前帳號。"))?;
    if doc.get("kind").is_some_and(|v| v != "document") {
        return Err(invalid("EIP 文件連結格式不符。"));
    }
    let session = s
        .workbench
        .eip
        .as_ref()
        .ok_or(DB)?
        .session(&owner, &generation)
        .await
        .map_err(upstream)?;
    let detail = session
        .document_detail(field(&doc, "id")?, field(&doc, "folder")?)
        .await
        .map_err(upstream)?;
    Ok((doc, session, detail))
}
pub(super) async fn data(
    State(s): State<App>,
    Path((job, handle)): Path<(String, String)>,
    h: HeaderMap,
) -> Api<Json<Value>> {
    let (doc, _, detail) = read(&s, &h, &job, &handle).await?;
    let folder = match field(&doc, "folder")? {
        "inbox" => "等待我處理的文件",
        "sign" => "簽核紀錄",
        "notify" => "通知紀錄",
        "sent" => "我送出的簽核",
        _ => return Err(DB),
    };
    let mut files = Vec::new();
    for (index, f) in detail["attachments"]
        .as_array()
        .ok_or(DB)?
        .iter()
        .enumerate()
    {
        files.push(json!({"name":field(f,"name")?,"url":format!("/agents/eip/{}/{handle}/attachments/{index}",utf8_percent_encode(&job,NON_ALPHANUMERIC))}));
    }
    let mut result = json!({"subject":field(&doc,"subject")?,"date":field(&doc,"date")?,"folder_name":folder,"fields":detail["fields"],"attachments":files});
    for key in ["due_date", "flow_number", "status"] {
        result[key] = doc.get(key).cloned().unwrap_or_else(|| json!(""));
    }
    Ok(Json(result))
}
pub(super) async fn attachment(
    State(s): State<App>,
    Path((job, handle, index)): Path<(String, String, usize)>,
    h: HeaderMap,
) -> Api<Response> {
    let (doc, session, detail) = read(&s, &h, &job, &handle).await?;
    let file = detail["attachments"]
        .get(index)
        .ok_or(invalid("EIP 附件不存在或文件內容已更新。"))?;
    let name = field(file, "name")?;
    let bytes = session
        .document_attachment(
            field(&doc, "id")?,
            field(&doc, "folder")?,
            name,
            field(file, "url")?,
            30 * 1024 * 1024,
        )
        .await
        .map_err(upstream)?;
    let mime = mime_guess::from_path(name).first_or_octet_stream();
    let mode = if mime.essence_str() == "application/pdf" {
        "inline"
    } else {
        "attachment"
    };
    let disposition = format!(
        "{mode}; filename*=UTF-8''{}",
        utf8_percent_encode(name, NON_ALPHANUMERIC)
    );
    Ok((
        [
            (header::CONTENT_TYPE, mime.essence_str()),
            (header::CONTENT_DISPOSITION, &disposition),
        ],
        bytes,
    )
        .into_response())
}

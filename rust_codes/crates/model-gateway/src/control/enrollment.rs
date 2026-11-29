use super::{
    check_member, devices, invalid_form,
    records::{self, s, t},
};
use crate::{ApiError, ApiResult, Service, now, storage::digest, unavailable};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use subtle::ConstantTimeEq;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    device_name: String,
    code_challenge: String,
    replace_device_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approve {
    user_code: String,
    confirm: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proof {
    request_id: String,
    code_verifier: String,
}

fn opaque_id(s: &str) -> bool {
    s.len() == 36
        && s.bytes()
            .all(|b| b == b'-' || b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn expired() -> ApiError {
    ApiError::new(410, "ai_access_enrollment_expired")
}
fn enrollment(row: Option<Value>, native: bool) -> ApiResult<Value> {
    let row = row.ok_or_else(expired)?;
    let mut deadline = t(&row, "expires_at")?;
    if native {
        deadline = deadline
            .max(row["activation_until"].as_i64().unwrap_or(0))
            .max(row["delivery_until"].as_i64().unwrap_or(0));
    }
    if deadline <= now() {
        return Err(expired());
    }
    Ok(row)
}
pub fn verification(row: &Value, form: &Proof) -> ApiResult<()> {
    let v = &form.code_verifier;
    if !opaque_id(&form.request_id)
        || !(43..=128).contains(&v.len())
        || !v
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
    {
        return Err(invalid_form());
    }
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(v.as_bytes()));
    if bool::from(challenge.as_bytes().ct_eq(s(row, "challenge")?.as_bytes())) {
        Ok(())
    } else {
        Err(ApiError::new(401, "ai_access_invalid_device_proof"))
    }
}
pub async fn start(state: &Service, input: Start, ip: &str) -> ApiResult<Value> {
    if !(1..=80).contains(&input.device_name.chars().count())
        || !input
            .device_name
            .chars()
            .all(|c| c.is_alphanumeric() || "_ .()-".contains(c))
        || input.code_challenge.len() != 43
        || !input
            .code_challenge
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        || input
            .replace_device_id
            .as_ref()
            .is_some_and(|v| !opaque_id(v))
    {
        return Err(invalid_form());
    }
    state.db.limit("start", ip, 10, 600).await?;
    let id = Uuid::new_v4().to_string();
    let code = format!(
        "{:04X}-{:04X}",
        OsRng.next_u32() & 0xffff,
        OsRng.next_u32() & 0xffff
    );
    let at = now();
    let row = json!({"id":id,"subject":"","label":input.device_name,"challenge":input.code_challenge,"code_hash":digest(&code),"code":code,"replace_device_id":input.replace_device_id,"created_at":at,"expires_at":at+600,"status":"pending","device_id":null});
    let mut tx = records::transaction(state).await?;
    records::put(&mut tx, "enrollment", &row).await?;
    tx.commit().await.map_err(|_| unavailable())?;
    let uri = format!(
        "{}{}?request_id={id}",
        state.config.origin, state.config.approval_path
    );
    Ok(
        json!({"request_id":id,"user_code":code,"expires_at":at+600,"interval":3,"verification_uri":uri,"verification_uri_complete":format!("{uri}&user_code={code}"),"antigravity_enabled":true,"codex_enabled":state.config.codex.is_some()}),
    )
}
pub async fn preview(state: &Service, id: &str, subject: &str) -> ApiResult<Value> {
    let row = enrollment(records::read(state, "enrollment", id).await?, false)?;
    if row["subject"] != "" && row["subject"] != subject {
        return Err(ApiError::new(404, "ai_access_enrollment_not_found"));
    }
    let mut out = json!({});
    for field in [
        "id",
        "label",
        "code",
        "status",
        "expires_at",
        "replace_device_id",
    ] {
        out[field] = row[field].clone();
    }
    Ok(out)
}
pub async fn approve(state: &Service, id: &str, subject: &str, input: Approve) -> ApiResult<Value> {
    if !input.confirm
        || input.user_code.len() != 9
        || !input.user_code.bytes().enumerate().all(|(idx, b)| {
            if idx == 4 {
                b == b'-'
            } else {
                b.is_ascii_digit() || (b'A'..=b'F').contains(&b)
            }
        })
    {
        return Err(invalid_form());
    }
    check_member(state, subject, true).await?;
    state.db.limit("approve", subject, 20, 600).await?;
    let mut tx = records::transaction(state).await?;
    let mut row = enrollment(records::get(&mut tx, "enrollment", id).await?, false)?;
    if !bool::from(
        digest(&input.user_code)
            .as_bytes()
            .ct_eq(s(&row, "code_hash")?.as_bytes()),
    ) {
        return Err(ApiError::new(400, "ai_access_code_mismatch"));
    }
    if row["status"] != "pending" {
        return Err(ApiError::new(409, "ai_access_enrollment_already_approved"));
    }
    let replace = row["replace_device_id"].as_str();
    if let Some(old_id) = replace
        && !records::get(&mut tx, "device", old_id)
            .await?
            .is_some_and(|r| r["subject"] == subject)
    {
        return Err(ApiError::new(404, "ai_access_device_not_found"));
    }
    let at = now();
    let live:i64=sqlx::query_scalar("SELECT count(*) FROM records WHERE kind='device' AND subject=$1 AND data->>'status' IN ('active','provisioning') AND (data->>'hard_expires_at')::bigint>$2 AND ($3::text IS NULL OR id<>$3)").bind(subject).bind(at).bind(replace).fetch_one(&mut *tx).await.map_err(|_|unavailable())?;
    if live >= 3 {
        return Err(ApiError::new(409, "ai_access_device_limit"));
    }
    let device_id = Uuid::new_v4().to_string();
    let device = json!({"id":device_id,"subject":subject,"label":row["label"],"status":"provisioning","created_at":at,"hard_expires_at":at+90*86400,"expires_at":at+30*86400,"key_hash":null,"key_box":null,"last_seen_at":null,"acked":false,"block_synced":false,"reason":null,"replaces":replace,"codex_enabled":state.config.codex.is_some()});
    row["subject"] = subject.into();
    row["status"] = "approved".into();
    row["device_id"] = device_id.clone().into();
    row["activation_until"] = (at + 300).into();
    records::put(&mut tx, "device", &device).await?;
    records::put(&mut tx, "enrollment", &row).await?;
    records::audit(&mut tx, &device, "approved").await?;
    tx.commit().await.map_err(|_| unavailable())?;
    Ok(json!({"device_id":device_id,"status":"approved"}))
}
fn delivery_in_time(row: &Value) -> ApiResult<bool> {
    let at = now();
    Ok(match s(row, "status")? {
        "approved" => {
            row["activation_until"]
                .as_i64()
                .unwrap_or(t(row, "expires_at")?)
                > at
        }
        "delivered" => t(row, "delivery_until")? > at,
        _ => false,
    })
}
pub async fn poll(state: &Service, form: Proof) -> ApiResult<Value> {
    let id = &form.request_id;
    let row = enrollment(records::read(state, "enrollment", id).await?, true)?;
    verification(&row, &form)?;
    state.db.limit("poll", id, 30, 60).await?;
    match s(&row, "status")? {
        "pending" => return Ok(json!({"status":"pending"})),
        "completed" => return Err(ApiError::new(410, "ai_access_enrollment_consumed")),
        _ => {}
    }
    check_member(state, s(&row, "subject")?, false).await?;
    let device_id = s(&row, "device_id")?;
    let mut tx = records::transaction(state).await?;
    let mut device = records::get(&mut tx, "device", device_id)
        .await?
        .filter(|d| {
            matches!(d["status"].as_str(), Some("provisioning" | "active"))
                && d["subject"] == row["subject"]
        })
        .ok_or_else(expired)?;
    if !delivery_in_time(&row)? {
        devices::deny(&mut tx, &mut device, "delivery_timeout").await?;
        tx.commit().await.map_err(|_| unavailable())?;
        return Err(expired());
    }
    if device["key_box"].is_null() {
        let mut random = [0u8; 36];
        OsRng.fill_bytes(&mut random);
        let key = format!("sk-company-ai-{}", URL_SAFE_NO_PAD.encode(random));
        device["key_box"] = state.control.cipher.encrypt(key.as_bytes()).into();
        device["key_hash"] = digest(&key).into();
        records::put(&mut tx, "device", &device).await?;
    }
    tx.commit().await.map_err(|_| unavailable())?;
    let key = devices::open(state, &device)?;
    if device["status"] == "provisioning" {
        devices::ensure_key(state, &device, &key).await?;
    }
    let mut tx = records::transaction(state).await?;
    let mut row = enrollment(records::get(&mut tx, "enrollment", id).await?, true)?;
    let mut current = records::get(&mut tx, "device", device_id)
        .await?
        .filter(|d| {
            matches!(d["status"].as_str(), Some("provisioning" | "active"))
                && d["key_hash"] == device["key_hash"]
                && d["subject"] == row["subject"]
        })
        .ok_or_else(expired)?;
    if !delivery_in_time(&row)? {
        devices::deny(&mut tx, &mut current, "delivery_timeout").await?;
        tx.commit().await.map_err(|_| unavailable())?;
        return Err(expired());
    }
    if current["status"] == "provisioning" {
        current["status"] = "active".into();
        current["antigravity_models"] = json!(state.config.models);
    }
    if row["status"] != "delivered" {
        row["status"] = "delivered".into();
        row["delivery_until"] = row["activation_until"]
            .as_i64()
            .unwrap_or(t(&row, "expires_at")?)
            .min(now() + 300)
            .into();
    }
    current["delivery_until"] = row["delivery_until"].clone();
    records::put(&mut tx, "device", &current).await?;
    records::put(&mut tx, "enrollment", &row).await?;
    tx.commit().await.map_err(|_| unavailable())?;
    Ok(
        json!({"status":"ready","device_id":device_id,"key":key,"expires_at":current["expires_at"],"confirmation_due_at":current["hard_expires_at"],"base_url":format!("{}/company-ai",state.config.origin),"model":state.config.models[0]}),
    )
}
pub async fn ack(state: &Service, form: Proof) -> ApiResult<Value> {
    let row = enrollment(
        records::read(state, "enrollment", &form.request_id).await?,
        true,
    )?;
    verification(&row, &form)?;
    if row["status"] == "completed" {
        return Ok(json!({"status":"completed"}));
    }
    if row["status"] != "delivered" || !delivery_in_time(&row)? {
        return Err(ApiError::new(409, "ai_access_delivery_not_ready"));
    }
    check_member(state, s(&row, "subject")?, false).await?;
    let mut tx = records::transaction(state).await?;
    let mut row = enrollment(
        records::get(&mut tx, "enrollment", &form.request_id).await?,
        true,
    )?;
    if row["status"] != "delivered" || !delivery_in_time(&row)? {
        return Err(ApiError::new(409, "ai_access_delivery_not_ready"));
    }
    let id = s(&row, "device_id")?.to_owned();
    let mut device = records::get(&mut tx, "device", &id)
        .await?
        .filter(|d| d["status"] == "active" && d["subject"] == row["subject"])
        .ok_or(ApiError::new(410, "ai_access_device_inactive"))?;
    device["acked"] = true.into();
    records::put(&mut tx, "device", &device).await?;
    let mut visited = HashSet::from([id]);
    let mut cursor = device["replaces"].as_str().map(str::to_owned);
    while let Some(old) = cursor {
        if !visited.insert(old.clone()) {
            break;
        }
        let Some(mut previous) = records::get(&mut tx, "device", &old)
            .await?
            .filter(|d| d["subject"] == row["subject"])
        else {
            break;
        };
        devices::deny(&mut tx, &mut previous, "replaced").await?;
        cursor = previous["replaces"].as_str().map(str::to_owned);
    }
    row["status"] = "completed".into();
    records::put(&mut tx, "enrollment", &row).await?;
    records::audit(&mut tx, &device, "activated").await?;
    tx.commit().await.map_err(|_| unavailable())?;
    Ok(json!({"status":"completed"}))
}

//! Owner-scoped browser operations for the same encrypted NAS bindings used by queued jobs.
use super::*;
use company_agent::synology::{
    self,
    binding::{self, Credentials},
    Session,
};
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;
use zeroize::Zeroizing;

const BINDING: Failure = Failure(StatusCode::BAD_REQUEST, "NAS 綁定不存在或沒有權限。");
const OBSOLETE: Failure = Failure(
    StatusCode::BAD_REQUEST,
    "NAS 綁定已解除、變更或失效；請重新綁定並另開工作。",
);
const CONFIG: Failure = Failure(
    StatusCode::SERVICE_UNAVAILABLE,
    "無法讀取 NAS 連線設定或加密金鑰。",
);
type Tx<'a> = Transaction<'a, Postgres>;

impl From<synology::Error> for Failure {
    fn from(err: synology::Error) -> Self {
        match err {
            synology::Error::Config => CONFIG,
            synology::Error::Binding => OBSOLETE,
            synology::Error::Login => Failure(
                StatusCode::FORBIDDEN,
                "NAS 登入未成功；請確認個人帳號與密碼。目前不支援每次需驗證碼的登入，請勿為此關閉雙因素驗證。",
            ),
            synology::Error::Remote => {
                invalid("NAS 拒絕操作、連線中斷或清單不完整；請重新測試連線。")
            }
            synology::Error::TooLarge => invalid("NAS 清單過大，請縮小範圍。"),
            synology::Error::Path => invalid("NAS 位置或檔案資訊無法核對。"),
        }
    }
}
fn configured_endpoint(s: &App) -> Api<&str> {
    let raw = s.workbench.nas_url.trim_end_matches('/');
    let url =
        Url::parse(raw).map_err(|_| invalid("NAS 尚未配置有效的 HTTPS 端點，請聯絡管理員。"))?;
    synology::checked_origin(&url)?;
    Ok(raw)
}
fn connect_endpoint(s: &App) -> Api<Url> {
    let identity = configured_endpoint(s)?;
    let connect = env::var("COMPANY_AGENT_NAS_CONNECT_URL").unwrap_or_default();
    let url = Url::parse(if connect.is_empty() {
        identity
    } else {
        &connect
    })
    .map_err(|_| CONFIG)?;
    synology::checked_origin(&url)?;
    Ok(url)
}
fn key(s: &App) -> Api<&std::path::Path> {
    s.workbench.nas_key.as_deref().ok_or(CONFIG)
}
fn fresh() -> String {
    Uuid::new_v4().simple().to_string()
}
fn check_id(id: Option<&str>) -> Api<()> {
    if id.is_some_and(|s| {
        s.len() != 32
            || !s
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Err(invalid("NAS 綁定識別碼無效。"));
    }
    Ok(())
}

type BindingRow = (String, String, f64, bool, Vec<u8>, String);
fn metadata(row: Option<&BindingRow>) -> Value {
    json!({"bound":row.is_some(),"revision":row.map(|r|&r.1),"updated":row.map(|r|r.2),"usable":row.is_some_and(|r|r.3),"binding_id":row.map(|r|&r.0),"read_only":true})
}
async fn rows(db: &mut PgConnection, owner: &str) -> Api<Vec<BindingRow>> {
    sqlx::query_as("SELECT binding_id,revision,updated,usable,ciphertext,account_hash FROM nas_bindings WHERE owner=$1 ORDER BY binding_id")
        .bind(owner).fetch_all(db).await.map_err(|_|DB)
}
fn select<'a>(values: &'a [BindingRow], id: Option<&str>) -> Api<Option<&'a BindingRow>> {
    match id {
        Some(id) => Ok(Some(values.iter().find(|r| r.0 == id).ok_or(BINDING)?)),
        None => Ok(values.first()),
    }
}
fn view(s: &App, owner: &str, values: Vec<BindingRow>, id: Option<&str>) -> Api<Value> {
    let mut result = metadata(select(&values, id)?);
    let mut bindings = Vec::with_capacity(values.len());
    for row in values {
        let mut item = metadata(Some(&row));
        let c = binding::decrypt(key(s)?, owner, &row.1, Zeroizing::new(row.4))?;
        item["account"] = json!(c.account);
        item["label"] = json!(c.label());
        bindings.push(item);
    }
    result["bindings"] = json!(bindings);
    Ok(result)
}
async fn status(State(s): State<App>, h: HeaderMap) -> Api<Json<Value>> {
    let owner = s.owner(&h).await?;
    let configured = !s.workbench.nas_url.is_empty();
    if configured {
        configured_endpoint(&s)?;
    }
    let mut db = s.db.acquire().await.map_err(|_| DB)?;
    let mut result = view(&s, &owner, rows(&mut db, &owner).await?, None)?;
    result["configured"] = json!(configured);
    Ok(Json(result))
}
async fn mutation(s: &App) -> Api<Tx<'_>> {
    let mut tx = s.db.begin().await.map_err(|_| DB)?;
    s.workbench.lock(&mut tx).await?;
    Ok(tx)
}
async fn audit(tx: &mut Tx<'_>, owner: &str, operation: &str) -> Api<()> {
    sqlx::query("INSERT INTO audit(job,owner,action,status,created) VALUES(NULL,$1,$2,'done',extract(epoch from clock_timestamp()))")
        .bind(owner).bind(operation).execute(&mut **tx).await.map_err(|_|DB)?;
    Ok(())
}
async fn reserve(tx: &mut Tx<'_>, owner: &str, token: &str, force: bool) -> Api<f64> {
    let row:Option<f64>=sqlx::query_scalar("INSERT INTO nas_login_limits(owner,next_at,request_token) VALUES($1,extract(epoch from clock_timestamp())+60,$2) ON CONFLICT(owner) DO UPDATE SET next_at=excluded.next_at,request_token=excluded.request_token WHERE $3 OR nas_login_limits.next_at <= excluded.next_at - 60 RETURNING next_at - 60")
        .bind(owner).bind(token).bind(force).fetch_optional(&mut **tx).await.map_err(|_|DB)?;
    row.ok_or_else(|| invalid("請等候一分鐘再測試 NAS 登入。"))
}
struct SavedRevision {
    owner: String,
    revision: String,
}
async fn check_revision(
    db: &mut PgConnection,
    s: &App,
    revision: &SavedRevision,
    hash: &str,
) -> Api<()> {
    let seal:Option<Vec<u8>>=sqlx::query_scalar("SELECT ciphertext FROM nas_bindings WHERE owner=$1 AND revision=$2 AND account_hash=$3 AND usable")
        .bind(&revision.owner).bind(&revision.revision).bind(hash).fetch_optional(db).await.map_err(|_|DB)?;
    let c = binding::decrypt(
        key(s)?,
        &revision.owner,
        &revision.revision,
        Zeroizing::new(seal.ok_or(OBSOLETE)?),
    )?;
    if c.url != configured_endpoint(s)? || c.account_hash() != hash {
        return Err(OBSOLETE);
    }
    Ok(())
}
// Keep the PostgreSQL session lock and private cookie jar alive through logout even if the browser disconnects.
async fn shares(s: App, credentials: Credentials, revision: Option<SavedRevision>) -> Api<Value> {
    tokio::spawn(async move {
        let hash = credentials.account_hash();
        let mut tx = s.db.begin().await.map_err(|_| DB)?;
        let schema: String = sqlx::query_scalar("SELECT current_schema()")
            .fetch_one(&mut *tx)
            .await
            .map_err(|_| DB)?;
        let digest = Sha256::digest(format!("{schema}:nas-session:{hash}"));
        sqlx::query("SET LOCAL statement_timeout='55000'")
            .execute(&mut *tx)
            .await
            .map_err(|_| DB)?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(i64::from_be_bytes(digest[..8].try_into().unwrap()))
            .execute(&mut *tx)
            .await
            .map_err(|_| DB)?;
        if let Some(rev) = &revision {
            check_revision(&mut tx, &s, rev, &hash).await?;
        }
        let session = Session::new(&connect_endpoint(&s)?)?;
        let paths = session
            .verify_shares(&credentials.account, &credentials.password)
            .await?;
        if let Some(rev) = &revision {
            check_revision(&mut tx, &s, rev, &hash).await?;
        }
        tx.commit().await.map_err(|_| DB)?;
        Ok(json!(paths
            .iter()
            .map(|p| json!({"path":p,"name":&p[1..]}))
            .collect::<Vec<_>>()))
    })
    .await
    .map_err(|_| DB)?
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bind {
    account: String,
    password: String,
    consent: bool,
    binding_id: Option<String>,
    label: Option<String>,
}
async fn bind(State(s): State<App>, h: HeaderMap, body: Bytes) -> Api<Json<Value>> {
    let owner = s.owner(&h).await?;
    action(&s, &h)?;
    let form: Bind = serde_json::from_slice(&body)
        .map_err(|_| invalid("請確認個人帳號、加密保存及所需文件雲端分析的同意事項。"))?;
    if !form.consent {
        return Err(invalid(
            "請確認個人帳號、加密保存及所需文件雲端分析的同意事項。",
        ));
    }
    if form.account.trim() != form.account
        || [&form.account, &form.password]
            .iter()
            .any(|s| s.is_empty() || s.chars().count() > 256)
    {
        return Err(invalid("請輸入有效的 NAS 帳號與密碼。"));
    }
    if form
        .label
        .as_deref()
        .is_some_and(|s| s.trim().is_empty() || s.chars().count() > 80)
    {
        return Err(invalid("NAS 連線名稱須為 1–80 字。"));
    }
    let id = form.binding_id.as_deref();
    check_id(id)?;
    let credentials = Credentials {
        url: configured_endpoint(&s)?.into(),
        label: form.label,
        account: form.account,
        password: form.password,
    };
    let token = fresh();
    let mut tx = mutation(&s).await?;
    if id.is_some() {
        select(&rows(&mut tx, &owner).await?, id)?;
    }
    let now = reserve(&mut tx, &owner, &token, false).await?;
    tx.commit().await.map_err(|_| DB)?;
    let revision = fresh();
    let hash = credentials.account_hash();
    let seal = binding::encrypt(key(&s)?, &owner, &revision, &credentials)?;
    let visible = shares(s.clone(), credentials, None).await?;
    let mut tx = mutation(&s).await?;
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM nas_login_limits WHERE owner=$1 AND request_token=$2)",
    )
    .bind(&owner)
    .bind(token)
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| DB)?;
    if !active {
        return Err(invalid("綁定操作已取消或被更新。"));
    }
    let other: Option<(String, String)> =
        sqlx::query_as("SELECT owner,binding_id FROM nas_bindings WHERE account_hash=$1")
            .bind(&hash)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|_| DB)?;
    if let Some((who, key)) = &other {
        if who != &owner {
            return Err(invalid("此 NAS 帳號已綁定另一位使用者；請使用自己的帳號。"));
        }
        if id.is_some_and(|id| id != key) {
            return Err(invalid("此帳號已有綁定，請更新原連線。"));
        }
    }
    let values = rows(&mut tx, &owner).await?;
    select(&values, id)?;
    if id.is_none() && other.is_none() && values.len() >= 16 {
        return Err(invalid("每人最多綁定 16 組 NAS 帳號。"));
    }
    let selected = id
        .map(str::to_owned)
        .or_else(|| other.map(|r| r.1))
        .unwrap_or_else(fresh);
    sqlx::query("INSERT INTO nas_bindings(owner,binding_id,revision,account_hash,ciphertext,updated,usable) VALUES($1,$2,$3,$4,$5,$6,true) ON CONFLICT(owner,binding_id) DO UPDATE SET revision=excluded.revision,account_hash=excluded.account_hash,ciphertext=excluded.ciphertext,updated=excluded.updated,usable=true")
        .bind(&owner).bind(&selected).bind(revision).bind(hash).bind(seal).bind(now).execute(&mut *tx).await.map_err(|_|DB)?;
    audit(&mut tx, &owner, "nas_bind").await?;
    let mut result = view(&s, &owner, rows(&mut tx, &owner).await?, Some(&selected))?;
    result["shares"] = visible;
    tx.commit().await.map_err(|_| DB)?;
    Ok(Json(result))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pick {
    binding_id: Option<String>,
}
async fn unlink(State(s): State<App>, h: HeaderMap, body: Bytes) -> Api<Json<Value>> {
    let owner = s.owner(&h).await?;
    action(&s, &h)?;
    let pick: Pick =
        serde_json::from_slice(&body).map_err(|_| invalid("解除綁定僅接受本人連線識別碼。"))?;
    let id = pick.binding_id.as_deref();
    check_id(id)?;
    let mut tx = mutation(&s).await?;
    let values = rows(&mut tx, &owner).await?;
    if id.is_none() && values.len() > 1 {
        return Err(invalid("請選擇要解除的 NAS 連線。"));
    }
    if let Some(record) = select(&values, id)? {
        sqlx::query("DELETE FROM nas_bindings WHERE owner=$1 AND binding_id=$2")
            .bind(&owner)
            .bind(&record.0)
            .execute(&mut *tx)
            .await
            .map_err(|_| DB)?;
    }
    reserve(&mut tx, &owner, &fresh(), true).await?;
    audit(&mut tx, &owner, "nas_unlink").await?;
    let result = view(&s, &owner, rows(&mut tx, &owner).await?, None)?;
    tx.commit().await.map_err(|_| DB)?;
    Ok(Json(result))
}
async fn test(State(s): State<App>, h: HeaderMap, body: Bytes) -> Api<Json<Value>> {
    let owner = s.owner(&h).await?;
    action(&s, &h)?;
    let pick: Pick =
        serde_json::from_slice(&body).map_err(|_| invalid("測試連線僅接受本人連線識別碼。"))?;
    let id = pick.binding_id.as_deref();
    check_id(id)?;
    let mut db = s.db.acquire().await.map_err(|_| DB)?;
    let values = rows(&mut db, &owner).await?;
    drop(db);
    if id.is_none() && values.len() > 1 {
        return Err(invalid("請選擇要測試的 NAS 連線。"));
    }
    let row = select(&values, id)?.filter(|r| r.3).ok_or(OBSOLETE)?;
    let mut result = metadata(Some(row));
    let c = binding::decrypt(key(&s)?, &owner, &row.1, Zeroizing::new(row.4.clone()))?;
    if c.url != configured_endpoint(&s)? || row.5 != c.account_hash() {
        return Err(OBSOLETE);
    }
    result["shares"] = shares(
        s,
        c,
        Some(SavedRevision {
            owner,
            revision: row.1.clone(),
        }),
    )
    .await?;
    Ok(Json(result))
}
pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/agents/nas", get(status))
        .route("/agents/nas/bind", post(bind))
        .route("/agents/nas/unlink", post(unlink))
        .route("/agents/nas/test", post(test))
}

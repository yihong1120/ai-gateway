//! Authenticated WebUI binding endpoints. The private host holds the single
//! live Netask cookie jar used by both native and legacy EIP operations.
use super::{App, Error, Result, host::line, reply};
use axum::{Json, Router, extract::State, http::HeaderMap, response::Response, routing::post};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use document_workflow::bindings::Secret;
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::UnixStream,
};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

#[derive(Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
struct Login {
    accept_http: bool,
    account: String,
    password: String,
    #[serde(default)]
    enable_auto: bool,
    save_credentials: Option<bool>,
}
pub(super) fn generation() -> String {
    let mut bytes = [0u8; 24];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}
async fn send<T: Serialize>(socket: &mut BufReader<UnixStream>, value: &T) -> Result<()> {
    let mut wire = Zeroizing::new(serde_json::to_vec(value).map_err(|_| Error::host())?);
    wire.push(b'\n');
    socket.get_mut().write_all(&wire).await?;
    Ok(())
}
pub(super) fn rejection() -> Error {
    Error(400, "EIP 登入失敗，請確認本人帳密與連線狀態。".into())
}
pub(super) fn state_error(err: Box<dyn std::error::Error + Send + Sync>) -> Error {
    if let Some(io) = err.downcast_ref::<std::io::Error>()
        && io.kind() == std::io::ErrorKind::InvalidData
    {
        match io.to_string().as_str() {
            "此 EIP 帳號已綁定另一個 WebUI 使用者的自動處理，請先解除原綁定。"
            | "自動處理帳號數已達上限。" => return Error(400, io.to_string()),
            _ => {}
        }
    }
    Error::host()
}
async fn connect(app: &App, owner: &str, action: &str) -> Result<BufReader<UnixStream>> {
    let mut channel = app
        .bridge
        .open(owner, "binding", json!({"action":action}))
        .await?;
    let ready = line(&mut channel).await?;
    if ready["rejected"] == "rate" {
        return Err(Error(400, "登入嘗試太頻繁，請五分鐘後再試。".into()));
    }
    if ready["rejected"] == "capacity" {
        return Err(Error(400, "連線數已滿，請稍後再試。".into()));
    }
    if ready["ready"] != true {
        return Err(Error::host());
    }
    Ok(channel)
}
async fn authenticate(channel: &mut BufReader<UnixStream>, secret: &Secret) -> Result<String> {
    #[derive(Serialize)]
    struct Credentials<'a> {
        credentials: &'a Secret,
    }
    send(
        channel,
        &Credentials {
            credentials: secret,
        },
    )
    .await?;
    let response = line(channel).await?;
    response["identity"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(rejection)
}
async fn commit(
    app: &App,
    owner: &str,
    mut channel: BufReader<UnixStream>,
    binding: Option<&str>,
) -> Result<Response> {
    send(&mut channel, &json!({"commit":true,"binding":binding})).await?;
    let status = line(&mut channel).await?;
    let value = status
        .get("value")
        .filter(|v| v.is_object())
        .ok_or_else(Error::host)?;
    app.sessions.lock().await.remove(owner);
    // Only serialise the public link status and expiry that this operation allows.
    let result = if value["linked"] == true {
        json!({"linked":true,"expires":value["expires"].as_f64().ok_or_else(Error::host)?})
    } else if value["paused"] == true {
        json!({"paused":true})
    } else if value["linked"] == false {
        json!({"linked":false})
    } else {
        return Err(Error::host());
    };
    Ok(reply(200, result))
}
async fn login(
    State(app): State<App>,
    headers: HeaderMap,
    Json(form): Json<Login>,
) -> Result<Response> {
    app.action(&headers)?;
    let owner = app.owner(&headers).await?;
    let secret = Secret {
        account: form.account.trim().into(),
        password: form.password.trim().into(),
    };
    if !form.accept_http
        || !(1..=100).contains(&secret.account.chars().count())
        || !(1..=256).contains(&secret.password.chars().count())
        || form.enable_auto && form.save_credentials == Some(false)
    {
        return Err(Error::invalid("請確認帳密、HTTP 同意與自動處理設定。"));
    }
    if app.bridge.0.is_none() {
        let link = app
            .live
            .login(
                &app,
                &owner,
                &secret,
                form.save_credentials.unwrap_or(form.enable_auto),
                form.enable_auto,
            )
            .await?;
        return Ok(reply(200, json!({"linked":true,"expires":link.expires})));
    }
    let mut channel = connect(&app, &owner, "login").await?;
    let identity = authenticate(&mut channel, &secret).await?;
    let key = generation();
    let persist = form.save_credentials.unwrap_or(form.enable_auto);
    let updated = if persist {
        app.catalog
            .bind_account(&owner, &identity, &secret, &key, form.enable_auto)
            .await
    } else {
        app.catalog.forget_account(&owner).await
    };
    if let Err(error) = updated {
        let error = state_error(error);
        if error.0 == 400 {
            send(&mut channel, &json!({"abort":true})).await?;
        }
        return Err(error);
    }
    commit(&app, &owner, channel, persist.then_some(key.as_str())).await
}
async fn restore(State(app): State<App>, headers: HeaderMap) -> Result<Response> {
    app.action(&headers)?;
    let owner = app.owner(&headers).await?;
    if app.bridge.0.is_none() {
        let link = app.live.link(&app, &owner, true).await?;
        return Ok(reply(200, json!({"linked":true,"expires":link.expires})));
    }
    let mut channel = connect(&app, &owner, "restore").await?;
    let Some(saved) = app
        .catalog
        .saved_binding(&owner)
        .await
        .map_err(state_error)?
    else {
        send(&mut channel, &json!({"abort":true})).await?;
        return Err(Error(
            400,
            "沒有已保存的 EIP 憑證。請重新綁定；僅短期登入者過期後仍需輸入帳密。".into(),
        ));
    };
    let identity = authenticate(&mut channel, &saved.secret).await?;
    if identity != saved.identity
        || app
            .catalog
            .account_generation(&owner)
            .await
            .map_err(state_error)?
            != Some(saved.generation.clone())
    {
        return Err(Error(400, "EIP 登入身分或綁定已變更，請重新連結。".into()));
    }
    commit(&app, &owner, channel, Some(&saved.generation)).await
}
async fn change(app: App, headers: HeaderMap, forget: bool) -> Result<Response> {
    app.action(&headers)?;
    let owner = app.owner(&headers).await?;
    if app.bridge.0.is_none() {
        return Ok(reply(200, app.live.change(&app, &owner, forget).await?));
    }
    let channel = connect(&app, &owner, if forget { "unlink" } else { "pause" }).await?;
    if forget {
        app.catalog.forget_account(&owner).await
    } else {
        app.catalog.pause_account(&owner, &generation()).await
    }
    .map_err(state_error)?;
    commit(&app, &owner, channel, None).await
}
pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/api/v1/eip/link", post(login))
        .route("/api/v1/eip/session/restore", post(restore))
        .route("/api/v1/eip/unlink", post(|State(a), h| change(a, h, true)))
        .route(
            "/api/v1/eip/automatic/pause",
            post(|State(a), h| change(a, h, false)),
        )
}

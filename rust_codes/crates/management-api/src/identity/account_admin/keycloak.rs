//! Realm-scoped account administration. Only a configured endpoint receives a service credential.
use super::{Error, Tx, message};
use crate::{App, settings::opt};
use reqwest::{Method, Response};
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;

fn unavailable() -> Error {
    message(503, "keycloak_identity_service_unavailable")
}
pub(super) fn provider() -> String {
    opt("OIDC_IDENTITY_PROVIDER", "keycloak")
}

struct Realm {
    base: Url,
    realm: String,
    client: String,
    secret: String,
}
impl Realm {
    fn load(app: &App) -> Result<Self, Error> {
        let issuer = opt("OIDC_ISSUER_URL", "");
        let base = opt("KEYCLOAK_ADMIN_BASE_URL", "");
        let base = if base.trim().is_empty() {
            issuer.split_once("/realms/").ok_or_else(unavailable)?.0
        } else {
            base.trim()
        };
        let base = Url::parse(base).map_err(|_| unavailable())?;
        let realm = opt("KEYCLOAK_REALM", "visionnaire");
        let client = opt("KEYCLOAK_USER_LINKER_CLIENT_ID", "visionnaire-user-linker");
        let secret = opt("KEYCLOAK_USER_LINKER_CLIENT_SECRET", "");
        if app.settings.verifier.is_none()
            || !matches!(base.scheme(), "https" | "http")
            || base.host().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
            || [realm.as_str(), client.as_str(), secret.as_str()]
                .iter()
                .any(|s| s.is_empty())
            || matches!(realm.as_str(), "." | "..")
        {
            return Err(unavailable());
        }
        Ok(Self {
            base,
            realm,
            client,
            secret,
        })
    }
    fn url(&self, segments: &[&str]) -> Result<Url, Error> {
        let mut url = self.base.clone();
        if segments
            .iter()
            .any(|s| s.is_empty() || matches!(*s, "." | ".."))
        {
            return Err(unavailable());
        }
        url.path_segments_mut()
            .map_err(|_| unavailable())?
            .pop_if_empty()
            .extend(segments.iter().copied());
        Ok(url)
    }
    async fn send(
        &self,
        app: &App,
        method: Method,
        tail: &[&str],
        query: &[(&str, &str)],
        body: Option<Value>,
    ) -> Result<Response, Error> {
        let url = self.url(&["realms", &self.realm, "protocol", "openid-connect", "token"])?;
        let res = app
            .http
            .post(url)
            .timeout(Duration::from_secs(5))
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", self.client.as_str()),
                ("client_secret", self.secret.as_str()),
            ])
            .send()
            .await
            .map_err(|_| unavailable())?;
        if res.status() != 200 {
            return Err(unavailable());
        }
        let token: Value = res.json().await.map_err(|_| unavailable())?;
        let token = token["access_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(unavailable)?;
        let mut path = vec!["admin", "realms", &self.realm, "users"];
        path.extend_from_slice(tail);
        let mut request = app
            .http
            .request(method, self.url(&path)?)
            .query(query)
            .bearer_auth(token)
            .timeout(Duration::from_secs(5));
        if let Some(body) = body {
            request = request.json(&body)
        }
        request.send().await.map_err(|_| unavailable())
    }
}
fn changed(response: Response) -> Result<(), Error> {
    match response.status().as_u16() {
        204 => Ok(()),
        404 => Err(message(404, "keycloak_user_not_found")),
        _ => Err(unavailable()),
    }
}
pub(super) async fn update(app: &App, subject: &str, body: Value) -> Result<(), Error> {
    if body.as_object().is_some_and(|o| o.is_empty()) {
        return Ok(());
    }
    changed(
        Realm::load(app)?
            .send(app, Method::PUT, &[subject], &[], Some(body))
            .await?,
    )
}
pub(super) async fn password(
    app: &App,
    subject: &str,
    password: &str,
    temporary: bool,
) -> Result<(), Error> {
    changed(
        Realm::load(app)?
            .send(
                app,
                Method::PUT,
                &[subject, "reset-password"],
                &[],
                Some(json!({"type":"password","value":password,"temporary":temporary})),
            )
            .await?,
    )
}
pub(super) async fn delete(app: &App, subject: &str) -> Result<(), Error> {
    let res = Realm::load(app)?
        .send(app, Method::DELETE, &[subject], &[], None)
        .await?;
    if matches!(res.status().as_u16(), 204 | 404) {
        Ok(())
    } else {
        Err(unavailable())
    }
}
pub(super) async fn create(
    app: &App,
    username: &str,
    profile: &super::Profile,
    password_value: &str,
    temporary: bool,
) -> Result<String, Error> {
    let realm = Realm::load(app)?;
    let resp=realm.send(app,Method::POST,&[],&[],Some(json!({"username":username,"email":profile.email,"firstName":profile.given_name,"lastName":profile.family_name,"enabled":true,"emailVerified":true}))).await?;
    if resp.status() == 409 {
        return Err(message(409, "keycloak_username_or_email_already_exists"));
    }
    if resp.status() != 201 {
        return Err(unavailable());
    }
    let location = resp
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(unavailable)?;
    let resource = realm.base.join(location).map_err(|_| unavailable())?;
    let id = resource
        .path_segments()
        .and_then(|mut p| p.next_back())
        .filter(|s| !s.is_empty() && !matches!(*s, "." | ".."))
        .ok_or_else(unavailable)?
        .to_owned();
    if let Err(error) = password(app, &id, password_value, temporary).await {
        let _ = delete(app, &id).await;
        return Err(error);
    }
    Ok(id)
}
pub(super) async fn subject(
    app: &App,
    tx: &mut Tx<'_>,
    id: i32,
    username: &str,
) -> Result<String, Error> {
    let provider = provider();
    if let Some(value) = sqlx::query_scalar(
        "SELECT provider_user_id FROM user_identities WHERE user_id=$1 AND provider=$2",
    )
    .bind(id)
    .bind(&provider)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|_| crate::internal())?
    {
        return Ok(value);
    }
    let realm = Realm::load(app)?;
    let res = realm
        .send(
            app,
            Method::GET,
            &[],
            &[("username", username), ("exact", "true")],
            None,
        )
        .await?;
    if res.status() != 200 {
        return Err(unavailable());
    }
    let rows: Vec<Value> = res.json().await.map_err(|_| unavailable())?;
    let mut exact = rows
        .iter()
        .filter(|r| {
            r["username"]
                .as_str()
                .is_some_and(|s| s.to_lowercase() == username.to_lowercase())
        })
        .filter_map(|r| r["id"].as_str().filter(|s| !s.is_empty()));
    let conflict = || message(409, "keycloak_identity_not_linked");
    let subject = exact.next().ok_or_else(conflict)?;
    if exact.next().is_some() {
        return Err(conflict());
    }
    sqlx::query("INSERT INTO user_identities(user_id,provider,provider_user_id,email_verified,raw_email_is_private,updated_at) VALUES($1,$2,$3,false,false,now())")
        .bind(id).bind(provider).bind(subject).execute(&mut **tx).await.map_err(|_|conflict())?;
    Ok(subject.to_owned())
}

pub(crate) async fn link_identity(
    app: &App,
    subject: &str,
    provider: &str,
    provider_subject: &str,
) -> Result<&'static str, Error> {
    let realm = Realm::load(app)?;
    let path = [subject, "federated-identity"];
    let existing = || async {
        let resp = realm.send(app, Method::GET, &path, &[], None).await?;
        if resp.status() != 200 {
            return Err(unavailable());
        }
        let rows = resp.json::<Vec<Value>>().await.map_err(|_| unavailable())?;
        Ok(rows.into_iter().find(|v| v["identityProvider"] == provider))
    };
    if let Some(row) = existing().await? {
        return if row["userId"] == provider_subject {
            Ok("already_linked")
        } else {
            Err(message(409, "provider_already_linked"))
        };
    }
    let reply=realm.send(app,Method::POST,&[subject,"federated-identity",provider],&[],Some(json!({"identityProvider":provider,"userId":provider_subject,"userName":provider_subject}))).await?;
    match reply.status().as_u16() {
        204 => Ok("linked"),
        409 => {
            if existing()
                .await?
                .is_some_and(|r| r["userId"] == provider_subject)
            {
                Ok("already_linked")
            } else {
                Err(message(409, "provider_identity_already_linked"))
            }
        }
        _ => Err(unavailable()),
    }
}

//! Provider trust anchors and Apple's one-use authorization-code exchange.
use super::*;
use crate::registry::now;
use gateway_oidc::Verifier;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::Deserialize;
use std::time::Duration;

const APPLE: &str = "https://appleid.apple.com";
const GOOGLE: &str = "https://accounts.google.com";
pub(crate) struct Providers {
    google: Option<Verifier>,
    apple: Option<Verifier>,
    apple_ids: Vec<String>,
    service: String,
    bundle: String,
    redirect: String,
    apple_token_url: String,
}
fn configured(name: &str, components: &[&str], default: &str) -> String {
    let options = components
        .iter()
        .map(|k| opt(k, ""))
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join(",");
    opt(
        name,
        if options.is_empty() {
            default
        } else {
            &options
        },
    )
}
impl Providers {
    pub(crate) fn load() -> Result<Self, ()> {
        let google = configured(
            "GOOGLE_CLIENT_IDS",
            &[
                "GOOGLE_WEB_CLIENT_ID",
                "GOOGLE_IOS_CLIENT_ID",
                "GOOGLE_ANDROID_CLIENT_ID",
            ],
            include_str!("google-clients.txt").trim(),
        );
        let apple = configured(
            "APPLE_CLIENT_IDS",
            &["APPLE_BUNDLE_ID", "APPLE_SERVICE_ID"],
            "com.changdar.visionnaire,com.changdar.visionnaire.signin",
        );
        let verifier = |issuer: &str, url: &str, ids: &str| {
            if ids.trim().is_empty() {
                Ok(None)
            } else {
                Verifier::new(
                    issuer,
                    url,
                    ids,
                    "RS256",
                    Duration::from_secs(300),
                    Duration::from_secs(5),
                )
                .map(Some)
                .map_err(|_| ())
            }
        };
        Ok(Self {
            google: verifier(
                GOOGLE,
                "https://www.googleapis.com/oauth2/v3/certs",
                &google,
            )?
            .map(|v| v.with_issuer_alias("accounts.google.com")),
            apple: verifier(APPLE, "https://appleid.apple.com/auth/keys", &apple)?,
            apple_ids: apple
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            service: opt("APPLE_SERVICE_ID", "com.changdar.visionnaire.signin"),
            bundle: opt("APPLE_BUNDLE_ID", "com.changdar.visionnaire"),
            redirect: opt(
                "APPLE_REDIRECT_URI",
                "https://changdar-server.mooo.com/hazard/api/db_management/auth/apple/callback",
            ),
            apple_token_url: format!("{APPLE}/auth/token"),
        })
    }
    async fn parse(&self, v: Option<&Verifier>, token: &str) -> Result<Value, Error> {
        let v = v.ok_or_else(|| err(500, json!("OAuth client not configured")))?;
        let value = v.verify(token).await.map_err(|_| invalid())?;
        for k in [
            "aud",
            "email",
            "nonce",
            "name",
            "given_name",
            "family_name",
            "device_lang",
        ] {
            if !value[k].is_null() && !value[k].is_string() {
                return Err(invalid());
            }
        }
        for k in ["email_verified", "is_private_email"] {
            if value.get(k).is_some() && !value[k].is_boolean() {
                return Err(invalid());
            }
        }
        Ok(value)
    }
    fn apple_secret(&self, client: &str) -> Result<String, Error> {
        let key = opt("APPLE_PRIVATE_KEY", "");
        let pem = if key.is_empty() {
            std::fs::read_to_string(opt(
                "APPLE_PRIVATE_KEY_PATH",
                "config/secrets/apple/AuthKey_NGC4QBS7ZY.p8",
            ))
            .map_err(|_| internal())?
        } else {
            key.replace("\\n", "\n")
        };
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(opt("APPLE_KEY_ID", "NGC4QBS7ZY"));
        let team = opt("APPLE_TEAM_ID", "5DU8R27949");
        if team.is_empty() || header.kid.as_deref() == Some("") {
            return Err(internal());
        }
        let start = now();
        let claims = json!({"iss":team,"iat":start,"exp":start+180*86400,"aud":APPLE,"sub":client});
        encode(
            &header,
            &claims,
            &EncodingKey::from_ec_pem(pem.as_bytes()).map_err(|_| internal())?,
        )
        .map_err(|_| internal())
    }
    pub(super) async fn native_credential(
        &self,
        app: &App,
        kind: &str,
        token: Option<&str>,
        code: Option<&str>,
        nonce: &str,
    ) -> Result<Value, Error> {
        if kind == "google" {
            let claims = self
                .parse(self.google.as_ref(), token.ok_or_else(invalid)?)
                .await?;
            if claims["nonce"] != nonce {
                return Err(invalid());
            }
            return Ok(claims);
        }
        let input = SocialInput {
            identity_token: token.map(str::to_owned),
            authorization_code: code.map(str::to_owned),
            nonce: Some(nonce.into()),
            ..SocialInput::default()
        };
        self.verify(app, kind, &input).await
    }
    pub(super) async fn verify(
        &self,
        app: &App,
        kind: &str,
        input: &SocialInput,
    ) -> Result<Value, Error> {
        if kind == "google" {
            let claims = self
                .parse(
                    self.google.as_ref(),
                    input.id_token.as_deref().ok_or_else(invalid)?,
                )
                .await?;
            if claims["email_verified"] != true {
                return Err(err(401, json!("Google email is not verified")));
            }
            if text(&claims, "email").is_none() {
                return Err(err(
                    401,
                    json!("Google account did not return an email address"),
                ));
            }
            return Ok(claims);
        }
        if kind != "apple" {
            return Err(err(404, json!("Identity provider not found")));
        }
        let code = input
            .authorization_code
            .as_deref()
            .filter(|v| !v.is_empty())
            .ok_or_else(invalid)?;
        let mut claims = None;
        let mut ids = vec![];
        if let Some(raw) = input.identity_token.as_deref().filter(|v| !v.is_empty()) {
            let v = self.parse(self.apple.as_ref(), raw).await?;
            ids.push(text(&v, "aud").ok_or_else(invalid)?.to_owned());
            claims = Some(v);
        } else {
            for id in [&self.service, &self.bundle]
                .into_iter()
                .chain(self.apple_ids.iter())
            {
                if !id.is_empty() && !ids.contains(id) {
                    ids.push(id.clone())
                }
            }
        }
        #[derive(Deserialize)]
        struct Exchange {
            id_token: Option<String>,
        }
        let mut exchanged = None;
        for id in ids {
            let secret = self.apple_secret(&id)?;
            let mut form = vec![
                ("client_id", id.as_str()),
                ("client_secret", &secret),
                ("code", code),
                ("grant_type", "authorization_code"),
            ];
            if id == self.service {
                form.push(("redirect_uri", &self.redirect))
            }
            let resp = app
                .http
                .post(&self.apple_token_url)
                .form(&form)
                .send()
                .await
                .map_err(|_| invalid())?;
            if resp.status().is_success() {
                exchanged = Some(resp.json::<Exchange>().await.map_err(|_| invalid())?);
                break;
            }
        }
        let reply = exchanged.ok_or_else(invalid)?;
        if let Some(t) = reply.id_token {
            let v = self.parse(self.apple.as_ref(), &t).await?;
            if claims.as_ref().is_some_and(|c| c["sub"] != v["sub"]) {
                return Err(invalid());
            }
            if claims.is_none() {
                claims = Some(v)
            }
        }
        let claims = claims.ok_or_else(invalid)?;
        if input
            .nonce
            .as_deref()
            .filter(|s| !s.is_empty())
            .is_some_and(|n| claims["nonce"] != n)
        {
            return Err(invalid());
        }
        Ok(claims)
    }
}
fn invalid() -> Error {
    err(401, json!("Invalid provider token"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use std::env;
    use std::{net::SocketAddr, sync::Arc};
    #[tokio::test]
    #[ignore = "invoked by rust_codes/tests/service_contracts.py with a disposable issuer, database and Redis"]
    async fn social_http_contract() {
        let issuer = env::var("PROVIDER_FIXTURE_ORIGIN").unwrap();
        let addr: SocketAddr = env::var("RUST_MANAGEMENT_LISTEN").unwrap().parse().unwrap();
        assert!(addr.ip().is_loopback());
        let mut s = crate::settings::Settings::load().unwrap();
        let verifier = |name: &str| {
            Verifier::new(
                name,
                &format!("{issuer}/keys"),
                "social-app",
                "RS256",
                Duration::from_secs(300),
                Duration::from_secs(2),
            )
            .unwrap()
        };
        s.social.google = Some(verifier(GOOGLE).with_issuer_alias("accounts.google.com"));
        s.social.apple = Some(verifier(APPLE));
        s.social.apple_token_url = format!("{issuer}/apple/token");
        let db = sqlx::PgPool::connect(&s.database).await.unwrap();
        let redis = redis::Client::open(s.redis.as_str()).unwrap();
        let http = reqwest::Client::new();
        let app = App {
            settings: Arc::new(s),
            db: db.clone(),
            redis,
            http: http.clone(),
            proxy_http: http.clone(),
        };
        let server = tokio::net::TcpListener::bind(addr).await.unwrap();
        let task = tokio::spawn(async move {
            axum::serve(
                server,
                crate::router(app).into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap()
        });
        let url = |path: &str| format!("http://{addr}{path}");
        let google = env::var("PROVIDER_FIXTURE_GOOGLE").unwrap();
        let apple = env::var("PROVIDER_FIXTURE_APPLE").unwrap();
        let payload = json!({"id_token":google,"accepted_terms":true,"notification_consent":true,"ai_terms_accepted":true,"terms_version":"1","privacy_version":"1","ai_terms_version":"1"});
        let reply = http
            .post(url("/auth/google"))
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            reply.json::<Value>().await.unwrap()["detail"]["code"],
            "pending_admin_approval"
        );
        sqlx::query("UPDATE users SET status='active' WHERE id=(SELECT user_id FROM user_identities WHERE provider='google' AND provider_user_id='social-user')").execute(&db).await.unwrap();
        let session: Value = http
            .post(url("/auth/google"))
            .json(&payload)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let access = session["access_token"].as_str().unwrap();
        let identities = || http.get(url("/auth/identities")).bearer_auth(access);
        let first = identities()
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(first["has_password"], false);
        let google_id = first["identities"][0]["id"].as_i64().unwrap();
        let unlink = http
            .delete(url(&format!("/auth/identities/{google_id}")))
            .bearer_auth(access)
            .send()
            .await
            .unwrap();
        assert_eq!(unlink.status(), StatusCode::BAD_REQUEST);
        let mut input =
            json!({"identity_token":apple,"authorization_code":"fixture-code","nonce":"wrong"});
        let link = |v: &Value| {
            http.post(url("/auth/identities/apple/link"))
                .bearer_auth(access)
                .json(v)
        };
        assert_eq!(
            link(&input).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        input["nonce"] = json!("fixture-nonce");
        let identity: Value = link(&input)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(identity["provider"], "apple");
        let apple_pair: Value = http
            .post(url("/auth/apple"))
            .json(&input)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(apple_pair["user_id"], session["user_id"]);
        let removed = http
            .delete(url(&format!("/auth/identities/{google_id}")))
            .bearer_auth(access)
            .send()
            .await
            .unwrap();
        assert_eq!(removed.status(), StatusCode::OK);
        assert_eq!(
            identities()
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()["identities"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let driver = std::env::var("BROKER_TEST_DRIVER").unwrap();
        let python = std::env::var("BROKER_TEST_PYTHON").unwrap();
        let script = tokio::process::Command::new(python)
            .arg(driver)
            .arg(addr.to_string())
            .arg(issuer)
            .status()
            .await
            .unwrap();
        assert!(script.success());
        task.abort();
    }
}

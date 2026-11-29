//! Validate access tokens against an operator-pinned issuer, audience and JWKS endpoint.
#[cfg(feature = "python")]
mod dev;
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode, decode_header,
    jwk::{JwkSet, PublicKeyUse},
};
use serde_json::Value;
use std::{
    str::FromStr,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    InvalidToken,
    Unavailable,
}
pub struct Verifier {
    issuers: Vec<String>,
    endpoint: reqwest::Url,
    audiences: Vec<String>,
    algorithms: Vec<Algorithm>,
    http: reqwest::Client,
    cache: Mutex<Option<(Instant, JwkSet)>>,
    ttl: Duration,
}
impl Verifier {
    pub fn new(
        issuer: &str,
        jwks: &str,
        audiences: &str,
        algorithms: &str,
        ttl: Duration,
        timeout: Duration,
    ) -> Result<Self, Error> {
        let url = |raw: &str| {
            reqwest::Url::parse(raw)
                .ok()
                .filter(|u| {
                    matches!(u.scheme(), "http" | "https")
                        && u.host().is_some()
                        && u.username().is_empty()
                        && u.password().is_none()
                })
                .ok_or(Error::Configuration)
        };
        url(issuer)?;
        let endpoint = url(jwks)?;
        let audiences = audiences
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>();
        let algorithms = algorithms
            .split(',')
            .map(|s| Algorithm::from_str(s.trim()).map_err(|_| Error::Configuration))
            .collect::<Result<Vec<_>, _>>()?;
        if audiences.is_empty()
            || algorithms.is_empty()
            || algorithms.iter().any(|a| {
                !matches!(
                    a,
                    Algorithm::RS256
                        | Algorithm::RS384
                        | Algorithm::RS512
                        | Algorithm::PS256
                        | Algorithm::PS384
                        | Algorithm::PS512
                        | Algorithm::ES256
                        | Algorithm::ES384
                )
            })
        {
            return Err(Error::Configuration);
        }
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| Error::Configuration)?;
        Ok(Self {
            issuers: vec![issuer.trim_end_matches('/').into()],
            endpoint,
            audiences,
            algorithms,
            http,
            ttl,
            cache: Mutex::new(None),
        })
    }
    /// Additional protocol-defined spelling of the same issuer, served by the same signing keys.
    pub fn with_issuer_alias(mut self, alias: &str) -> Self {
        self.issuers.push(alias.to_string());
        self
    }
    pub async fn verify(&self, token: &str) -> Result<Value, Error> {
        let header = decode_header(token).map_err(|_| Error::InvalidToken)?;
        if !self.algorithms.contains(&header.alg) {
            return Err(Error::InvalidToken);
        }
        let kid = header
            .kid
            .as_deref()
            .filter(|k| !k.is_empty())
            .ok_or(Error::InvalidToken)?;
        let mut cached = self.cache.lock().await;
        let refresh = cached.as_ref().is_none_or(|(time, keys)| {
            time.elapsed() >= self.ttl
                || (keys.find(kid).is_none() && time.elapsed() >= Duration::from_secs(1))
        });
        if refresh {
            let res = self
                .http
                .get(self.endpoint.clone())
                .send()
                .await
                .map_err(|_| Error::Unavailable)?
                .error_for_status()
                .map_err(|_| Error::Unavailable)?;
            let keys = res.json::<JwkSet>().await.map_err(|_| Error::Unavailable)?;
            *cached = Some((Instant::now(), keys));
        }
        let key = cached
            .as_ref()
            .and_then(|(_, set)| set.find(kid))
            .ok_or(Error::InvalidToken)?;
        if key
            .common
            .public_key_use
            .as_ref()
            .is_some_and(|v| v != &PublicKeyUse::Signature)
            || key
                .common
                .key_algorithm
                .as_ref()
                .is_some_and(|a| format!("{a:?}") != format!("{:?}", header.alg))
        {
            return Err(Error::InvalidToken);
        }
        let key = DecodingKey::from_jwk(key).map_err(|_| Error::InvalidToken)?;
        drop(cached);
        let mut validation = Validation::new(header.alg);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        validation.set_issuer(&self.issuers);
        validation.set_audience(&self.audiences);
        validation.leeway = 0;
        validation.validate_nbf = true;
        let claims = decode::<Value>(token, &key, &validation)
            .map_err(|_| Error::InvalidToken)?
            .claims;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Unavailable)?
            .as_secs();
        if claims
            .get("iat")
            .and_then(Value::as_u64)
            .is_none_or(|t| t > now)
            || claims
                .get("sub")
                .and_then(Value::as_str)
                .is_none_or(|s| s.trim().is_empty())
        {
            return Err(Error::InvalidToken);
        }
        Ok(claims)
    }
}

impl Verifier {
    /// Select the verification authority. Call `verify` before using any claim.
    pub fn matches_issuer(&self, token: &str) -> bool {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        token
            .split('.')
            .nth(1)
            .and_then(|v| URL_SAFE_NO_PAD.decode(v).ok())
            .and_then(|v| serde_json::from_slice::<Value>(&v).ok())
            .is_some_and(|p| self.issuers.iter().any(|s| p["iss"] == s.as_str()))
    }
}

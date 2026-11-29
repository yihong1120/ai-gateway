use std::{env, net::SocketAddr, str::FromStr};
use url::Url;
use uuid::Uuid;
pub struct Settings {
    pub origins: std::collections::BTreeSet<String>,
    pub listen: SocketAddr,
    pub database: String,
    pub redis: String,
    pub local: crate::identity::local::Options,
    pub verifier: Option<gateway_oidc::Verifier>,
    pub oidc_client: String,
    pub oidc_secret: String,
    pub token_url: String,
    pub base_path: String,
    pub registry_key: String,
    pub key_id: String,
    pub registry_ttl: u64,
    pub pepper: String,
    pub max_attempts: u64,
    pub window: u64,
    pub account: Option<String>,
    pub external: bool,
    pub development: Option<Uuid>,
    pub cookie: String,
    pub cookie_secure: bool,
    pub session_ttl: u64,
    pub proxy_timeout: std::time::Duration,
    pub refresh_before: u64,
    pub cipher: Option<fernet::Fernet>,
    pub legacy_migrate: bool,
    pub legacy_ttl: u64,
    pub native: crate::identity::social::transactions::Options,
    pub social: crate::identity::social::providers::Providers,
    pub mail_url: String,
    pub mail_key: String,
    pub sender: String,
    pub sender_name: String,
    pub public_url: String,
    pub template: u64,
    pub reset_ttl: u64,
    pub verify_ttl: u64,
    pub reset_rate: u64,
    pub ip_window: u64,
    pub ip_limit: u64,
    pub resend_rate: u64,
    pub daily_window: u64,
    pub daily_limit: u64,
}
pub fn opt(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}
pub fn flag(key: &str, default: bool) -> Result<bool, ()> {
    match env::var(key)
        .ok()
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("1" | "true" | "yes" | "on") => Ok(true),
        Some("0" | "false" | "no" | "off") => Ok(false),
        None => Ok(default),
        _ => Err(()),
    }
}
pub fn number(key: &str, default: u64, min: u64, max: u64) -> Result<u64, ()> {
    let n = opt(key, &default.to_string()).parse().map_err(|_| ())?;
    if (min..=max).contains(&n) {
        Ok(n)
    } else {
        Err(())
    }
}
impl Settings {
    pub fn load() -> Result<Self, ()> {
        let listen: SocketAddr = opt("RUST_MANAGEMENT_LISTEN", "127.0.0.1:18005")
            .parse()
            .map_err(|_| ())?;
        if !listen.ip().is_loopback() {
            return Err(());
        }
        let database = env::var("SQLALCHEMY_DATABASE_URI")
            .map_err(|_| ())?
            .replacen("postgresql+asyncpg://", "postgresql://", 1);
        let mut redis = Url::parse("redis://localhost/0").unwrap();
        redis
            .set_host(Some(&opt("REDIS_HOST", "127.0.0.1")))
            .map_err(|_| ())?;
        redis.set_port(Some(number("REDIS_PORT", 6379, 1, 65535)? as u16))?;
        if let Ok(password) = env::var("REDIS_PASSWORD") {
            redis.set_password(Some(&password))?;
        }
        let base_path = opt("DEPLOYMENT_API_BASE_PATH", "/hazard/api")
            .trim_end_matches('/')
            .to_string();
        if !base_path.starts_with('/')
            || base_path[1..]
                .split('/')
                .any(|s| matches!(s, "" | "." | "..") || s.contains(['%', '?', '#', '\\']))
        {
            return Err(());
        }
        let external = flag("OIDC_PASSWORDS_MANAGED_EXTERNALLY", false)?;
        let enabled = flag("OIDC_ENABLED", false)?;
        let account = env::var("OIDC_ACCOUNT_URL")
            .ok()
            .filter(|v| enabled && !v.is_empty());
        if external && account.is_none() {
            return Err(());
        }
        if let Some(raw) = &account {
            let u = Url::parse(raw).map_err(|_| ())?;
            if u.scheme() != "https"
                || u.host().is_none()
                || !u.username().is_empty()
                || u.password().is_some()
            {
                return Err(());
            }
        }
        let development = if flag("LOCAL_DEVELOPMENT_AUTH_ENABLED", false)? {
            Some(
                Uuid::from_str(&env::var("LOCAL_DEVELOPMENT_DEPLOYMENT_ID").map_err(|_| ())?)
                    .map_err(|_| ())?,
            )
        } else {
            None
        };
        let cookie = opt("BFF_SESSION_COOKIE_NAME", "__Host-vn_session");
        if cookie.is_empty()
            || !cookie
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        {
            return Err(());
        }
        let local = crate::identity::local::Options::load()?;
        let bff_secret = opt("BFF_TOKEN_ENCRYPTION_KEY", "");
        let secret = if bff_secret.trim().is_empty() {
            local.key.as_str()
        } else {
            bff_secret.trim()
        };
        use base64::Engine;
        use sha2::Digest;
        let cipher = if secret.is_empty() {
            None
        } else {
            Some(
                fernet::Fernet::new(
                    &base64::engine::general_purpose::URL_SAFE
                        .encode(sha2::Sha256::digest(secret.as_bytes())),
                )
                .ok_or(())?,
            )
        };
        let public_url = opt("APP_PUBLIC_URL", "https://changdar-server.mooo.com")
            .trim_end_matches('/')
            .to_string();
        let parsed = Url::parse(&public_url).map_err(|_| ())?;
        if !matches!(parsed.scheme(), "http" | "https")
            || parsed.host().is_none()
            || public_url.contains(['"', '<', '>'])
        {
            return Err(());
        }
        let verifier = if enabled {
            Some(
                gateway_oidc::Verifier::new(
                    &opt("OIDC_ISSUER_URL", ""),
                    &opt("OIDC_JWKS_URL", ""),
                    &opt("OIDC_AUDIENCE", ""),
                    &opt("OIDC_JWT_ALGORITHMS", "RS256"),
                    std::time::Duration::from_secs(number(
                        "OIDC_JWKS_CACHE_SECONDS",
                        300,
                        1,
                        86400,
                    )?),
                    std::time::Duration::from_secs(number("OIDC_JWKS_TIMEOUT_SECONDS", 5, 1, 60)?),
                )
                .map_err(|_| ())?,
            )
        } else {
            None
        };
        let timeout = opt("BFF_UPSTREAM_TIMEOUT_SECONDS", "20")
            .parse::<f64>()
            .map_err(|_| ())?;
        let proxy_timeout = std::time::Duration::try_from_secs_f64(timeout).map_err(|_| ())?;
        if proxy_timeout.is_zero() {
            return Err(());
        }
        let mail_url = opt("BREVO_API_URL", "https://api.brevo.com/v3/smtp/email");
        if mail_url != "https://api.brevo.com/v3/smtp/email" {
            let u = Url::parse(&mail_url).map_err(|_| ())?;
            if u.scheme() != "http"
                || !u
                    .host_str()
                    .and_then(|h| h.parse::<std::net::IpAddr>().ok())
                    .is_some_and(|ip| ip.is_loopback())
                || !u.username().is_empty()
                || u.password().is_some()
            {
                return Err(());
            }
        }
        Ok(Self {
            origins:opt("CORS_ALLOWED_ORIGINS","https://changdar-server.mooo.com,http://localhost:3000,http://127.0.0.1:3000,http://localhost:5000,http://127.0.0.1:5000,http://localhost:8080,http://127.0.0.1:8080").split(',').map(str::trim).filter(|s|!s.is_empty()).map(str::to_owned).collect(),
            legacy_migrate:{
                let on=flag("LEGACY_PASSWORD_MIGRATION_ENABLED",false)?;
                if on && opt("NATIVE_SOCIAL_EXCHANGE_SHARED_SECRET","").trim().chars().count()<32{return Err(())}
                on
            },
            legacy_ttl:number("LEGACY_PASSWORD_MIGRATION_TTL_SECONDS",30,15,120)?,
            native:crate::identity::social::transactions::Options::load()?,
            social: crate::identity::social::providers::Providers::load()?,
            mail_url,
            proxy_timeout,
            listen,
            database,
            local,
            verifier,
            oidc_client: opt("OIDC_WEB_CLIENT_ID", ""),
            oidc_secret: opt("OIDC_WEB_CLIENT_SECRET", ""),
            token_url: opt("OIDC_WEB_TOKEN_ENDPOINT", ""),
            redis: redis.into(),
            base_path,
            external,
            account,
            development,
            cookie,
            cipher,
            cookie_secure: flag("BFF_SESSION_COOKIE_SECURE", true)?,
            session_ttl: number("BFF_SESSION_TTL_SECONDS", 2592000, 1, i64::MAX as u64)?,
            refresh_before: number("BFF_REFRESH_BEFORE_SECONDS", 30, 0, i64::MAX as u64)?,
            registry_key: opt("DEPLOYMENT_REGISTRY_ED25519_PRIVATE_KEY", ""),
            key_id: opt("DEPLOYMENT_REGISTRY_KEY_ID", "registry-ed25519-2026-01"),
            registry_ttl: number("DEPLOYMENT_REGISTRY_TTL_SECONDS", 86400, 1, 86400)?,
            pepper: opt("DEPLOYMENT_ENROLLMENT_CODE_PEPPER", ""),
            max_attempts: number("DEPLOYMENT_ENROLLMENT_RATE_LIMIT_MAX", 5, 1, 1000)?,
            window: number(
                "DEPLOYMENT_ENROLLMENT_RATE_LIMIT_WINDOW_SECONDS",
                300,
                1,
                86400,
            )?,
            mail_key: opt("BREVO_API_KEY", ""),
            sender: opt("MAIL_FROM", ""),
            sender_name: opt("MAIL_FROM_NAME", "Visionnaire"),
            public_url,
            template: number(
                "BREVO_EMAIL_VERIFICATION_TEMPLATE_ID",
                0,
                0,
                i32::MAX as u64,
            )?,
            reset_ttl: number("PASSWORD_RESET_TOKEN_TTL_SECONDS", 1800, 1, i32::MAX as u64)?,
            verify_ttl: number(
                "EMAIL_VERIFICATION_TOKEN_TTL_SECONDS",
                86400,
                1,
                i32::MAX as u64,
            )?,
            reset_rate: number(
                "PASSWORD_RESET_EMAIL_RATE_LIMIT_SECONDS",
                60,
                1,
                i32::MAX as u64,
            )?,
            ip_window: number(
                "PASSWORD_RESET_IP_RATE_LIMIT_WINDOW_SECONDS",
                600,
                1,
                i32::MAX as u64,
            )?,
            ip_limit: number("PASSWORD_RESET_IP_RATE_LIMIT_MAX", 5, 1, i32::MAX as u64)?,
            resend_rate: number(
                "EMAIL_VERIFICATION_RESEND_RATE_LIMIT_SECONDS",
                60,
                1,
                i32::MAX as u64,
            )?,
            daily_window: number(
                "EMAIL_VERIFICATION_DAILY_LIMIT_WINDOW_SECONDS",
                86400,
                1,
                i32::MAX as u64,
            )?,
            daily_limit: number("EMAIL_VERIFICATION_DAILY_LIMIT", 5, 1, i32::MAX as u64)?,
        })
    }
}

use anyhow::{ensure, Result};
use sqlx::PgPool;

/// The WebUI ID, active role and unique linked OIDC subject must remain valid at each paid boundary.
pub async fn active(pool: &PgPool, owner: &str, subject: &str) -> Result<()> {
    ensure!(
        [owner, subject]
            .iter()
            .all(|s| !s.is_empty() && s.trim() == *s && s.chars().count() <= 255),
        "inactive billing identity"
    );
    let live:bool=sqlx::query_scalar(r#"SELECT EXISTS(SELECT FROM "user" u
        WHERE u.id=$1 AND u.role IN ('user','admin') AND jsonb_typeof(u.oauth::jsonb#>'{oidc,sub}')='string' AND u.oauth::jsonb#>>'{oidc,sub}'=$2
        AND NOT EXISTS(SELECT FROM "user" x WHERE x.id<>u.id AND x.oauth::jsonb#>>'{oidc,sub}'=$2))"#)
        .bind(owner).bind(subject).fetch_one(pool).await?;
    ensure!(live, "inactive billing identity");
    Ok(())
}

//! Database checks shared by first-party services attached to an external Open WebUI.
pub mod host;
use sqlx::PgPool;

/// Direct and inherited read grants for one model in a WebUI model chain.
pub const MODEL_READ: &str = include_str!("model_read.sql");

/// The installation's active administrator owns each model that enables a native service.
pub async fn administrator_owns_model(db: &PgPool, model: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        r#"SELECT EXISTS (
        SELECT FROM model m JOIN "user" u ON u.id=m.user_id
        WHERE m.id=$1 AND m.is_active AND u.role='admin'
    )"#,
    )
    .bind(model)
    .fetch_one(db)
    .await
}

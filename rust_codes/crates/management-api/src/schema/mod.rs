use sqlx::{Connection, PgConnection};

pub async fn ensure(
    con: &mut PgConnection,
    upgrade: bool,
    bootstrap: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut tx = con.begin().await?;
    if upgrade {
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtext(current_schema() || ':identity_migrations'))",
        )
        .execute(&mut *tx)
        .await?;
        if bootstrap {
            sqlx::raw_sql(include_str!("bootstrap.sql"))
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("CREATE TABLE IF NOT EXISTS identity_schema_migrations (version INTEGER PRIMARY KEY, applied_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP)").execute(&mut *tx).await?;
    }
    let exists: bool = sqlx::query_scalar(
        "SELECT to_regclass(current_schema()||'.identity_schema_migrations') IS NOT NULL",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !exists {
        return Err("identity schema is missing".into());
    }
    let version: i32 =
        sqlx::query_scalar("SELECT coalesce(max(version),0) FROM identity_schema_migrations")
            .fetch_one(&mut *tx)
            .await?;
    if version > 1 {
        return Err("identity schema is newer than this service".into());
    }
    if version == 0 {
        if !upgrade {
            return Err("identity schema requires upgrade".into());
        }
        let narrow:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM information_schema.columns WHERE table_schema=current_schema() AND table_name='users' AND column_name='status' AND character_maximum_length<32)").fetch_one(&mut *tx).await?;
        if narrow {
            sqlx::query("ALTER TABLE users ALTER COLUMN status TYPE VARCHAR(32)")
                .execute(&mut *tx)
                .await?;
        }
        let present: bool = sqlx::query_scalar(
            "SELECT to_regclass(current_schema()||'.account_action_tokens') IS NOT NULL",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !present {
            sqlx::raw_sql(include_str!("recovery-v1.sql"))
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("INSERT INTO identity_schema_migrations(version) VALUES(1)")
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

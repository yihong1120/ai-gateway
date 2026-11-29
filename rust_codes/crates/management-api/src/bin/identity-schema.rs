//! Explicit identity schema check or v1 upgrade in the current PostgreSQL schema.
use sqlx::{Connection, PgConnection};
use std::env;

type Failure = Box<dyn std::error::Error + Send + Sync>;

async fn execute() -> Result<(), Failure> {
    let action = env::args().nth(1).unwrap_or_else(|| "check".to_owned());
    if env::args().count() > 2 || !matches!(action.as_str(), "check" | "upgrade") {
        return Err("usage: identity-schema [check|upgrade]".into());
    }
    let url =
        env::var("SQLALCHEMY_DATABASE_URI")?.replacen("postgresql+asyncpg://", "postgresql://", 1);
    let mut con = PgConnection::connect(&url)
        .await
        .map_err(|_| "database connection failed")?;
    management_api::schema::ensure(&mut con, action == "upgrade", false).await?;
    Ok(())
}
#[tokio::main]
async fn main() -> std::process::ExitCode {
    match execute().await {
        Ok(()) => {
            println!("Identity schema version 1.");
            std::process::ExitCode::SUCCESS
        }
        Err(_) => {
            eprintln!(
                "Identity schema check or upgrade failed. Expected identity-schema [check|upgrade] and an initialized identity database."
            );
            std::process::ExitCode::FAILURE
        }
    }
}

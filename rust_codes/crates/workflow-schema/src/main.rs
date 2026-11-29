use sqlx::{Connection, PgConnection};
use std::env;
use workflow_schema::Service;
async fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let service = match args.first().map(String::as_str) {
        Some("agent") => Service::Agent,
        Some("eip") => Service::Eip,
        _ => return Err("bad service".into()),
    };
    let action = args.get(1).map(String::as_str).unwrap_or("check");
    if args.len() > 2 || !matches!(action, "check" | "upgrade" | "init-keys") {
        return Err("bad action".into());
    }
    let prefix = match service {
        Service::Agent => "COMPANY_AGENT",
        Service::Eip => "EIP",
    };
    let dsn = env::var(format!("{prefix}_DATABASE_URL")).or_else(|_| env::var("DATABASE_URL"))?;
    let schema = env::var(format!("{prefix}_DB_SCHEMA")).unwrap_or_else(|_| service.name().into());
    let mut db = PgConnection::connect(&dsn).await?;
    if action == "init-keys" {
        service.init_keys(&mut db, &schema).await?;
        println!("Workflow keys ready.");
        return Ok(());
    }
    let version = service
        .ensure(&mut db, &schema, action == "upgrade")
        .await?;
    println!("{schema} schema version {version}.");
    Ok(())
}
#[tokio::main]
async fn main() -> std::process::ExitCode {
    if run().await.is_ok() {
        std::process::ExitCode::SUCCESS
    } else {
        eprintln!(
            "Schema check or upgrade failed. Usage: workflow-schema <agent|eip> [check|upgrade|init-keys]."
        );
        std::process::ExitCode::FAILURE
    }
}

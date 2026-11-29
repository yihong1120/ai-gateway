use clap::{Parser, Subcommand};
use document_workflow::{Result, catalog::OutputCatalog};

/// Inspect or reconcile paid document-analysis reservations in the EIP store.
#[derive(Parser)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    List {
        #[arg(long,value_parser=["ready","failed","unknown"])]
        state: Option<String>,
        #[arg(long,default_value_t=20,value_parser=clap::value_parser!(u16).range(1..=100))]
        limit: u16,
    },
    ConfirmNotStarted {
        #[arg(long)]
        scope: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        actor: String,
        #[arg(long)]
        reason: String,
    },
}

async fn run() -> Result<()> {
    let args = Args::parse();
    let store = OutputCatalog::from_env().await?;
    let output = match args.command {
        Command::List { state, limit } => {
            serde_json::to_value(store.analysis_records(state.as_deref(), limit).await?)?
        }
        Command::ConfirmNotStarted {
            scope,
            key,
            actor,
            reason,
        } => {
            store
                .confirm_not_started(&scope, &key, &actor, &reason)
                .await?;
            serde_json::json!({"reconciled":true,"model_called":false})
        }
    };
    println!("{}", serde_json::to_string(&output)?);
    Ok(())
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            // Database connection errors can contain deployment details.
            if let Some(io) = error
                .downcast_ref::<std::io::Error>()
                .filter(|e| e.kind() == std::io::ErrorKind::InvalidData)
            {
                eprintln!("{io}");
            } else {
                eprintln!("Analysis record operation failed.");
            }
            std::process::ExitCode::FAILURE
        }
    }
}

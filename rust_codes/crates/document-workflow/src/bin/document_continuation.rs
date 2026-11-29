use clap::{Parser, Subcommand};
use document_workflow::{Result, catalog::OutputCatalog, continuations::Reminder};
use serde_json::{Value, json};
use std::io::Read;

/// Worker interface for a WebUI-verified owner and chat's encrypted EIP follow-up.
#[derive(Parser)]
struct Args {
    #[arg(long)]
    owner: String,
    #[arg(long)]
    chat: String,
    #[command(subcommand)]
    operation: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Read a reminder from standard input. Replaces older attachments in the same chat.
    Put {
        fingerprint: String,
        #[arg(long)]
        ttl: f64,
    },
    Get,
    Review,
    Claim {
        fingerprint: String,
        #[arg(long)]
        generation: Option<i64>,
    },
    /// Persist the next reminder from standard input and make it resumable.
    Advance {
        generation: i64,
    },
    Finalize {
        generation: i64,
    },
    Discard {
        #[arg(long)]
        generation: Option<i64>,
    },
}

fn payload() -> Result<Reminder> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    Reminder::parse(&input)
}

async fn run() -> Result<Value> {
    let args = Args::parse();
    let db = OutputCatalog::from_env().await?;
    let (o, c) = (args.owner.as_str(), args.chat.as_str());
    Ok(match args.operation {
        Operation::Put { fingerprint, ttl } => json!(
            db.put_continuation(o, c, &fingerprint, &payload()?, ttl)
                .await?
        ),
        Operation::Get => json!(db.get_continuation(o, c, false).await?),
        Operation::Review => json!(db.get_continuation(o, c, true).await?),
        Operation::Claim {
            fingerprint,
            generation,
        } => json!(
            db.claim_continuation(o, c, &fingerprint, generation)
                .await?
        ),
        Operation::Advance { generation } => json!(
            db.advance_continuation(o, c, generation, &payload()?)
                .await?
        ),
        Operation::Finalize { generation } => {
            json!(db.finalize_continuation(o, c, generation).await?)
        }
        Operation::Discard { generation } => {
            json!(db.discard_continuation(o, c, generation).await?)
        }
    })
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(value) => {
            println!("{value}");
            std::process::ExitCode::SUCCESS
        }
        Err(_) => {
            eprintln!("The document continuation operation failed.");
            std::process::ExitCode::FAILURE
        }
    }
}

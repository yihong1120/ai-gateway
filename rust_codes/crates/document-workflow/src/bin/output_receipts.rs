use clap::{Args, Parser, Subcommand};
use document_workflow::{Result, catalog::OutputCatalog, receipts::WebUiVerifier};
use serde_json::{Value, json};
use std::path::PathBuf;

/// Inspect and reconcile receipts in the existing document workflow store.
#[derive(Parser)]
struct Options {
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Selection {
    #[arg(long)]
    owner: String,
    #[arg(long)]
    output_id: String,
}

#[derive(Args)]
struct Check {
    #[command(flatten)]
    output: Selection,
    #[arg(long)]
    webui_url: String,
    #[arg(long)]
    token_file: PathBuf,
}

#[derive(Subcommand)]
enum Command {
    List {
        #[arg(long)]
        owner: String,
        #[arg(long,value_parser=["writing","unknown","not_written","stored","deleting","delete_unknown","deleted"])]
        state: Option<String>,
        #[arg(long,default_value_t=50,value_parser=clap::value_parser!(u16).range(1..=100))]
        limit: u16,
    },
    Inspect(Selection),
    Verify(Check),
    Reconcile(Check),
    Annotate {
        #[command(flatten)]
        output: Selection,
        #[arg(long)]
        actor: String,
        #[arg(long,default_value="needs_review",value_parser=["needs_review","reported_missing","investigating"])]
        outcome: String,
        #[arg(long)]
        note: String,
    },
}

async fn check(catalog: &OutputCatalog, args: Check, apply: bool) -> Result<Value> {
    let receipt = catalog
        .receipt(&args.output.owner, &args.output.output_id)
        .await?;
    let check = WebUiVerifier::new(&args.webui_url, &args.token_file)?
        .verify(&receipt)
        .await?;
    let mut result = serde_json::to_value(&check)?;
    result["output_id"] = json!(receipt.id);
    result["applied"] = json!(false);
    result["write_replayed"] = json!(false);
    if apply {
        result["review_id"] = json!(catalog.reconcile(&receipt, &check).await?);
        result["applied"] = json!(result["outcome"] == "verified");
    }
    Ok(result)
}

async fn execute() -> Result<Value> {
    let opts = Options::parse();
    let catalog = OutputCatalog::from_env().await?;
    match opts.command {
        Command::List {
            owner,
            state,
            limit,
        } => Ok(serde_json::to_value(
            catalog
                .list_receipts(&owner, state.as_deref(), limit)
                .await?,
        )?),
        Command::Inspect(args) => catalog.inspect_receipt(&args.owner, &args.output_id).await,
        Command::Verify(args) => check(&catalog, args, false).await,
        Command::Reconcile(args) => check(&catalog, args, true).await,
        Command::Annotate {
            output,
            actor,
            outcome,
            note,
        } => {
            let receipt = catalog.receipt(&output.owner, &output.output_id).await?;
            let review = catalog.annotate(&receipt, &actor, &outcome, &note).await?;
            Ok(
                json!({"output_id":receipt.id,"review_id":review,"state":receipt.state,"write_replayed":false}),
            )
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    match execute().await {
        Ok(result) => {
            println!("{}", serde_json::to_string_pretty(&result).unwrap());
            std::process::ExitCode::SUCCESS
        }
        Err(_) => {
            eprintln!("Output receipt operation failed.");
            std::process::ExitCode::FAILURE
        }
    }
}

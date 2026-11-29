use clap::Parser;
use company_netask::AccountStore;
use document_workflow::{Result, catalog::OutputCatalog, receipts::WebUiVerifier};
use std::path::PathBuf;

/// Discover document tasks for an existing, enabled EIP account. Takes no caller-supplied owner.
#[derive(Parser)]
struct Args {
    #[arg(long, default_value = "http://127.0.0.1:8080")]
    webui_url: String,
    #[arg(long)]
    token_file: PathBuf,
}

async fn run() -> Result<()> {
    let args = Args::parse();
    let webui = WebUiVerifier::new(&args.webui_url, &args.token_file)?;
    let store = OutputCatalog::from_env().await?;
    let accounts = AccountStore::from_env().await?;
    println!("{}", store.discover(&accounts, &webui).await?);
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("EIP discovery could not complete.");
            std::process::ExitCode::FAILURE
        }
    }
}

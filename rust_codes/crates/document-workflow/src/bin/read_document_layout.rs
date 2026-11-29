use clap::Parser;
use document_workflow::{Result, ocr::ReadSettings, office, word};
use std::path::PathBuf;

/// Read the physical lines of each page of a normalized attachment.
#[derive(Parser)]
struct Args {
    input: PathBuf,
    #[arg(long)]
    spotting: bool,
    #[command(flatten)]
    settings: ReadSettings,
}
async fn run() -> Result<()> {
    let a = Args::parse();
    let limit =
        (!a.settings.large_sources).then_some(a.settings.max_pdf_size_mb as u64 * 1024 * 1024);
    let pdf = office::normalize_for_read(&a.input, limit).await?;
    let pages = word::layout(&pdf.path, &a.settings, a.spotting).await?;
    serde_json::to_writer(std::io::stdout().lock(), &pages)?;
    Ok(())
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    run().await
}

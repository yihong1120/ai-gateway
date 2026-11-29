use clap::Parser;
use document_workflow::{Result, ocr::ReadSettings, office, word};
use std::{io::Write, path::PathBuf};

/// Render an editable, page-positioned Word document from a PDF or Office input.
#[derive(Parser)]
struct Args {
    input: PathBuf,
    output: PathBuf,
    /// Request physical line rectangles from the local PaddleOCR for scans and mixed PDFs.
    #[arg(long)]
    spotting: bool,
    /// Read a previously selected page-layout array from standard input.
    #[arg(long, conflicts_with = "spotting")]
    layout_stdin: bool,
    #[command(flatten)]
    settings: ReadSettings,
}

async fn run() -> Result<()> {
    let a = Args::parse();
    let opts = a.settings;
    let limit = (!opts.large_sources).then_some(opts.max_pdf_size_mb as u64 * 1024 * 1024);
    let source = office::normalize_for_read(&a.input, limit).await?;
    let bytes = if a.layout_stdin {
        let pages = serde_json::from_reader(std::io::stdin().lock())?;
        word::render_layout(&source.path, &opts, pages).await?
    } else {
        word::render(&source.path, &opts, a.spotting).await?
    };
    let parent = a
        .output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(&bytes)?;
    temp.flush()?;
    temp.persist_noclobber(a.output)?;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            std::process::ExitCode::FAILURE
        }
    }
}

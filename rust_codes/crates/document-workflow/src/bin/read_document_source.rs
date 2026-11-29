use clap::Parser;
use document_workflow::ocr::{ReadSettings, read_document};
use std::{path::PathBuf, process::ExitCode};

/// Extract the complete page-tagged source of a PDF, DOC, DOCX or ODT attachment.
#[derive(Parser)]
struct Args {
    source: PathBuf,
    #[command(flatten)]
    settings: ReadSettings,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args = Args::parse();
    let settings = args.settings;
    let limit = (!settings.large_sources).then_some(settings.max_pdf_size_mb as u64 * 1024 * 1024);
    let source = async {
        let input = document_workflow::office::normalize_for_read(&args.source, limit).await?;
        read_document(&input.path, &settings).await
    }
    .await;
    match source {
        Ok(source) => match serde_json::to_writer(std::io::stdout().lock(), &source) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("{err}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

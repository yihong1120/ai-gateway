//! Operator-local review. WebUI uses its separately admitted, owner-scoped model call.
use clap::{Parser, Subcommand};
use document_workflow::{
    Result,
    semantic_review::{Attachment, Input, Model, Reply},
};
use serde::Deserialize;
use std::io::{stdin, stdout};
#[derive(Parser)]
struct Args {
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand)]
enum Action {
    /// Inspect the review prompt and model input without calling a provider.
    Prepare,
    /// Verify a recorded model decision against the original attachments.
    Verify,
    /// Call the configured official-document service with its dedicated credential.
    Run,
}
#[derive(Deserialize)]
struct Recorded {
    input: Input,
    reply: Reply,
}
#[derive(Deserialize)]
struct Request {
    input: Input,
    model: Model,
    #[serde(default)]
    attachments: Vec<Attachment>,
    #[serde(default)]
    read_settings: document_workflow::ocr::ReadSettings,
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    match Args::parse().action {
        Action::Prepare => {
            let r: Input = serde_json::from_reader(stdin().lock())?;
            serde_json::to_writer(stdout().lock(), &r.prepare()?)?;
        }
        Action::Verify => {
            let r: Recorded = serde_json::from_reader(stdin().lock())?;
            serde_json::to_writer(
                stdout().lock(),
                &document_workflow::semantic_review::review(&r.input, r.reply)?,
            )?;
        }
        Action::Run => {
            let mut r: Request = serde_json::from_reader(stdin().lock())?;
            r.input
                .read_attachments(&r.attachments, &r.read_settings)
                .await?;
            let out = document_workflow::semantic_review::request(&r.input, r.model).await?;
            serde_json::to_writer(stdout().lock(), &out)?;
        }
    }
    Ok(())
}

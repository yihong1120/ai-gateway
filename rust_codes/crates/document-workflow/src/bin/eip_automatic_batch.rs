use document_workflow::{Result, catalog::OutputCatalog};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    owner: String,
    identity: String,
    generation: String,
    documents: Vec<Value>,
}

async fn run() -> Result<()> {
    let snapshot: Snapshot = serde_json::from_reader(std::io::stdin().lock())?;
    let db = OutputCatalog::from_env().await?;
    let pending = db
        .pending_snapshot(
            &snapshot.owner,
            &snapshot.generation,
            &snapshot.identity,
            &snapshot.documents,
        )
        .await?;
    serde_json::to_writer(std::io::stdout().lock(), &pending)?;
    Ok(())
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    if run().await.is_err() {
        eprintln!("EIP automatic batch could not be loaded.");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

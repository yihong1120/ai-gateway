use document_workflow::grounding::{Request, verify};
use std::io;

fn main() -> document_workflow::Result<()> {
    let input: Request = serde_json::from_reader(io::stdin().lock())?;
    let response = match verify(&input) {
        Ok(document) => serde_json::json!({"document":document}),
        Err(error) => serde_json::json!({"validation_error":error.to_string()}),
    };
    serde_json::to_writer(io::stdout().lock(), &response)?;
    Ok(())
}

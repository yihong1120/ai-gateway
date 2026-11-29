#![cfg(all(feature = "semantic", feature = "catalog"))]
// The network namespace and temporary PostgreSQL are created by group_pipeline_contract.py.
use document_workflow::{
    Result,
    catalog::OutputCatalog,
    group_analysis::{self, Attachment, Input, Settings},
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
#[tokio::test]
#[ignore = "requires isolated fixture network and database"]
async fn document_operation() -> Result<()> {
    let val = |name: &str| std::env::var(name).unwrap();
    let config: Value = serde_json::from_slice(&std::fs::read("/tmp/attempt.json")?)?;
    let base = PathBuf::from("/tmp/group-data");
    let store =
        OutputCatalog::connect(&val("TEST_DATABASE_URL"), "eip_group", &base.join("key")).await?;
    let files = ["primary.pdf", "scan.pdf"]
        .into_iter()
        .enumerate()
        .map(|(i, name)| Attachment {
            source_id: format!("S{}", i + 1),
            name: format!("Private account {name}"),
            path: base.join(name),
        })
        .collect();
    let input = Input {
        owner: config["owner"].as_str().unwrap().into(),
        job: config["job"].as_str().unwrap().into(),
        files,
    };
    let mut settings = Settings::from_valves(&config["valves"])?;
    settings.word = true;
    settings.pdf = true;
    let calls = AtomicUsize::new(0);
    let grant = || async {
        let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
        if config["deny_at"] == n {
            Err(std::io::Error::other("source grant denied").into())
        } else {
            Ok(format!("oidc-{}", input.owner))
        }
    };
    let result = group_analysis::run(&input, &settings, &store, grant).await;
    let record = match result {
        Ok(report) => {
            let mut names = Vec::new();
            for (i, file) in report.outputs.iter().enumerate() {
                std::fs::write(base.join(format!("out{i}")), &file.bytes)?;
                names.push(json!([file.source_name, file.kind, file.name]));
            }
            json!({"doc":report.document,"output":names,"sources":report.sources,"payload":report.analysis})
        }
        Err(e) => json!({"error":e.to_string()}),
    };
    std::fs::write("/tmp/attempt-result.json", serde_json::to_vec(&record)?)?;
    Ok(())
}

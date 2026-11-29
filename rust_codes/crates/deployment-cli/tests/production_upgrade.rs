use std::{path::Path, process::Command};

#[test]
fn stage_and_smoke_match_the_production_release_contract() {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/production_upgrade_contract.py");
    assert!(
        Command::new("python3")
            .args(["-I", "-B"])
            .arg(script)
            .arg(env!("CARGO_BIN_EXE_ai-gateway"))
            .status()
            .unwrap()
            .success()
    );
}

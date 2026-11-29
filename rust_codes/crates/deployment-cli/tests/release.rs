//! Compare the actual CLI with the published Python source-release format.

use std::{path::Path, process::Command};

#[test]
fn company_source_releases_match_python() {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let check = Command::new("python3")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .arg(crate_dir.join("tests/company_ai_release.py"))
        .arg(env!("CARGO_BIN_EXE_ai-gateway"))
        .current_dir(crate_dir.join("../../.."))
        .status()
        .expect("run Python release reference");
    assert!(check.success());
}

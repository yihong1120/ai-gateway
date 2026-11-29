use super::{Error, Result};
use serde_json::Value;
use std::path::PathBuf;
pub(super) fn standalone_valves() -> Result<Value> {
    let path = std::env::var_os("RUST_EIP_DOCUMENT_VALVES_FILE")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| Error(403, "目前未設定獨立公文處理器的模型授權。".into()))?;
    document_workflow::document_policy::read(&path)
        .map_err(|_| Error(503, "原生公文處理器的系統設定無效。".into()))
}

//! Draft creation and exact source-text replacement in the offline CAD worker.
use super::{Engine, Input};
use anyhow::{ensure, Context, Result};
use company_agent::bound_reads::pdf;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io::Write, path::Path};
use tempfile::NamedTempFile;

pub(super) fn is_writer(name: &str) -> bool {
    matches!(name, "create_cad" | "edit_cad_text")
}
fn private_file(bytes: &[u8]) -> Result<NamedTempFile> {
    let mut file = NamedTempFile::new()?;
    file.write_all(bytes)?;
    Ok(file)
}
pub(super) async fn inspect_dxf(bytes: &[u8], args: &Value) -> Result<Value> {
    let file = private_file(bytes)?;
    let start = args["start"].as_u64().unwrap_or(0);
    let limit = args["limit"].as_u64().unwrap_or(10).clamp(1, 10);
    let result = pdf::inspect_cad(
        file.path(),
        "dxf",
        &json!({"view":"entities","start":start,"limit":limit}),
    )
    .await?;
    ensure!(
        result["format"] == "AC1032" && result["entity_count"].as_u64().is_some_and(|n| n > 0),
        "DXF 無法驗收。"
    );
    let blocks = result["rows"]
        .as_array()
        .context("缺少圖元清單。")?
        .iter()
        .map(|r| json!({"location":r["handle"],"text":r.to_string()}))
        .collect::<Vec<_>>();
    Ok(
        json!({"blocks":blocks,"total_blocks":result["entity_count"],"next_start":result["next_start"],"entity_types":result["entity_types"],"notice":result["notice"]}),
    )
}
impl Engine {
    pub(super) async fn render_cad_draft(
        &self,
        row: &Input,
        name: &str,
        args: &Value,
    ) -> Result<Vec<u8>> {
        ensure!(is_writer(name), "無效的 CAD 工具。");
        let mut source = NamedTempFile::new()?;
        let op = if name == "edit_cad_text" {
            let root = args["root"].as_str().context("缺少來源。")?;
            let path = args["path"].as_str().context("缺少圖檔名稱。")?;
            let sha = args["sha256"].as_str().context("缺少來源雜湊。")?;
            ensure!(
                Path::new(path)
                    .extension()
                    .and_then(|v| v.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("dxf")),
                "僅接受 DXF 另存修訂。"
            );
            // A submitted digest alone does not establish that the specialist actually read this drawing.
            let read:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM tool_receipts WHERE owner=$1 AND job=$2 AND name='read_cad' AND result::jsonb->>'root'=$3 AND result::jsonb->>'path'=$4 AND result::jsonb->>'sha256'=$5)").bind(&row.owner).bind(&row.job).bind(root).bind(path).bind(sha).fetch_one(&self.db).await?;
            ensure!(read, "請先讀取同一版圖檔。");
            let bytes = self.source_bytes(row, root, path).await?;
            ensure!(
                bytes.len() <= 20_000_000 && sha == format!("{:x}", Sha256::digest(&bytes)),
                "來源已變更。"
            );
            source.write_all(&bytes)?;
            "edit"
        } else {
            "create"
        };
        let request = private_file(&serde_json::to_vec(args)?)?;
        Ok(pdf::render_cad(source.path(), request.path(), op).await?)
    }
}

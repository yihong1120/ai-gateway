//! Exact edits use an actual source-read receipt and the same immutable bytes.
use super::{Engine, Input};
use anyhow::{ensure, Context, Result};
use company_agent::bound_reads::pdf;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;
pub(super) fn format(name: &str) -> Result<String> {
    let ext = Path::new(name)
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    ensure!(
        matches!(ext.as_str(), "docx" | "pptx"),
        "不支援的修訂格式。"
    );
    Ok(ext)
}
impl Engine {
    pub(super) async fn edit_source_run(&self, row: &Input, args: &Value) -> Result<Vec<u8>> {
        let root = args["root"].as_str().context("缺少來源")?;
        let path = args["path"].as_str().context("缺少路徑")?;
        let sha = args["sha256"].as_str().context("缺少原檔雜湊")?;
        let ext = format(path)?;
        ensure!(
            format(args["name"].as_str().context("缺少成果名稱")?)? == ext,
            "修訂須保留原格式。"
        );
        let read:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM tool_receipts WHERE owner=$1 AND job=$2 AND name='read_file' AND result::jsonb->>'root'=$3 AND result::jsonb->>'path'=$4 AND result::jsonb->>'sha256'=$5)").bind(&row.owner).bind(&row.job).bind(root).bind(path).bind(sha).fetch_one(&self.db).await?;
        ensure!(read, "缺少本次工作對此版原檔的閱讀憑據。");
        let bytes = self.source_bytes(row, root, path).await?;
        ensure!(
            format!("{:x}", Sha256::digest(&bytes)) == sha,
            "來源已變更。"
        );
        Ok(pdf::edit_office_run(&bytes, &ext, args).await?)
    }
}

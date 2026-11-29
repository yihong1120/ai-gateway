//! Read and search the configured owner's mounted folders through the normal bounded readers.
mod publish;
use super::{Engine, Input};
use anyhow::{ensure, Context, Result};
pub(super) use company_agent::mounted_folders::{Grants, Policy};
use company_agent::{bound_reads, mounted_folders::fs};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use unicode_casefold::UnicodeCaseFold;
impl Engine {
    pub(super) async fn mounted_tool(
        &self,
        row: &Input,
        name: &str,
        args: &Value,
    ) -> Result<Value> {
        let alias = args["root"].as_str().context("file root missing")?;
        let grant = row
            .state
            .roles
            .as_ref()
            .and_then(|j| j.local.get(alias))
            .context("no file grant")?;
        if name != "search_files" {
            let path = args["path"].as_str().context("file path missing")?;
            let bytes = self.source_bytes(row, alias, path).await?;
            return match name {
                "read_file" if bound_reads::document::supports(args) => {
                    Ok(bound_reads::document::read_data(args, path, &bytes).await?)
                }
                "read_spreadsheet" if path.to_ascii_lowercase().ends_with(".xlsx") => {
                    Ok(bound_reads::document::spreadsheet(args, path, &bytes).await?)
                }
                _ => anyhow::bail!("unsupported file type"),
            };
        }
        let q = args["query"]
            .as_str()
            .context("invalid query")?
            .case_fold()
            .collect::<String>();
        let limit = args["limit"].as_u64().unwrap_or(10) as usize;
        let g = grant.clone();
        let (entries, mut incomplete) =
            tokio::task::spawn_blocking(move || fs::scan(&g.open()?)).await??;
        let (mut matches, mut examined, mut skipped) = (vec![], 0, 0);
        for mut item in entries {
            if matches.len() >= limit {
                incomplete = true;
                break;
            }
            let path = item["path"].as_str().context("invalid scanned file")?;
            if args["mode"] != "content" {
                if path.case_fold().collect::<String>().contains(&q) {
                    matches.push(item)
                }
                continue;
            }
            let request = json!({"root":alias,"path":path,"start":0,"limit":50});
            if !bound_reads::document::supports(&request) {
                skipped += 1;
                continue;
            }
            if examined == 12 {
                incomplete = true;
                break;
            }
            examined += 1;
            let bytes = self.source_bytes(row, alias, path).await?;
            match bound_reads::document::content_evidence(&request, path, &bytes, &q).await {
                Ok((hit, partial)) => {
                    if partial {
                        skipped += 1
                    }
                    if let Some((location, snippet)) = hit {
                        item["location"] = location;
                        item["snippet"] = json!(snippet);
                        item["sha256"] = json!(format!("{:x}", Sha256::digest(bytes)));
                        matches.push(item);
                    }
                }
                Err(_) => skipped += 1,
            }
        }
        Ok(
            json!({"root":alias,"matches":matches,"incomplete":incomplete||skipped>0,"skipped":skipped,"search_type":"literal","notice":"字面搜尋；可換查詢詞或指定 read_file。"}),
        )
    }
}

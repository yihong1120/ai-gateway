use crate::public_sources::{URI, public_host};
use anyhow::{Context, Result};
use percent_encoding::utf8_percent_encode;
use serde_json::Value;
pub struct Content {
    pub body: String,
    pub description: String,
    pub answer: String,
    pub done: bool,
}
impl Content {
    pub fn from_job(job: &Value) -> Result<Self> {
        let id = job["id"].as_str().context("missing job")?;
        let status = job["status"].as_str().context("missing status")?;
        let done = !matches!(status, "queued" | "running");
        let progress = job["progress"].as_str().unwrap_or("正在處理工作");
        let label = status_label(status);
        let description = if done {
            label.unwrap_or(progress)
        } else {
            progress
        }
        .to_owned();
        let answer = job["answer"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(progress)
            .to_owned();
        let body = if done {
            let mut lines = vec![
                format!("工作狀態：{}", label.unwrap_or(status)),
                answer.clone(),
                format!("[查看工作、下載與確認操作](/agents?job={id})"),
            ];
            for (i, file) in job["files"]
                .as_array()
                .context("invalid files")?
                .iter()
                .enumerate()
            {
                let url = file["url"].as_str().context("invalid file")?;
                if !(job["kind"] == "document" && answer.contains(&format!("]({url})"))) {
                    lines.push(format!("[下載檔案 {}]({url})", i + 1));
                }
            }
            for (i, source) in job["web_sources"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                let raw = source["url"].as_str().context("invalid source URL")?;
                public_host(raw).context("invalid public source")?;
                lines.push(format!(
                    "[網路來源 {}]({})",
                    i + 1,
                    utf8_percent_encode(raw, URI)
                ));
            }
            for notice in NOTICES {
                if job["notices"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|s| s == notice))
                {
                    lines.push(notice.to_owned())
                }
            }
            lines.join("\n\n")
        } else {
            format!("{description}\n\n[查看工作或取消](/agents?job={id})")
        };
        Ok(Self {
            body,
            description,
            answer,
            done,
        })
    }
}
fn status_label(s: &str) -> Option<&'static str> {
    Some(match s {
        "done" => "已完成",
        "needs_input" => "等待您補充資料",
        "partial" => "部分完成",
        "error" => "執行未完成",
        "queued" => "等待執行",
        "running" => "正在執行",
        "interrupted" => "執行已中斷",
        "cancelled" => "已取消",
        "awaiting_approval" => "等待您確認",
        _ => return None,
    })
}
const NOTICES: [&str; 3] = [
    "CAD 僅結構分析；未知物件、外參和字型可能不完整。不得據此宣稱已驗證整張施工圖或工程安全。",
    "OCR 可能誤字或漏字；僅辨識文字／區塊位置，不代表圖片內容、施工尺寸或整份文件已完整驗證。",
    "部分輸出的刪除結果待核對，未重送刪除。",
];

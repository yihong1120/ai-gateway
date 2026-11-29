//! Ephemeral company agent. Each invocation owns its input, permissions and model-step budget.
pub mod chat_render;
mod client;
mod config;
mod files;
pub mod mounted_folders;
mod office;
pub mod office_reader;
pub mod public_sources;
pub mod queue_view;
pub mod document_answer;
pub mod runtime;
pub mod source_snapshots;
pub mod synology;
pub mod work_inputs;
pub use office::{inspect_office, office_writer, render_office, OutputTargets};

pub use client::{ClientModel, GatewayStatus};
pub use config::{Config, Role, Route};
pub use files::Attachments;

use anyhow::{bail, ensure, Context, Result};
use futures::future::{join_all, BoxFuture, FutureExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Semaphore;

#[derive(Default)]
pub struct Permissions {
    pub delegate: BTreeSet<Role>,
    pub attachments: Attachments,
    pub outputs: OutputTargets,
}

fn function(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({"type":"function","function":{"name":name,"description":description,"parameters":{
        "type":"object","additionalProperties":false,"properties":properties,"required":required
    }}})
}

impl Permissions {
    fn tools(&self, role: Role) -> Vec<Value> {
        let mut tools = vec![];
        if role == Role::Coordinator {
            for sub in &self.delegate {
                tools.push(function(&format!("delegate_{}", sub.name()), "委派單一文字子任務；交回文字摘要。", json!({"task":{"type":"string","minLength":1,"maxLength":4000},"context":{"type":"string","maxLength":12000}}), &["task"]));
            }
        }
        if !self.attachments.names().is_empty() && role.can_read() {
            tools.push(function("read_file", "唯讀本次明確提供的文字附件，以 0 為起點逐行分頁。", json!({
                "root":{"type":"string","enum":["attachments"]},"path":{"type":"string"},
                "start":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":1,"maximum":50}
            }), &["root","path"]));
        }
        if !self.attachments.names().is_empty() && role.can_search() {
            tools.push(function("search_files", "只搜尋本次文字附件，可依名稱或內容字面搜尋。", json!({
                "root":{"type":"string","enum":["attachments"]},"query":{"type":"string","minLength":1,"maxLength":200},
                "mode":{"type":"string","enum":["name","content"]},"limit":{"type":"integer","minimum":1,"maximum":30}
            }), &["root","query"]));
        }
        tools.extend(self.outputs.tools(role));
        tools
    }
}

pub struct Agent {
    config: Config,
    model: ClientModel,
    permissions: Permissions,
}

impl Agent {
    pub fn new(config: Config, model: ClientModel, permissions: Permissions) -> Result<Self> {
        config.validate()?;
        ensure!(
            !permissions.delegate.contains(&Role::Coordinator),
            "cannot delegate to coordinator"
        );
        Ok(Self {
            config,
            model,
            permissions,
        })
    }

    pub async fn run(&self, role: Role, request: &str) -> Result<String> {
        ensure!(
            !request.trim().is_empty() && request.len() <= 128 * 1024,
            "task must be nonempty and at most 128 KiB"
        );
        let job = Job {
            agent: self,
            original: request,
            remaining: AtomicUsize::new(self.config.max_steps),
            slots: Semaphore::new(8),
            artifacts: office::Artifacts::default(),
        };
        job.run_role(role, request.to_owned()).await
    }
}

struct Job<'a> {
    agent: &'a Agent,
    original: &'a str,
    remaining: AtomicUsize,
    slots: Semaphore,
    artifacts: office::Artifacts,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delegate {
    task: String,
    #[serde(default)]
    context: String,
}

impl Job<'_> {
    fn run_role(&self, role: Role, input: String) -> BoxFuture<'_, Result<String>> {
        async move {
            let tools = self.agent.permissions.tools(role);
            let names: Vec<_> = tools.iter().filter_map(|t| t["function"]["name"].as_str()).collect();
            let attachments = if role == Role::Coordinator || role.can_read() || role.can_search() {
                self.agent.permissions.attachments.names()
            } else {vec![]};
            let system = format!("{}\n本次角色 {}\n{}\n本次執行僅提供以下工具：{}。附件 root 為 attachments，檔名清單 {}。本工作指定可產製檔名 {}，不可產製其他檔名。上述角色說明中的其他整合在本次均未啟用。使用一般文字交回結果。", include_str!("../prompts/common.md"), role.name(), role.prompt(), json!(names), json!(attachments), json!(self.agent.permissions.outputs.names()));
            let route = self.agent.config.route(role);
            let mut messages = vec![json!({"role":"system","content":system}), json!({"role":"user","content":input})];
            let mut used_ids = HashSet::new();
            loop {
                self.remaining.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1)).map_err(|_| anyhow::anyhow!("shared model step budget exhausted"))?;
                let message = {
                    let _permit = self.slots.acquire().await?;
                    self.agent.model.complete(&route, self.agent.config.model_timeout_seconds, &messages, &tools).await?
                };
                let calls = message.get("tool_calls").filter(|calls| !calls.is_null());
                let calls = match calls { Some(v) => v.as_array().context("invalid tool_calls")?.as_slice(), None => &[] };
                if calls.is_empty() {
                    let answer = message["content"].as_str().context("missing assistant text")?;
                    ensure!(!answer.trim().is_empty(), "empty assistant answer");
                    return Ok(answer.to_owned());
                }
                ensure!(calls.len() <= 16, "too many tool calls in one turn");
                let mut jobs = vec![];
                for call in calls {
                    let id = call["id"].as_str().context("missing tool call ID")?;
                    let name = call["function"]["name"].as_str().context("missing tool name")?;
                    ensure!(!id.is_empty() && id.len() <= 1024 && used_ids.insert(id.to_owned()), "invalid or duplicate tool call ID");
                    ensure!(call["type"] == "function" && names.contains(&name), "model requested unavailable tool");
                    let raw = call["function"]["arguments"].as_str().context("missing function arguments")?;
                    ensure!(raw.len() <= 64 * 1024, "tool arguments exceed size limit");
                    jobs.push(self.invoke(name, raw, id));
                }
                let receipts: Vec<Value> = join_all(jobs).await.into_iter().collect::<Result<_>>()?;
                messages.push(message);
                messages.extend(receipts);
            }
        }.boxed()
    }

    async fn invoke(&self, name: &str, raw: &str, id: &str) -> Result<Value> {
        let args = serde_json::from_str(raw);
        let result = match args {
            Err(_) => json!({"error":"invalid_arguments"}),
            Ok(args) => match name {
                "create_word" | "create_text" | "create_spreadsheet" | "create_slides"
                | "inspect_artifact" => self
                    .artifacts
                    .execute(&self.agent.permissions.outputs, name, &args)
                    .unwrap_or_else(
                        |e| json!({"error":"artifact_operation_failed","message":e.to_string()}),
                    ),
                "read_file" | "search_files" => {
                    let files = &self.agent.permissions.attachments;
                    let result = if name == "read_file" {
                        files.read(args)
                    } else {
                        files.search(args)
                    };
                    result.unwrap_or_else(
                        |e| json!({"error":"invalid_arguments","message":e.to_string()}),
                    )
                }
                _ => {
                    let Some(sub) = self
                        .agent
                        .permissions
                        .delegate
                        .iter()
                        .find(|role| name.strip_prefix("delegate_") == Some(role.name()))
                    else {
                        bail!("unavailable delegation");
                    };
                    match serde_json::from_value::<Delegate>(args) {
                        Ok(d)
                            if !d.task.trim().is_empty()
                                && d.task.chars().count() <= 4000
                                && d.context.chars().count() <= 12000 =>
                        {
                            let request = json!({"user_request":self.original,"task":d.task,"selected_context":d.context,"notice":"只執行 task 明確委派的子任務。"});
                            let answer = self.run_role(*sub, request.to_string()).await?;
                            json!({"delegated_to":sub.name(),"assignment_id":id,"summary":answer})
                        }
                        _ => json!({"error":"invalid_arguments"}),
                    }
                }
            },
        };
        Ok(json!({"role":"tool","tool_call_id":id,"content":result.to_string()}))
    }
}

pub mod bound_reads;

pub mod calendar_drafts;

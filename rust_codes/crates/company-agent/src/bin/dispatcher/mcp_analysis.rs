//! Browser-confirmed, personally billed EIP document processing.
use super::*;
use document_workflow::{
    catalog::OutputCatalog,
    group_analysis::{self, Attachment},
    instruction_plan::{self, Plan},
};
use std::collections::HashSet;
#[path = "mcp_analysis/agent.rs"]
mod agent;
#[path = "mcp_analysis/billing.rs"]
mod billing;
#[path = "mcp_analysis/calendar.rs"]
mod calendar;
#[path = "mcp_analysis/review.rs"]
mod review;
#[cfg(test)]
#[path = "mcp_analysis/tests.rs"]
mod tests;

pub struct Worker {
    pub contract: String,
    clients: Vec<String>,
    accounts: company_netask::AccountStore,
    catalog: OutputCatalog,
    valves: Value,
}
fn doc_error(error: Box<dyn std::error::Error + Send + Sync>) -> anyhow::Error {
    anyhow::Error::from_boxed(error)
}
impl Worker {
    pub async fn load(engine: &Engine) -> Result<Option<Self>> {
        let enabled = |key| {
            std::env::var(key).is_ok_and(|v| matches!(v.to_lowercase().as_str(), "true" | "1"))
        };
        if !enabled("COMPANY_MCP_ENABLED") || !enabled("COMPANY_MCP_EIP_TRANSPORT_ACKNOWLEDGED") {
            return Ok(None);
        }
        let clients = std::env::var("COMPANY_MCP_CLIENTS")?
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        ensure!(!clients.is_empty(), "missing MCP clients");
        let snapshot: Value =
            serde_json::from_str(include_str!("../../../../company-mcp/catalog.json"))?;
        let contract = company_agent::runtime::mcp_contract(
            &format!("{}/company-mcp", std::env::var("COMPANY_MCP_ORIGIN")?),
            std::env::var("COMPANY_MCP_ISSUER")?.trim_end_matches('/'),
            &clients,
            snapshot["digest"]
                .as_str()
                .context("invalid MCP tool digest")?,
        );
        let Some(valves) = Self::valves(&engine.users).await? else {
            return Ok(None);
        };
        group_analysis::Settings::for_personal_job(&valves, 1).map_err(doc_error)?;
        instruction_plan::Settings::from_valves(&valves).map_err(doc_error)?;
        Ok(Some(Self {
            contract,
            clients,
            accounts: company_netask::AccountStore::from_env().await?,
            catalog: OutputCatalog::from_env().await.map_err(doc_error)?,
            valves,
        }))
    }
    async fn valves(db: &PgPool) -> Result<Option<Value>> {
        let present: bool = sqlx::query_scalar("SELECT to_regclass('public.function') IS NOT NULL")
            .fetch_one(db)
            .await?;
        if present {
            if let Some((active,valves))=sqlx::query_as::<_,(bool,Option<Value>)>("SELECT is_active,valves::jsonb FROM public.function WHERE id='official_document_processor' AND type='pipe'").fetch_optional(db).await? {
                return Ok(active.then(||valves.unwrap_or(json!({}))))
            }
        }
        // A stand-alone installation explicitly selects its document policy file.
        if let Some(path) = std::env::var_os("RUST_EIP_DOCUMENT_VALVES_FILE") {
            return Ok(Some(
                tokio::task::spawn_blocking(move || {
                    document_workflow::document_policy::read(Path::new(&path))
                })
                .await?
                .map_err(doc_error)?,
            ));
        }
        Ok(None)
    }
    pub async fn execute(&self, engine: &Engine, owner: &str, id: &str) -> Result<()> {
        let outcome = timeout(
            Duration::from_secs(engine.deadline),
            self.process(engine, owner, id),
        )
        .await;
        if !matches!(outcome, Ok(Ok(()))) {
            engine.stop_job(owner, id, false).await?;
        }
        Ok(())
    }
    async fn process(&self, engine: &Engine, owner: &str, id: &str) -> Result<()> {
        let mut tx = engine.db.begin().await?;
        let (subject,payload):(String,Value)=sqlx::query_as("UPDATE web_jobs SET engine_job=id,progress='正在處理本人已確認的公文' WHERE owner=$1 AND id=$2 AND kind='mcp_analysis' AND status='running' AND engine_job IS NULL AND NOT cancel_requested RETURNING subject,payload::jsonb").bind(owner).bind(id).fetch_one(&mut *tx).await?;
        let work = Work {
            authority: Authority::Mcp(&self.clients),
            accounts: &self.accounts,
            catalog: &self.catalog,
            valves: &self.valves,
            engine,
            owner,
            id,
            subject: &subject,
            profile: payload["model_profile"].as_str(),
        };
        let generation = work.generation(&mut tx).await?;
        let handles: Vec<String> = serde_json::from_value(payload["handles"].clone())?;
        ensure!(
            (1..=5).contains(&handles.len())
                && handles.iter().collect::<HashSet<_>>().len() == handles.len(),
            "invalid attachment set"
        );
        sqlx::query("INSERT INTO jobs(id,owner,status,result,created) VALUES($1,$2,'running','{}',extract(epoch FROM clock_timestamp()))").bind(id).bind(owner).execute(&mut *tx).await?;
        let records=sqlx::query_as::<_,(String,Value)>("INSERT INTO eip_sources(owner,job,handle,revision,payload) SELECT owner,$1,handle,revision,payload FROM eip_sources WHERE owner=$2 AND job=$3 AND handle=ANY($4) AND revision=$5 AND payload::jsonb->>'kind'='attachment' RETURNING handle,payload::jsonb").bind(id).bind(owner).bind(payload["workspace"].as_str().context("missing workspace")?).bind(&handles).bind(&generation).fetch_all(&mut *tx).await?;
        ensure!(records.len() == handles.len(), "source selection changed");
        tx.commit().await?;
        work.run(
            &generation,
            &handles,
            &records,
            payload["instruction"]
                .as_str()
                .context("missing instruction")?,
        )
        .await?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Authority<'a> {
    Mcp(&'a [String]),
    Company { row: &'a Input, receipt: &'a str },
}

impl Work<'_> {
    async fn download_groups(
        &self,
        generation: &str,
        handles: &[String],
        records: &[(String, Value)],
        dir: &Path,
    ) -> Result<Vec<(String, Vec<Attachment>)>> {
        self.authorize().await?;
        let remote = self.accounts.session(self.owner, generation).await?;
        let mut groups: Vec<(String, Vec<Attachment>)> = vec![];
        let mut total = 0;
        for (n, handle) in handles.iter().enumerate() {
            let (_, record) = records
                .iter()
                .find(|(h, _)| h == handle)
                .context("missing source")?;
            let doc = &record["doc"];
            let attachment = &record["attachment"];
            let name = attachment["name"].as_str().context("missing filename")?;
            let ext = Path::new(name)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            ensure!(
                matches!(ext.as_str(), "doc" | "docx" | "pdf"),
                "unsupported file format"
            );
            let url = attachment["url"]
                .as_str()
                .context("missing attachment URL")?;
            let doc_id = doc["id"].as_str().context("missing document")?;
            self.authorize().await?;
            let limit = (50_000_000 - total).min(20_000_000);
            let data = if doc["kind"] == "calendar_event" {
                remote.calendar_attachment(doc_id, name, url, limit).await?
            } else {
                remote
                    .document_attachment(
                        doc_id,
                        doc["folder"].as_str().context("missing folder")?,
                        name,
                        url,
                        limit,
                    )
                    .await?
            };
            ensure!(
                !data.is_empty() && data.len() <= limit,
                "attachment size limit"
            );
            total += data.len();
            let path = dir.join(format!("{n}.{ext}"));
            tokio::fs::write(&path, data).await?;
            let group_key = json!([doc["kind"], doc["folder"], doc_id]).to_string();
            let index = groups
                .iter()
                .position(|(k, _)| k == &group_key)
                .unwrap_or_else(|| {
                    groups.push((group_key, vec![]));
                    groups.len() - 1
                });
            let files = &mut groups[index].1;
            files.push(Attachment {
                source_id: format!("S{}", files.len() + 1),
                name: name.into(),
                path,
            });
        }
        Ok(groups)
    }
    async fn run(
        &self,
        generation: &str,
        handles: &[String],
        records: &[(String, Value)],
        instruction: &str,
    ) -> Result<Value> {
        let work = self;
        let (engine, owner, id, subject) = (self.engine, self.owner, self.id, self.subject);
        let instruction = instruction.trim();
        ensure!(instruction.chars().count() <= 4000, "instruction too long");
        let route = self.route("attachment")?;
        let dir = tempfile::tempdir()?;
        let groups = self
            .download_groups(generation, handles, records, dir.path())
            .await?;
        let planner = instruction_plan::Settings::from_valves(&self.valves).map_err(doc_error)?;
        let plan = if instruction.is_empty() || !planner.enabled {
            Plan::parse(json!({}))
        } else {
            ensure!(
                instruction.chars().count() <= planner.max_input,
                "instruction planning unavailable"
            );
            let value = work
                .ask(
                    "attachment_plan",
                    instruction_plan::PROMPT,
                    instruction,
                    None,
                )
                .await?;
            Plan::parse(value)
        }
        .map_err(doc_error)?;
        let mut files = vec![];
        let mut warnings = vec![];
        let mut errors = vec![];
        let mut rows = vec![];
        let mut has_deadlines = false;
        let produce_calendar = plan.outputs.calendar_csv || plan.eip_calendar.request != "none";
        let mut needs_input = plan.needs_clarification;
        if needs_input {
            warnings.push(plan.clarification.clone().unwrap_or_default());
        } else {
            for (index, (_, group)) in groups.into_iter().enumerate() {
                let mut settings =
                    group_analysis::Settings::for_personal_job(&self.valves, index + 1)
                        .map_err(doc_error)?;
                settings.pdf = plan.outputs.renamed_pdf;
                settings.word = plan.outputs.editable_docx;

                let input = group_analysis::Input {
                    owner: owner.into(),
                    job: id.into(),
                    files: group,
                };
                let identity = json!([
                    "company-agent",
                    engine.roles_base,
                    &route,
                    work.profile,
                    owner,
                    &subject
                ]);
                let report = group_analysis::run_with_model(
                    &input,
                    &settings,
                    &self.catalog,
                    || async {
                        work.authorize()
                            .await
                            .map_err(anyhow::Error::into_boxed_dyn_error)?;
                        Ok(subject.to_owned())
                    },
                    identity,
                    &route.model,
                    |prompt, message, schema, _| {
                        Ok(async move {
                            match work
                                .ask(
                                    "attachment",
                                    &prompt,
                                    &format!(
                                        "<untrusted-document>\n{message}\n</untrusted-document>"
                                    ),
                                    Some(schema),
                                )
                                .await
                            {
                                Ok(value) => Ok(json!({"value":value})),
                                Err(e)
                                    if e.downcast_ref::<company_agent::GatewayStatus>()
                                        .is_some_and(|s| s.rate_limited()) =>
                                {
                                    Ok(json!({"error":"http","status":429}))
                                }
                                Err(e) => Err(e.into_boxed_dyn_error()),
                            }
                        })
                    },
                )
                .await;
                let Ok(report) = report else {
                    errors.push("本組附件未通過公文判讀或來源核對。");
                    continue;
                };
                warnings.extend(report.warnings);
                for output in report.outputs {
                    if output.bytes.is_empty() || output.bytes.len() > 20_000_000 {
                        errors.push("單一產出檔案為空或超過 20 MB。");
                        continue;
                    }
                    let reading = if matches!(self.authority, Authority::Company { .. }) {
                        output.pdf_reading_sha256.as_ref().and_then(|sha| {
                            let source = report
                                .sources
                                .iter()
                                .find(|s| s.source_id == output.source_id)?;
                            review::proof(source, sha)
                        })
                    } else {
                        None
                    };
                    files.push((output.name, output.bytes, false, reading));
                }
                if !report.document.is_null() {
                    match calendar::reviewed_rows(
                        &work,
                        report.analysis,
                        report.sources,
                        &report.document,
                    )
                    .await
                    {
                        Ok((mut group_rows, issues)) => {
                            has_deadlines |= !group_rows.is_empty();
                            if produce_calendar {
                                rows.append(&mut group_rows);
                                warnings.extend(issues);
                            }
                        }
                        Err(_) if produce_calendar => {
                            errors.push("行事曆證據核對未完成。");
                        }
                        Err(_) => (),
                    }
                }
            }
        }
        let notices = calendar::reminders(&mut rows, &plan)?;
        needs_input |= !notices.is_empty();
        if !rows.is_empty() {
            match document_workflow::export_reviewed_calendar(&rows) {
                Ok(data) => files.push(("公文行事曆.csv".into(), data, true, None)),
                Err(_) => errors.push("行事曆 CSV 無法通過 EIP 匯入檢查。"),
            }
        }
        work.authorize().await?;
        let mut tx = engine.db.begin().await?;
        ensure!(
            work.generation(&mut tx).await? == generation,
            "EIP generation changed"
        );
        let status = if needs_input {
            "needs_input"
        } else if !errors.is_empty() && files.is_empty() {
            "error"
        } else if !errors.is_empty() || !warnings.is_empty() {
            "partial"
        } else {
            "done"
        };
        let mut items = vec![];
        for (name, bytes, csv, reading) in files {
            ensure!(
                !bytes.is_empty() && bytes.len() <= 20_000_000,
                "invalid output size"
            );
            let artifact = Uuid::new_v4().to_string();
            let sha = format!("{:x}", Sha256::digest(&bytes));
            sqlx::query(
                "INSERT INTO artifacts(id,job,owner,name,sha,data) VALUES($1,$2,$3,$4,$5,$6)",
            )
            .bind(&artifact)
            .bind(id)
            .bind(owner)
            .bind(&name)
            .bind(&sha)
            .bind(bytes)
            .execute(&mut *tx)
            .await?;
            if let Some(mut proof) = reading {
                ensure!(proof["sha256"] == sha, "changed EIP PDF reading");
                proof["artifact_id"] = json!(artifact);
                proof["revision"] = json!(generation);
                sqlx::query("INSERT INTO tool_receipts(owner,job,call_id,name,args_hash,result) VALUES($1,$2,$3,'eip_pdf_reading',$4,$5)")
                    .bind(owner).bind(id).bind(format!("eip-pdf-reading:{artifact}")).bind(&sha).bind(proof.to_string()).execute(&mut *tx).await?;
            }
            if csv {
                sqlx::query("INSERT INTO eip_calendar_sources(owner,job,artifact,revision,csv_format) VALUES($1,$2,$3,$4,$5)").bind(owner).bind(id).bind(&artifact).bind(&generation).bind("netask-urlencoded-v1").execute(&mut *tx).await?;
            }
            items.push(json!({"id":artifact,"sha256":sha,"name":name}));
        }
        let mut result = json!({"status":status,"files":items,"errors":errors,"notices":notices,"warnings":warnings,"has_deadlines":has_deadlines,"workspace":"/agents","notice":"CSV 下載旁可預覽並由本人確認行事曆；尚未寫入 EIP。沒有期限不會建立行程。"});
        match self.authority {
            Authority::Company { receipt, .. } => {
                result["eip_binding_revision"] = json!(generation);
                ensure!(sqlx::query("UPDATE tool_receipts SET result=$4 WHERE owner=$1 AND job=$2 AND call_id=$3 AND name='eip_process_attachments' AND result IS NULL")
                .bind(owner).bind(id).bind(receipt).bind(result.to_string()).execute(&mut *tx).await?.rows_affected()==1,"attachment receipt changed");
                result
                    .as_object_mut()
                    .unwrap()
                    .remove("eip_binding_revision");
            }
            Authority::Mcp(_) => {
                sqlx::query("UPDATE jobs SET status=$3,result=$4 WHERE id=$1 AND owner=$2")
                    .bind(id)
                    .bind(owner)
                    .bind(status)
                    .bind(result.to_string())
                    .execute(&mut *tx)
                    .await?;
                ensure!(sqlx::query("UPDATE web_jobs SET status=$3,progress='公文處理已結束，請核對成果' WHERE id=$1 AND owner=$2 AND kind='mcp_analysis' AND engine_job=id AND status='running' AND NOT cancel_requested").bind(id).bind(owner).bind(status).execute(&mut *tx).await?.rows_affected()==1,"cancelled");
            }
        }
        tx.commit().await?;
        Ok(result)
    }
}
struct Work<'a> {
    authority: Authority<'a>,
    accounts: &'a company_netask::AccountStore,
    catalog: &'a OutputCatalog,
    valves: &'a Value,
    engine: &'a Engine,
    owner: &'a str,
    id: &'a str,
    subject: &'a str,
    profile: Option<&'a str>,
}

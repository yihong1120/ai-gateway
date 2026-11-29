//! Multi-turn private reads use the ordinary specialised roles, model budgets and encrypted journal.
use super::*;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct BoundHistory {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) office_turn: bool,
    pub(super) parent: Vec<Value>,
    pub(super) child: Vec<Value>,
    reports: Vec<ChildReport>,
    evidence: Vec<Value>,
    feedback: Vec<Value>,
    pub(super) roots: Option<Vec<Value>>,
}
impl BoundHistory {
    fn produced_for(
        &self,
        assignment: &str,
        ids: &[Value],
        outputs: &[Value],
        files: &[Value],
    ) -> bool {
        ids.iter().all(|id| {
            files.iter().any(|file| {
                &file["id"] == id
                    && outputs.contains(&file["name"])
                    && self.evidence.iter().any(|receipt| {
                        receipt["producer_assignment"] == assignment
                            && &receipt["id"] == id
                            && receipt["sha256"] == file["sha256"]
                    })
            })
        })
    }
    fn assignment_reads(&self, assignment: &str) -> Vec<Value> {
        let mut reads = Vec::new();
        for evidence in &self.evidence {
            if evidence["review_assignment"] == assignment {
                if let Some(proof) = evidence.get("reviewed_artifact") {
                    if !reads.contains(proof) {
                        reads.push(proof.clone());
                    }
                }
            }
        }
        reads
    }
    pub(super) fn empty(&self) -> bool {
        !self.office_turn
            && self.parent.is_empty()
            && self.child.is_empty()
            && self.reports.is_empty()
            && self.evidence.is_empty()
            && self.feedback.is_empty()
            && self.roots.is_none()
    }
    pub(super) fn project(&self, result: &mut Value) {
        let mut sources = vec![];
        let mut statistics = vec![];
        let mut web = vec![];
        let mut reads: Vec<Value> = vec![];
        let mut notices = vec![];
        for item in &self.evidence {
            if let Some(e) = item.get("statistics_evidence") {
                if !statistics.contains(e) {
                    statistics.push(e.clone());
                }
            }
            if let Some(source) = item.get("source") {
                if !sources.contains(source) {
                    sources.push(source.clone());
                }
            }
            if let Some(items) = item["web_sources"].as_array() {
                for source in items {
                    if !web.contains(source) {
                        web.push(source.clone())
                    }
                }
            }
            if let Some(read) = item
                .get("read_result")
                .filter(|r| r["kind"] == "external_tool")
            {
                if !reads.contains(read) {
                    reads.push(read.clone());
                }
            } else if let Some(read) = item.get("read_result") {
                if let Some(prior) = reads
                    .iter_mut()
                    .find(|r| r["handle"] == read["handle"] && r["sha256"] == read["sha256"])
                {
                    let excerpt = format!(
                        "{}{}",
                        prior["excerpt"].as_str().unwrap_or_default(),
                        read["excerpt"].as_str().unwrap_or_default()
                    )
                    .chars()
                    .take(1000)
                    .collect::<String>();
                    *prior = read.clone();
                    prior["excerpt"] = json!(excerpt);
                } else {
                    reads.push(read.clone());
                }
            }
            if let Some(notice) = item["notice"].as_str() {
                if !notices.contains(&notice) {
                    notices.push(notice);
                }
            }
        }
        result["statistics_evidence"] = json!(statistics);
        result["sources"] = json!(sources);
        result["notices"] = json!(notices);
        result["web_sources"] = json!(web);
        result["read_results"] = json!(reads);
        result["tool_feedback"] = json!(self.feedback);
    }
}
fn eligible(journal: &Journal, role: Role, name: &str) -> bool {
    if journal.specialist
        && role == Role::Coordinator
        && (super::super::office_delivery::office_writer_tool(name)
            || name == "analyze_spreadsheet")
    {
        return false;
    }
    if role == Role::Coordinator && (name == "complete_job" || name.starts_with("delegate_")) {
        return true;
    }
    if role != Role::Coordinator && name == "complete_assignment" {
        return true;
    }
    journal.permits(name)
}
pub(super) fn catalogue(journal: &Journal, role: Role, mode: &str) -> Vec<Value> {
    let mut available: Vec<Value> = tools(role, mode)
        .iter()
        .filter(|t| {
            t["function"]["name"]
                .as_str()
                .is_some_and(|n| eligible(journal, role, n))
        })
        .cloned()
        .collect();
    if role == Role::Knowledge && !journal.concurrent_read {
        available.extend(journal.remote_tools.iter().flatten().map(|s| s.function()));
    }
    available
}
fn evidence(name: &str, args: &Value, value: &Value) -> Option<Value> {
    let mut item = json!({});
    if name.starts_with("external_") && value["queried_at"].is_string() {
        let mut proof = json!({"kind":"external_tool","server":value["server"],"tool":value["tool"],"source":value["source"],"queried_at":value["queried_at"]});
        if let Some(p) = value["result"].get("provenance").filter(|p| p.is_object()) {
            if p.to_string().len() <= 8192 {
                proof["provenance"] = p.clone()
            } else {
                proof["provenance_truncated"] = json!(true)
            }
        }
        item["read_result"] = proof;
    }
    if let Some(e) = value.get("statistics_evidence") {
        item["statistics_evidence"] = e.clone();
    }
    if let Some(items) = value.get("web_sources") {
        item["web_sources"] = items.clone();
    }
    if value["sha256"].is_string() && args["root"].is_string() {
        item["source"] = json!({"root":args["root"],"path":args["path"],"sha256":value["sha256"]});
    }
    if matches!(name, "eip_process_attachments" | "eip_calendar_prepare") {
        item["notice"] = value["notice"].clone();
    } else if name.starts_with("eip_") {
        item["notice"] = json!("EIP 查詢與下載可能更新已讀。");
    }
    if matches!(name, "read_ocr" | "understand_image") {
        item["notice"] = value["notice"].clone();
    }
    if name == "eip_read_attachment" && value["sha256"].is_string() {
        let excerpt = value["blocks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
            .chars()
            .take(1000)
            .collect::<String>();
        item["read_result"] = json!({"handle":args["handle"],"name":value["name"],"sha256":value["sha256"],"mode":value["mode"],"page":value["page"],"excerpt":excerpt});
    }
    if item.as_object().is_some_and(|v| !v.is_empty()) {
        return Some(item);
    }
    None
}
impl Engine {
    async fn admit_producers(
        &self,
        row: &Input,
        parent: &Turn,
        tasks: &mut [assignments::Assignment],
    ) -> Result<()> {
        let mut tx = self.db.begin().await?;
        self.check_bound_job(&mut tx, row).await?;
        sqlx::query(
            "SELECT id FROM jobs WHERE owner=$1 AND id=$2 AND NOT delivery_finalized FOR UPDATE",
        )
        .bind(&row.owner)
        .bind(&row.job)
        .fetch_one(&mut *tx)
        .await?;
        for task in tasks.iter_mut() {
            if let Some(ids) = task.args["requires_evidence"]
                .as_array()
                .filter(|ids| !ids.is_empty())
            {
                let verified = self.assignment_evidence(&mut tx, row, ids).await?;
                let mut content: Value = serde_json::from_str(&task.content)?;
                content["statistics_evidence"] = json!(verified);
                task.content = content.to_string();
            }
        }
        let specialist = row.state.roles.as_ref().is_some_and(|j| j.specialist);
        let has_outputs = |t: &assignments::Assignment| {
            t.args["outputs"].as_array().is_some_and(|o| !o.is_empty())
        };
        let plan = if tasks.iter().any(has_outputs) {
            sqlx::query_scalar("SELECT p.payload::jsonb FROM delivery_plans p WHERE p.owner=$1 AND p.job=$2 AND EXISTS(SELECT FROM tool_receipts t WHERE t.owner=p.owner AND t.job=p.job AND t.name='plan_delivery' AND t.result::jsonb=p.payload::jsonb)").bind(&row.owner).bind(&row.job).fetch_one(&mut *tx).await?
        } else {
            Value::Null
        };
        for (idx, task) in tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| specialist || has_outputs(t))
        {
            self.claim_office(
                &mut tx,
                row,
                task.role,
                &parent.id(&row.job, idx),
                &task.args,
                &plan,
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
    async fn bound_exchange(
        &self,
        row: &Input,
        role: Role,
        turn: &Turn,
        forced: Option<&str>,
    ) -> Result<(Vec<Value>, Vec<Value>, Vec<Value>)> {
        let j = row.state.roles.as_ref().context("missing role journal")?;
        let calls = turn.response["choices"][0]["message"]["tool_calls"]
            .as_array()
            .filter(|list| (1..=32).contains(&list.len()))
            .context("invalid bound role calls")?;
        let signed = super::super::gemini::route(&self.cfg.route(role).model);
        let mut messages = vec![turn.wire(&row.job, signed)?];
        let mut sources = vec![];
        let mut errors = vec![];
        let schemas = catalogue(j, role, &j.mode);
        for (idx, call) in calls.iter().enumerate() {
            let name = call["function"]["name"].as_str().unwrap_or("");
            let args = call["function"]["arguments"]
                .as_str()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .unwrap_or(Value::Null);
            let permitted = schemas
                .iter()
                .find(|t| t["function"]["name"] == name)
                .filter(|_| call["type"] == "function" && j.permits(name));
            let valid = if let Some(t) = permitted {
                let shape = &t["function"]["parameters"];
                let external = role == Role::Knowledge
                    && j.remote_tools.iter().flatten().any(|s| s.alias() == name);
                jsonschema::validator_for(shape)?.is_valid(&args)
                    && (external
                        || args.as_object().is_some_and(|o| {
                            o.keys().all(|k| shape["properties"].get(k).is_some())
                        }))
            } else {
                false
            };
            let office_parent = if role != Role::Coordinator {
                j.turns.get(j.turns.len().saturating_sub(2)).and_then(|t| {
                    let i = j.bound.reports.len();
                    let call = &t.response["choices"][0]["message"]["tool_calls"][i];
                    let args =
                        serde_json::from_str::<Value>(call["function"]["arguments"].as_str()?)
                            .ok()?;
                    Some((t.id(&row.job, i), args))
                })
            } else {
                None
            };
            let data=match (forced,valid) {
                (Some(reason),_)=>Err(reason),
                (None,false)=>Err("工具不在目前角色的可用範圍或參數不符。請使用已列出的工具，無法完成時回報 blocked。"),
                (None,true) if super::super::cad_delivery::is_writer(name) || matches!(name,"plan_delivery"|"validate_delivery"|"edit_spreadsheet"|"edit_text_run"|"edit_artifact_text_run"|"supersede_artifact"|"create_text"|"create_slides"|"create_word"|"create_spreadsheet_report"|"create_spreadsheet")=>self.office_call(row,role,&turn.id(&row.job,idx),name,&args,office_parent.as_ref().map(|(id,args)|(id.as_str(),args))).await.map_err(|_|"交付計畫、產檔角色或驗收不符；請先登記完整規格，依已委派檔名產檔、驗收並請 reviewer 讀回。已有草稿時不能重新產生。"),
                (None,true) if role==Role::Knowledge && j.remote_tools.as_ref().is_some_and(|tools|tools.iter().any(|s|s.alias()==name))=>{
                    let spec=j.remote_tools.iter().flatten().find(|s|s.alias()==name).context("missing external tool specification")?;
                    self.external_read(row,&turn.id(&row.job,idx),spec,&args).await.map_err(|_|"外部工具查詢未完成，請確認登入、來源與工具權限。")
                }
                (None,true) if name=="propose_publish" && calls.len()!=1 =>Err("存檔申請必須單獨提出，並等待本人確認。"),
                (None,true) if name=="propose_publish"=>self.propose_local(row,&turn.id(&row.job,idx),&args).await.map_err(|_|"無法核對本次草稿、存檔授權或目的位置。若上次寫入結果不明，請本人檢查目的資料夾。"),
                (None,true) if name=="inspect_artifact"=>self.inspect_job_output(row,&args).await.map_err(|_|"無法驗證本人的工作草稿或讀取所選範圍。"),
                (None,true)=>self.bound_read(row,&turn.id(&row.job,idx),name,&args).await.map_err(|_|"未取得可驗證的工具結果。請檢查範圍與參數，或在成果說明列入限制。"),
            };
            // A revoked grant aborts the turn even when an earlier read returned a cached receipt.
            let mut db = self.db.acquire().await?;
            self.check_bound_job(&mut db, row).await?;
            let output = match data {
                Ok(v) => {
                    if role != Role::Coordinator
                        && name == "analyze_spreadsheet"
                        && v["statistics_evidence"]["evidence_id"].is_string()
                    {
                        let parent = j
                            .turns
                            .get(j.turns.len().saturating_sub(2))
                            .context("missing analysis assignment")?;
                        sources.push(json!({"statistics_assignment":parent.id(&row.job,j.bound.reports.len()),"analysis":v["statistics_evidence"]}));
                    }
                    if role == Role::Reviewer
                        && name == "inspect_artifact"
                        && (v["blocks"].as_array().is_some_and(|b| !b.is_empty())
                            || v["spreadsheet"]["rows"]
                                .as_array()
                                .is_some_and(|b| !b.is_empty()))
                    {
                        let parent = j
                            .turns
                            .get(j.turns.len().saturating_sub(2))
                            .context("missing reviewer assignment")?;
                        sources.push(json!({"review_assignment":parent.id(&row.job,j.bound.reports.len()),"reviewed_artifact":{"id":v["artifact_id"],"sha256":v["sha256"]}}));
                    }
                    if j.specialist && super::super::office_delivery::office_writer_tool(name) {
                        let (assignment, _) = office_parent
                            .as_ref()
                            .context("missing specialist producer")?;
                        sources.push(json!({"producer_assignment":assignment,"id":v["id"],"sha256":v["sha256"]}));
                    }
                    if let Some(mut item) = evidence(name, &args, &v) {
                        if role != Role::Coordinator {
                            if let Some(parent) = j.turns.get(j.turns.len().saturating_sub(2)) {
                                item["assignment_id"] =
                                    json!(parent.id(&row.job, j.bound.reports.len()));
                            }
                        }
                        sources.push(item);
                    }
                    v
                }
                Err(reason) => {
                    errors.push(json!({"tool":name,"message":reason}));
                    json!({"status":"error","message":reason})
                }
            };
            messages.push(json!({"role":"tool","tool_call_id":turn.provider_id(&row.job,idx,signed),"content":output.to_string()}));
        }
        Ok((messages, sources, errors))
    }
    pub(super) async fn run_bound_roles(&self, row: &mut Input, request: String) -> Result<()> {
        loop {
            ensure!(
                serde_json::to_vec(&row.state)?.len() < 12_000_000,
                "bound job exceeds checkpoint limit"
            );
            let j = row.state.roles.as_ref().context("missing bound journal")?;
            let pending = j
                .turns
                .get(2 * j.completed.len()..)
                .context("invalid bound checkpoint")?;
            let (role, messages) = match pending {
                [] => {
                    let mut m = row.state.history.clone();
                    m.extend_from_slice(&j.bound.parent);
                    (Role::Coordinator, m)
                }
                [parent] if parent.role == "coordinator" => {
                    let reports = j.reports(&row.job);
                    let completion =
                        assignments::typed_completion(self, parent, "complete_job", true);
                    let mut missing_artifacts = false;
                    if let Some(c) = completion.as_ref() {
                        let mut db = self.db.acquire().await?;
                        let files = self.calendar_outputs(&mut db, row).await?;
                        missing_artifacts = (c["outcome"] == "completed"
                            && !self.delivery_ready(&mut db, row, &files).await?)
                            || !super::super::calendar_artifacts::valid_selection(
                                c,
                                &files,
                                &j.completed_artifact_reads(),
                                true,
                            );
                    }
                    let unresolved = completion.as_ref().is_some_and(|c| {
                        c["outcome"] == "completed" && super::unresolved(&reports)
                    });
                    if !unresolved && !missing_artifacts {
                        if let Some(c) = completion {
                            return self.finish_roles(row, c).await;
                        }
                    }
                    let calls = parent.response["choices"][0]["message"]["tool_calls"]
                        .as_array()
                        .context("missing coordinator calls")?;
                    let tasks = calls
                        .iter()
                        .map(|c| assignments::scoped_assignment(c, &request, &reports, j.office))
                        .collect::<Option<Vec<_>>>();
                    let mut tasks = tasks;
                    let mut claim_failed = false;
                    if let Some(items) = tasks.as_mut() {
                        if (j.specialist
                            || items.iter().any(|a| {
                                ["outputs", "requires_evidence"]
                                    .iter()
                                    .any(|k| a.args[*k].as_array().is_some_and(|o| !o.is_empty()))
                            }))
                            && self.admit_producers(row, parent, items).await.is_err()
                        {
                            claim_failed = true;
                            tasks = None;
                        }
                    }
                    if let Some(tasks) = tasks.filter(|v| !v.is_empty() && v.len() <= 32) {
                        let next = tasks
                            .get(j.bound.reports.len())
                            .context("invalid assignment index")?;
                        let mut m = vec![json!({"role":"user","content":next.content})];
                        m.extend_from_slice(&j.bound.child);
                        (next.role, m)
                    } else {
                        let reason = if claim_failed {
                            Some("檔案未列入不可變更的交付規格，或已由其他委派認領。")
                        } else if missing_artifacts {
                            Some("請以 validate_delivery 驗收已規劃的 Office 草稿，委派 reviewer 讀取每份成果，再以完整 artifact_ids 交付。")
                        } else {
                            unresolved.then_some("尚有未完成的委派，請先處理或回報實際限制。")
                        };
                        let (m, s, e) = self
                            .bound_exchange(row, Role::Coordinator, parent, reason)
                            .await?;
                        if self.pause_publication(row, &m).await? {
                            return Ok(());
                        }
                        let j = row.state.roles.as_mut().unwrap();
                        j.bound.parent.extend(m);
                        j.bound.evidence.extend(s);
                        j.bound.feedback.extend(e);
                        j.turns.pop();
                        self.save_state(row, None).await?;
                        continue;
                    }
                }
                [parent, child] if parent.role == "coordinator" => {
                    let calls = parent.response["choices"][0]["message"]["tool_calls"]
                        .as_array()
                        .context("missing coordinator calls")?;
                    let ordinal = j.bound.reports.len();
                    let next = assignments::scoped_assignment(
                        calls.get(ordinal).context("missing child call")?,
                        &request,
                        &j.reports(&row.job),
                        j.office,
                    )
                    .context("invalid bound assignment")?;
                    ensure!(child.role == next.role.name(), "bound role changed");
                    let mut completion =
                        assignments::typed_completion(self, child, "complete_assignment", true);
                    if let Some(c) = completion.as_mut() {
                        let mut db = self.db.acquire().await?;
                        let files = self.calendar_outputs(&mut db, row).await?;
                        let outputs = next.args["outputs"]
                            .as_array()
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);
                        let ids = c["artifact_ids"]
                            .as_array()
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);
                        let owned = outputs.is_empty()
                            || c["outcome"] != "completed"
                            || (outputs.len() == ids.len()
                                && outputs.iter().all(|name| {
                                    files
                                        .iter()
                                        .any(|f| &f["name"] == name && ids.contains(&f["id"]))
                                }));
                        let assignment = parent.id(&row.job, ordinal);
                        let own_drafts = !j.specialist
                            || !matches!(next.role, Role::Data | Role::Document)
                            || j.bound.produced_for(&assignment, ids, outputs, &files);
                        if owned
                            && own_drafts
                            && super::super::calendar_artifacts::valid_selection(
                                c,
                                &files,
                                &[],
                                false,
                            )
                        {
                            let ids = c["artifact_ids"]
                                .as_array()
                                .context("missing artifact ids")?;
                            c["artifacts"] = json!(files
                                .iter()
                                .filter(|f| ids.contains(&f["id"]))
                                .collect::<Vec<_>>());
                            let assignment = parent.id(&row.job, ordinal);
                            let evidence = j
                                .bound
                                .evidence
                                .iter()
                                .filter(|e| e["assignment_id"] == assignment);
                            c["sources"] = json!(evidence
                                .clone()
                                .filter_map(|e| e.get("source"))
                                .collect::<Vec<_>>());
                            c["web_sources"] = json!(evidence
                                .clone()
                                .filter_map(|e| e["web_sources"].as_array())
                                .flatten()
                                .collect::<Vec<_>>());
                            c["statistics_evidence"] = json!(j
                                .bound
                                .evidence
                                .iter()
                                .filter(|e| e["statistics_assignment"] == assignment)
                                .map(|e| &e["analysis"])
                                .collect::<Vec<_>>());
                            if next.role == Role::Reviewer && c["outcome"] == "completed" {
                                c["reviewed_artifacts"] =
                                    json!(j.bound.assignment_reads(&parent.id(&row.job, ordinal)));
                            }
                        } else {
                            completion = None;
                        }
                    }
                    if let Some(done) = completion {
                        let (receipt, report) =
                            child_result(parent, child, &row.job, &next.args, &done, ordinal);
                        if ordinal + 1 < calls.len() {
                            let j = row.state.roles.as_mut().unwrap();
                            j.bound.reports.push(ChildReport { receipt, report });
                            j.bound.child.clear();
                            j.turns.pop();
                            self.save_state(row, None).await?;
                        } else {
                            let signed = super::super::gemini::route(
                                &self.cfg.route(Role::Coordinator).model,
                            );
                            let mut m = vec![parent.wire(&row.job, signed)?];
                            for (idx, s) in j
                                .bound
                                .reports
                                .iter()
                                .map(|r| &r.receipt)
                                .chain(std::iter::once(&receipt))
                                .enumerate()
                            {
                                m.push(json!({"role":"tool","tool_call_id":parent.provider_id(&row.job,idx,signed),"content":s}));
                            }
                            let j = row.state.roles.as_mut().unwrap();
                            j.bound.parent.extend(m);
                            j.bound.child.clear();
                            let mut group = std::mem::take(&mut j.bound.reports);
                            group.push(ChildReport { receipt, report });
                            let first = group.remove(0);
                            j.completed.push(Completed {
                                receipt: first.receipt,
                                report: first.report,
                                siblings: group,
                            });
                            self.save_role_receipt(row).await?;
                        }
                        continue;
                    }
                    let (m, s, e) = self.bound_exchange(row, next.role, child, None).await?;
                    if self.pause_publication(row, &m).await? {
                        return Ok(());
                    }
                    let j = row.state.roles.as_mut().unwrap();
                    j.bound.child.extend(m);
                    j.bound.evidence.extend(s);
                    j.bound.feedback.extend(e);
                    j.turns.pop();
                    self.save_state(row, None).await?;
                    continue;
                }
                _ => anyhow::bail!("invalid bound role checkpoint"),
            };
            if row.state.roles.as_ref().is_some_and(|j| {
                j.pins.has_nas()
                    && j.bound.roots.is_none()
                    && tools(role, &j.mode).iter().any(|t| {
                        t["function"]["name"] == "read_file"
                            || t["function"]["name"] == "search_files"
                    })
            }) {
                let roots = self.bound_roots(row).await;
                let j = row.state.roles.as_mut().unwrap();
                if roots.is_err() {
                    j.bound.feedback.push(
                        json!({"tool":"nas_roots","message":"無法從 NAS 確認可用的共用資料夾。"}),
                    );
                }
                j.bound.roots = Some(roots.unwrap_or_default());
            }
            if role == Role::Knowledge
                && row
                    .state
                    .roles
                    .as_ref()
                    .is_some_and(|j| j.remote_enabled && j.remote_tools.is_none())
            {
                let catalog = self
                    .external
                    .as_ref()
                    .context("configured MCP connection unavailable")?
                    .discover(row)
                    .await;
                let j = row
                    .state
                    .roles
                    .as_mut()
                    .context("missing remote catalogue scope")?;
                if catalog.is_err() {
                    j.bound.feedback.push(json!({"tool":"external_tools","message":"外部工具未取得已授權的唯讀目錄。"}));
                }
                j.remote_tools = Some(catalog.unwrap_or_default());
                self.save_state(row, None).await?;
            }
            let _slot = self.model_slots.acquire().await?;
            let (step, limit) = self.reserve(row, progress(role)).await?;
            let turn = self.role_response(row, role, messages, step, limit).await?;
            row.state.calls.push(turn.call());
            row.state.roles.as_mut().unwrap().turns.push(turn);
            self.save_state(row, None).await?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_file_reads_restrict_every_role_across_checkpoints() {
        let journal = Journal {
            concurrent_read: true,
            pins: super::super::super::bound::Bindings::parse(&json!({
                "nas_binding_revision":"0123456789abcdef0123456789abcdef",
                "eip_binding_revision":"also-bound"
            }))
            .unwrap(),
            remote_tools: Some(
                serde_json::from_value(json!([{
                    "server":{"name":"mock","url":"https://example.invalid","allowed_tools":["tool"]},
                    "name":"tool","alias":"external_mock_tool","description":"mock",
                    "schema":{"type":"object"},"fingerprint":"test"
                }]))
                .unwrap(),
            ),
            ..Default::default()
        };
        let restored: Journal =
            serde_json::from_value(serde_json::to_value(journal).unwrap()).unwrap();
        assert!(restored.scoped());
        assert!(restored.permits("read_file") && restored.permits("read_ocr"));
        let excluded = [
            "plan_delivery",
            "create_word",
            "propose_publish",
            "eip_query",
            "eip_calendar_prepare",
            "eip_process_attachments",
            "external_mock_tool",
            "understand_image",
            "fetch_url",
            "search_web",
            "new_tool",
        ];
        for name in excluded {
            assert!(
                !restored.permits(name),
                "unexpected execution permission for {name}"
            );
        }
        for role in std::iter::once(Role::Coordinator).chain(Role::SPECIALISTS) {
            for tool in catalogue(&restored, role, "hybrid") {
                let name = tool["function"]["name"].as_str().unwrap();
                assert!(!excluded.contains(&name), "unexpected {name} for {role:?}");
            }
        }
        let old = serde_json::to_value(Journal::default()).unwrap();
        assert!(old.get("concurrent_read").is_none());
        assert!(!serde_json::from_value::<Journal>(old).unwrap().concurrent_read);
    }
    #[test]
    fn specialist_preserves_its_scoped_catalogue_and_own_production_receipts() {
        let mut journal = Journal {
            specialist: true,
            office: true,
            ..Default::default()
        };
        assert!(journal.scoped());
        let coordinator = catalogue(&journal, Role::Coordinator, "hybrid");
        let offered = |tools: &[Value], n: &str| tools.iter().any(|t| t["function"]["name"] == n);
        assert!(offered(&coordinator, "plan_delivery") && offered(&coordinator, "delegate_data"));
        assert!(
            !offered(&coordinator, "create_word") && !offered(&coordinator, "analyze_spreadsheet")
        );
        assert!(offered(
            &catalogue(&journal, Role::Document, "hybrid"),
            "create_word"
        ));
        let files = [json!({"id":"draft","name":"record.docx","sha256":"version2"})];
        let ids = [json!("draft")];
        let outputs = [json!("record.docx")];
        journal
            .bound
            .evidence
            .push(json!({"producer_assignment":"old","id":"draft","sha256":"version2"}));
        journal
            .bound
            .evidence
            .push(json!({"producer_assignment":"new","id":"draft","sha256":"version1"}));
        assert!(!journal.bound.produced_for("new", &ids, &outputs, &files));
        assert!(!journal.bound.produced_for("old", &ids, &[], &files));
        assert!(journal.bound.produced_for("old", &ids, &outputs, &files));
        assert!(journal.bound.produced_for("read-only", &[], &[], &files));
        let old_journal = serde_json::to_value(Journal::default()).unwrap();
        assert!(old_journal.get("specialist").is_none());
        assert!(
            !serde_json::from_value::<Journal>(old_journal)
                .unwrap()
                .specialist
        );
    }
}

//! Verified job scope, model routing and personal usage receipts.
use super::{ActiveRequest, Authority, Work, Worker};
use anyhow::{ensure, Context, Result};
use company_agent::Route;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
impl Work<'_> {
    pub(super) async fn generation(&self, db: &mut sqlx::PgConnection) -> Result<String> {
        let clients = match self.authority {
            Authority::Company { row, .. } => {
                let generation = row
                    .state
                    .roles
                    .as_ref()
                    .and_then(|j| j.pins.eip_revision())
                    .context("missing company EIP grant")?;
                let _:String=sqlx::query_scalar("SELECT j.id FROM web_jobs w JOIN jobs j ON (j.owner,j.id)=(w.owner,w.engine_job) WHERE w.id=$1 AND w.owner=$2 AND w.subject=$3 AND w.engine_job=$4 AND w.kind='company' AND w.status='running' AND NOT w.cancel_requested AND NOT j.delivery_finalized FOR SHARE OF w,j")
                    .bind(&row.id).bind(&row.owner).bind(&row.subject).bind(&row.job).fetch_one(&mut *db).await?;
                self.engine.check_bound_job(db, row).await?;
                return Ok(generation.to_owned());
            }
            Authority::Mcp(clients) => clients,
        };
        let rev: Option<String> = sqlx::query_scalar(include_str!("../mcp_model_scope.sql"))
            .bind(self.id)
            .bind(self.owner)
            .bind(self.subject)
            .bind(clients)
            .fetch_optional(db)
            .await?;
        rev.filter(|s| !s.is_empty())
            .context("no current MCP grant")
    }
    pub(super) async fn authorize(&self) -> Result<()> {
        let rev = self
            .generation(&mut *self.engine.db.acquire().await?)
            .await?;
        ensure!(
            self.accounts.has_generation(self.owner, &rev).await?,
            "changed EIP account"
        );
        ensure!(
            Worker::valves(&self.engine.users).await?.as_ref() == Some(self.valves),
            "document policy changed"
        );
        self.engine.active(self.owner, self.subject).await
    }
    pub(super) fn route(&self, purpose: &str) -> Result<Route> {
        let catalog = &self.engine.role_catalog;
        let route = if let Some(profile) = self.profile {
            let mut value = catalog
                .profiles
                .get(profile)
                .context("unknown model profile")?
                .clone();
            let obj = value.as_object_mut().context("invalid model profile")?;
            obj.remove("description");
            obj.remove("supports_images");
            Some(value)
        } else if catalog.order.is_empty() {
            catalog.routes.get(purpose).cloned()
        } else {
            None
        };
        let route: Route = serde_json::from_value(
            route.unwrap_or_else(|| json!({"model":self.engine.cfg.model_name})),
        )?;
        route.validate()?;
        Ok(route)
    }
    pub(super) async fn ask(
        &self,
        purpose: &str,
        prompt: &str,
        message: &str,
        schema: Option<Value>,
    ) -> Result<Value> {
        let route = self.route(purpose)?;
        let _permit = self.engine.model_slots.acquire().await?;
        self.authorize().await?;
        let mut tx = self.engine.db.begin().await?;
        self.generation(&mut tx).await?;
        let limit = match self.authority {
            Authority::Mcp(_) => self.engine.analysis_steps,
            Authority::Company { .. } => {
                sqlx::query_scalar("SELECT step_limit FROM job_budgets WHERE owner=$1 AND job=$2")
                    .bind(self.owner)
                    .bind(self.id)
                    .fetch_one(&mut *tx)
                    .await?
            }
        };
        let step:i32=sqlx::query_scalar("INSERT INTO model_attempts(job,attempts) VALUES($1,1) ON CONFLICT(job) DO UPDATE SET attempts=model_attempts.attempts+1 WHERE model_attempts.attempts<$2 RETURNING attempts").bind(self.id).bind(limit).fetch_one(&mut *tx).await?;
        let key = format!("analysis:{step}");
        sqlx::query("INSERT INTO tool_receipts(owner,job,call_id,name,args_hash,result) VALUES($1,$2,$3,'billed_analysis',$4,NULL)").bind(self.owner).bind(self.id).bind(&key).bind(format!("{:x}",Sha256::digest(b"{}"))).execute(&mut *tx).await?;
        tx.commit().await?;
        self.engine
            .model_active
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let active = ActiveRequest(&self.engine.model_active);
        let result = self
            .engine
            .client
            .billed_json(
                &route,
                self.engine.cfg.model_timeout_seconds,
                self.subject,
                &[
                    json!({"role":"system","content":prompt}),
                    json!({"role":"user","content":message}),
                ],
                schema,
            )
            .await?;
        drop(active);
        let usage = json!({"input_tokens":result["usage"]["prompt_tokens"].as_u64().unwrap_or(0),"output_tokens":result["usage"]["completion_tokens"].as_u64().unwrap_or(0),"total_tokens":result["usage"]["total_tokens"].as_u64().unwrap_or(0)});
        let receipt = json!({"model":route.model,"purpose":purpose,"model_profile":self.profile,"usage":usage});
        sqlx::query("UPDATE tool_receipts SET result=$4 WHERE owner=$1 AND job=$2 AND call_id=$3")
            .bind(self.owner)
            .bind(self.id)
            .bind(key)
            .bind(receipt.to_string())
            .execute(&self.engine.db)
            .await?;
        let choice = &result["choices"][0];
        ensure!(choice["finish_reason"] == "stop", "incomplete model output");
        let content = choice["message"]["content"]
            .as_str()
            .context("invalid model answer")?
            .trim();
        ensure!(content.chars().count() <= 24000, "model answer too long");
        let clean = content
            .strip_prefix("```")
            .and_then(|c| c.strip_suffix("```"))
            .map(|s| {
                if s.get(..4)
                    .is_some_and(|tag| tag.eq_ignore_ascii_case("json"))
                {
                    &s[4..]
                } else {
                    s
                }
            })
            .unwrap_or(content)
            .trim();
        let result: Value = serde_json::from_str(clean)?;
        ensure!(result.is_object(), "invalid model JSON");
        self.authorize().await?;
        Ok(result)
    }
}

//! First specialist turns for a coordinator batch. Every paid reply has an independently
//! authenticated row. Tool execution waits for the original assignment-order barrier.
use super::{
    child_result, clean_completion, progress, Assignment, ChildReport, Completed, Engine, Input,
    Role, Turn,
};
use anyhow::{ensure, Context, Result};
use futures::{stream::FuturesUnordered, StreamExt, TryStreamExt};
use serde_json::json;
use std::collections::BTreeMap;

#[derive(Default)]
struct Batch {
    reports: BTreeMap<usize, Option<ChildReport>>,
    first: Option<Turn>,
}
impl Batch {
    fn record(
        &mut self,
        engine: &Engine,
        parent: &Turn,
        job: &str,
        index: usize,
        assignment: &Assignment,
        turn: Turn,
    ) {
        let report = clean_completion(engine, &turn, "complete_assignment").map(|value| {
            let (receipt, report) =
                child_result(parent, &turn, job, &assignment.args, &value, index);
            ChildReport { receipt, report }
        });
        if index == 0 && report.is_some() {
            self.first = Some(turn);
        }
        self.reports.insert(index, report);
    }
}

impl Engine {
    fn child_aad(&self, row: &Input, parent: i32, ordinal: usize, step: i32) -> Vec<u8> {
        serde_json::to_vec(&json!([
            "company-agent-rust-parallel",
            1,
            row.owner,
            row.job,
            row.subject,
            self.policy,
            parent,
            ordinal,
            step
        ]))
        .expect("scope JSON")
    }
    async fn parallel_turn(
        &self,
        row: &Input,
        parent: i32,
        index: usize,
        role: Role,
        content: String,
    ) -> Result<Turn> {
        let _slot = self.model_slots.acquire().await?;
        let (step, limit) = self
            .reserve_role(row, progress(role), Some((parent, index.try_into()?)))
            .await?;
        let result = self
            .role_response(
                row,
                role,
                vec![json!({"role":"user","content":content})],
                step,
                limit,
            )
            .await;
        let turn = match result {
            Ok(turn) => turn,
            Err(error) => {
                // Distinguish a confirmed HTTP rejection from an unknown delivery. The same
                // owner's explicit resume is required before either attempt may be sent again.
                if error
                    .downcast_ref::<company_agent::GatewayStatus>()
                    .is_some()
                {
                    sqlx::query(
                        "UPDATE rust_agent_parallel_v1 SET status='failed'
                         WHERE owner=$1 AND job=$2 AND parent=$3 AND ordinal=$4
                           AND step=$5 AND status='in_flight'",
                    )
                    .bind(&row.owner)
                    .bind(&row.job)
                    .bind(parent)
                    .bind(index as i32)
                    .bind(step)
                    .execute(&self.db)
                    .await?;
                }
                return Err(error);
            }
        };
        let sealed = self.seal(&turn, &self.child_aad(row, parent, index, step))?;
        let saved = sqlx::query(
            "UPDATE rust_agent_parallel_v1 r SET body=$6,status='returned'
             FROM web_jobs w WHERE r.owner=$1 AND r.job=$2 AND r.parent=$3 AND r.ordinal=$4
               AND r.step=$5 AND r.status='in_flight' AND w.owner=r.owner AND w.engine_job=r.job
               AND w.id=$7 AND w.status='running' AND NOT w.cancel_requested",
        )
        .bind(&row.owner)
        .bind(&row.job)
        .bind(parent)
        .bind(index as i32)
        .bind(step)
        .bind(sealed)
        .bind(&row.id)
        .execute(&self.db)
        .await?;
        ensure!(saved.rows_affected() == 1, "parallel claim lost");
        Ok(turn)
    }
    pub(super) async fn parallel_roles(
        &self,
        row: &mut Input,
        assignments: Vec<Assignment>,
    ) -> Result<bool> {
        let parent = row
            .state
            .roles
            .as_ref()
            .unwrap()
            .turns
            .last()
            .context("missing batch parent")?;
        let mut recorded = sqlx::query_as::<_, (i32, i32, String, Option<Vec<u8>>)>(
            "SELECT ordinal,step,status,body FROM rust_agent_parallel_v1
             WHERE owner=$1 AND job=$2 AND parent=$3 ORDER BY ordinal",
        )
        .bind(&row.owner)
        .bind(&row.job)
        .bind(parent.step)
        .fetch(&self.db);
        let mut batch = Batch::default();
        while let Some((ordinal, step, status, body)) = recorded.try_next().await? {
            let index = usize::try_from(ordinal)?;
            ensure!(
                index < assignments.len() && step > parent.step,
                "invalid parallel reservation"
            );
            match (status.as_str(), body) {
                ("returned", Some(mut body)) => {
                    let turn: Turn = serde_json::from_slice(
                        self.decrypt(&mut body, &self.child_aad(row, parent.step, index, step))?,
                    )?;
                    ensure!(
                        turn.role == assignments[index].role.name() && turn.step == step,
                        "parallel binding changed"
                    );
                    batch.record(self, parent, &row.job, index, &assignments[index], turn);
                }
                ("failed" | "in_flight", None) => {}
                _ => anyhow::bail!("invalid parallel request state"),
            }
        }
        drop(recorded);
        let (used, limit): (i32, i32) = sqlx::query_as(
            "SELECT m.attempts,b.step_limit FROM model_attempts m
             JOIN job_budgets b ON b.job=m.job WHERE b.owner=$1 AND m.job=$2",
        )
        .bind(&row.owner)
        .bind(&row.job)
        .fetch_one(&self.db)
        .await?;
        if assignments.len() - batch.reports.len() > usize::try_from(limit - used)? {
            return Ok(false);
        }
        {
            let mut pending = FuturesUnordered::new();
            let input = &*row;
            for (index, assignment) in assignments.iter().enumerate() {
                if !batch.reports.contains_key(&index) {
                    let future = self.parallel_turn(
                        input,
                        parent.step,
                        index,
                        assignment.role,
                        assignment.content.clone(),
                    );
                    pending.push(async move { Ok::<_, anyhow::Error>((index, future.await?)) });
                }
            }
            while let Some(next) = pending.next().await {
                let (index, turn) = next?;
                batch.record(self, parent, &row.job, index, &assignments[index], turn);
            }
        }
        let Some(mut reports) = batch.reports.into_values().collect::<Option<Vec<_>>>() else {
            return Ok(false);
        };
        // The normalized report is duplicated in the parent journal. Large provider replies stay
        // in the independent child rows and move intact to the authenticated v31 continuation.
        let primary = batch.first.context("missing first report")?;
        let added = serde_json::to_vec(&primary)?.len() + serde_json::to_vec(&reports)?.len() * 2;
        if serde_json::to_vec(&row.state)?.len() + added > 3_000_000 {
            return Ok(false);
        }
        row.state.calls.extend(
            reports
                .iter()
                .map(|child| child.report["model_calls"][0].clone()),
        );
        row.state
            .calls
            .sort_by_key(|c| c["step"].as_i64().unwrap_or_default());
        let first = reports.remove(0);
        let journal = row.state.roles.as_mut().unwrap();
        journal.turns.push(primary);
        journal.completed.push(Completed {
            receipt: first.receipt,
            report: first.report,
            siblings: reports,
        });
        self.save_role_receipt(row).await?;
        Ok(true)
    }
}

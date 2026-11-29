//! One pending proposal per sealed model turn. Only the existing authenticated HTTP
//! resume operation can supply a decision. An indeterminate filesystem write is never retried.
use super::*;
use crate::native_chat::chat_state::Snapshot;
use sqlx::PgConnection;
use uuid::Uuid;

fn args_fields(args: &Value) -> Result<(&str, &str, &str)> {
    Ok((
        args["artifact_id"].as_str().context("missing draft")?,
        args["root"].as_str().context("missing root")?,
        args["path"].as_str().context("missing path")?,
    ))
}
fn digest(args: &Value) -> String {
    format!("{:x}", Sha256::digest(bound_reads::json_text(args)))
}
fn public(receipt: &Value, status: &str) -> Result<Value> {
    let mut info = receipt
        .get("proposal")
        .context("incomplete publication receipt")?
        .clone();
    info["status"] = json!(status);
    info["notice"] = json!(match status {
        "pending" => "尚未寫入，必須使用者在 Agent 之外確認。",
        "done" => "已依使用者核准新增檔案。",
        "rejected" => "使用者拒絕存檔；草稿保留，請勿重新提出相同申請。",
        _ => anyhow::bail!("unresolved publication outcome"),
    });
    Ok(info)
}
fn decision_value(choice: &Value, id: &str) -> Result<&'static str> {
    ensure!(
        choice.as_object().is_some_and(|a| a.len() == 2) && choice["proposal_id"] == id,
        "decision does not match proposal"
    );
    match choice["decision"].as_str() {
        Some("approve") => Ok("approve"),
        Some("reject") => Ok("reject"),
        _ => anyhow::bail!("no valid decision"),
    }
}
impl Engine {
    pub(in crate::native_chat) async fn verify_publish_resume(
        &self,
        db: &mut PgConnection,
        owner: &str,
        job: &str,
        state: &Snapshot,
        choice: &Value,
    ) -> Result<()> {
        let (call, args) = state
            .roles
            .as_ref()
            .and_then(|j| j.publication(job))
            .context("no saved publication call")?;
        let (artifact, root, path) = args_fields(&args)?;
        let scope = state
            .roles
            .as_ref()
            .and_then(|j| j.local.get(root))
            .filter(|g| g.write)
            .context("folder is read-only")?;
        scope.open()?;
        let id = choice["proposal_id"]
            .as_str()
            .context("missing proposal decision")?;
        decision_value(choice, id)?;
        let ok:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM proposals p JOIN tool_receipts t ON (t.owner,t.job)=(p.owner,p.job) JOIN jobs j ON (j.owner,j.id)=(p.owner,p.job) WHERE p.owner=$1 AND p.job=$2 AND p.id=$3 AND p.artifact=$4 AND p.root=$5 AND p.path=$6 AND t.call_id=$7 AND t.name='propose_publish' AND t.args_hash=$8 AND t.result::jsonb#>>'{proposal,proposal_id}'=p.id AND EXISTS(SELECT FROM jsonb_array_elements(j.result::jsonb->'proposals') v WHERE v->>'proposal_id'=p.id) AND p.status IN ('pending','committing','done','rejected'))")
            .bind(owner).bind(job).bind(id).bind(artifact).bind(root).bind(path).bind(call).bind(digest(&args)).fetch_one(db).await?;
        ensure!(ok, "proposal no longer belongs to this turn");
        Ok(())
    }
    pub(in crate::native_chat) async fn pause_publication(
        &self,
        row: &Input,
        messages: &[Value],
    ) -> Result<bool> {
        let Some((call, args)) = row
            .state
            .roles
            .as_ref()
            .and_then(|j| j.publication(&row.job))
        else {
            return Ok(false);
        };
        let Some(body) = messages
            .get(1)
            .and_then(|m| m["content"].as_str())
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .filter(|v| v["status"] == "pending")
        else {
            return Ok(false);
        };
        let mut tx = self.db.begin().await?;
        self.check_bound_job(&mut tx, row).await?;
        let receipt:Value=sqlx::query_scalar("SELECT t.result::jsonb FROM tool_receipts t JOIN proposals p ON (p.owner,p.job,p.id)=(t.owner,t.job,t.result::jsonb#>>'{proposal,proposal_id}') WHERE t.owner=$1 AND t.job=$2 AND t.call_id=$3 AND t.name='propose_publish' AND t.args_hash=$4 AND p.status='pending' FOR UPDATE OF p")
            .bind(&row.owner).bind(&row.job).bind(call).bind(digest(&args)).fetch_one(&mut *tx).await?;
        ensure!(
            public(&receipt, "pending")? == body,
            "pending receipt differs from checkpoint"
        );
        let changed=sqlx::query("UPDATE web_jobs SET status='awaiting_approval',progress='草稿尚未寫入，等待本人核准或拒絕存檔',error_code=NULL WHERE owner=$1 AND subject=$2 AND id=$3 AND engine_job=$4 AND status='running' AND NOT cancel_requested AND payload::jsonb->>'decision' IS NULL").bind(&row.owner).bind(&row.subject).bind(&row.id).bind(&row.job).execute(&mut *tx).await?;
        ensure!(changed.rows_affected() == 1, "approval pause cancelled");
        sqlx::query("UPDATE jobs SET status='awaiting_approval',result=(result::jsonb || $3::jsonb)::text WHERE owner=$1 AND id=$2").bind(&row.owner).bind(&row.job).bind(json!({"status":"awaiting_approval","resumable":true,"proposals":[body]})).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(true)
    }
    pub(in crate::native_chat) async fn propose_local(
        &self,
        row: &Input,
        call: &str,
        args: &Value,
    ) -> Result<Value> {
        let (artifact, alias, path) = args_fields(args)?;
        let g = row
            .state
            .roles
            .as_ref()
            .and_then(|j| j.local.get(alias))
            .filter(|g| g.write)
            .context("no writable grant")?;
        let mut tx = self.db.begin().await?;
        self.check_bound_job(&mut tx, row).await?;
        let body:Value=sqlx::query_scalar("SELECT payload::jsonb FROM web_jobs WHERE owner=$1 AND subject=$2 AND id=$3 AND engine_job=$4 AND status='running' AND NOT cancel_requested FOR UPDATE").bind(&row.owner).bind(&row.subject).bind(&row.id).bind(&row.job).fetch_one(&mut *tx).await?;
        let (name,sha):(String,String)=sqlx::query_as("SELECT name,sha FROM artifacts WHERE owner=$1 AND job=$2 AND id=$3 AND lifecycle='draft' AND octet_length(data)<=20000000 AND sha=encode(sha256(data),'hex') FOR SHARE").bind(&row.owner).bind(&row.job).bind(artifact).fetch_one(&mut *tx).await?;
        let suffix = |p: &str| {
            Path::new(p)
                .extension()
                .and_then(|s| s.to_str())
                .map(str::to_ascii_lowercase)
        };
        ensure!(
            suffix(path).is_some() && suffix(path) == suffix(&name),
            "draft type differs"
        );
        let receipt:Option<(String,String,Value)>=sqlx::query_as("SELECT name,args_hash,result::jsonb FROM tool_receipts WHERE owner=$1 AND job=$2 AND call_id=$3").bind(&row.owner).bind(&row.job).bind(call).fetch_optional(&mut *tx).await?;
        let prior:Option<(String,String)>=sqlx::query_as("SELECT id,status FROM proposals WHERE owner=$1 AND job=$2 AND artifact=$3 AND root=$4 AND path=$5 FOR UPDATE").bind(&row.owner).bind(&row.job).bind(artifact).bind(alias).bind(path).fetch_optional(&mut *tx).await?;
        let hash = digest(args);
        let (id, status, receipt) = match (prior, receipt) {
            (Some((id, status)), Some((tool, h, r))) => {
                ensure!(
                    tool == "propose_publish"
                        && h == hash
                        && r["proposal"]["proposal_id"] == id
                        && r["proposal"]["sha256"] == sha,
                    "proposal changed"
                );
                (id, status, r)
            }
            (Some((id, status)), None) if matches!(status.as_str(), "done" | "rejected") => {
                let info = json!({"proposal":{"proposal_id":id,"artifact_id":artifact,"root":alias,"path":path,"name":name,"sha256":sha}});
                return public(&info, &status);
            }
            (None, None) if body["decision"].is_null() => {
                let (dir, _) = fs::destination(g.open()?, path)?;
                let id = Uuid::new_v4().to_string();
                let receipt = json!({"proposal":{"proposal_id":id,"artifact_id":artifact,"root":alias,"path":path,"name":name,"sha256":sha},"parent":fs::identity(&dir)?});
                sqlx::query("INSERT INTO proposals(id,job,owner,artifact,root,path,status) VALUES($1,$2,$3,$4,$5,$6,'pending')").bind(&id).bind(&row.job).bind(&row.owner).bind(artifact).bind(alias).bind(path).execute(&mut *tx).await?;
                sqlx::query("INSERT INTO tool_receipts(owner,job,call_id,name,args_hash,result) VALUES($1,$2,$3,'propose_publish',$4,$5)").bind(&row.owner).bind(&row.job).bind(call).bind(hash).bind(receipt.to_string()).execute(&mut *tx).await?;
                tx.commit().await?;
                return public(&receipt, "pending");
            }
            _ => anyhow::bail!("inconsistent prior proposal"),
        };
        if matches!(status.as_str(), "done" | "rejected") {
            return public(&receipt, &status);
        }
        ensure!(
            status == "pending",
            "previous write requires manual reconciliation"
        );
        if body["decision"].is_null() {
            return public(&receipt, "pending");
        }
        ensure!(
            body["operation"] == "resume",
            "approval requires authenticated resume"
        );
        let decision = decision_value(&body["decision"], &id)?;
        self.verify_publish_resume(&mut tx, &row.owner, &row.job, &row.state, &body["decision"])
            .await?;
        let approved = decision == "approve";
        let next = if approved { "committing" } else { "rejected" };
        let changed=sqlx::query("UPDATE proposals SET status=$4 WHERE owner=$1 AND job=$2 AND id=$3 AND status='pending'").bind(&row.owner).bind(&row.job).bind(&id).bind(next).execute(&mut *tx).await?;
        ensure!(changed.rows_affected() == 1, "decision already taken");
        if !approved {
            finish_decision(&mut tx, row, &id, "rejected").await?;
            tx.commit().await?;
            return public(&receipt, "rejected");
        }
        let (directory, leaf) = fs::destination(g.open()?, path)?;
        let parent: fs::Identity = serde_json::from_value(receipt["parent"].clone())?;
        ensure!(
            fs::identity(&directory)? == parent,
            "destination directory changed"
        );
        tx.commit().await?;
        // The committing claim is durable even if the following write, fsync or acknowledgement is interrupted.
        let mut tx = self.db.begin().await?;
        self.check_bound_job(&mut tx, row).await?;
        let bytes:Vec<u8>=sqlx::query_scalar("SELECT a.data FROM artifacts a JOIN proposals p ON (p.owner,p.job,p.artifact)=(a.owner,a.job,a.id) JOIN web_jobs w ON (w.owner,w.engine_job)=(a.owner,a.job) WHERE p.owner=$1 AND p.job=$2 AND p.id=$3 AND p.status='committing' AND a.sha=$4 AND a.sha=encode(sha256(a.data),'hex') AND lifecycle='draft' AND w.id=$5 AND w.subject=$6 AND w.status='running' AND NOT w.cancel_requested AND w.payload::jsonb#>>'{decision,proposal_id}'=p.id AND w.payload::jsonb#>>'{decision,decision}'='approve' FOR UPDATE OF w,p FOR SHARE OF a").bind(&row.owner).bind(&row.job).bind(&id).bind(sha).bind(&row.id).bind(&row.subject).fetch_one(&mut *tx).await?;
        self.local_roots
            .checked(
                &row.owner,
                &row.state.roles.as_ref().context("no file journal")?.local,
            )
            .await?;
        let (current, _) = fs::destination(g.open()?, path)?;
        ensure!(
            fs::identity(&current)? == parent,
            "destination changed before writing"
        );
        tokio::task::spawn_blocking(move || fs::publish(&current, &leaf, &bytes)).await??;
        sqlx::query("UPDATE proposals SET status='done' WHERE owner=$1 AND job=$2 AND id=$3 AND status='committing'").bind(&row.owner).bind(&row.job).bind(&id).execute(&mut *tx).await?;
        finish_decision(&mut tx, row, &id, "done").await?;
        tx.commit().await?;
        public(&receipt, "done")
    }
}
async fn finish_decision(db: &mut PgConnection, row: &Input, id: &str, status: &str) -> Result<()> {
    sqlx::query("UPDATE web_jobs SET payload=(payload::jsonb-'decision')::text WHERE owner=$1 AND id=$2 AND engine_job=$3 AND payload::jsonb#>>'{decision,proposal_id}'=$4").bind(&row.owner).bind(&row.id).bind(&row.job).bind(id).execute(&mut *db).await?;
    sqlx::query("UPDATE jobs SET status='running',result=(result::jsonb-'proposals'-'status')::text WHERE owner=$1 AND id=$2").bind(&row.owner).bind(&row.job).execute(&mut *db).await?;
    sqlx::query("INSERT INTO audit VALUES ($1,$2,'publish',$3,extract(epoch from now()))")
        .bind(&row.job)
        .bind(&row.owner)
        .bind(status)
        .execute(db)
        .await?;
    Ok(())
}

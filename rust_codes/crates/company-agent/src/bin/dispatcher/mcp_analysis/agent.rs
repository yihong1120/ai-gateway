//! A company Agent can process the job's own EIP attachments on its personal billing route.
use super::*;
use company_agent::bound_reads::{ascii_json, json_text};

fn selection(args: &Value) -> Result<(Vec<String>, String, String)> {
    let handles: Vec<String> = serde_json::from_value(args["handles"].clone())?;
    ensure!(
        (1..=5).contains(&handles.len())
            && handles.iter().all(|h| h.len() == 32
                && h.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
            && handles.iter().collect::<HashSet<_>>().len() == handles.len(),
        "invalid attachment handles"
    );
    let mut sorted = handles.clone();
    sorted.sort();
    let instruction = args["instruction"].as_str().unwrap_or_default();
    ensure!(instruction.chars().count() <= 4000, "instruction too long");
    let fingerprint = format!(
        "{:x}",
        Sha256::digest(json_text(&json!([sorted, instruction])))
    );
    let digest = format!(
        "{:x}",
        Sha256::digest(json_text(&json!({"fingerprint":fingerprint})))
    );
    Ok((handles, format!("eip_process:{fingerprint}"), digest))
}
impl Engine {
    pub(in super::super) async fn process_agent_attachments(
        &self,
        row: &Input,
        args: &Value,
    ) -> Result<Value> {
        let (handles, key, digest) = selection(args)?;
        let accounts = self.eip_accounts().await?;
        let catalog = self
            .paid_document_catalog
            .get_or_try_init(OutputCatalog::from_env)
            .await
            .map_err(doc_error)?;
        let valves = Worker::valves(&self.users)
            .await?
            .context("no EIP document processing settings")?;
        let work = Work {
            authority: Authority::Company { row, receipt: &key },
            accounts,
            catalog,
            valves: &valves,
            engine: self,
            owner: &row.owner,
            id: &row.job,
            subject: &row.subject,
            profile: args["model_profile"].as_str(),
        };
        work.route("attachment")?;
        work.authorize().await?;
        let mut tx = self.db.begin().await?;
        // Share the historical store's per-job mutation lock and semantic key across retries and tool-call IDs.
        let lock = Sha256::digest(format!(
            "{}:job:{}",
            self.schema,
            ascii_json(&json!([row.owner, row.job]).to_string())
        ));
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(i64::from_be_bytes(lock[..8].try_into()?))
            .execute(&mut *tx)
            .await?;
        let revision = work.generation(&mut tx).await?;
        let records=sqlx::query_as::<_,(String,Value)>("SELECT handle,payload::jsonb FROM eip_sources WHERE owner=$1 AND job=$2 AND revision=$3 AND handle=ANY($4) AND payload::jsonb->>'kind'='attachment' FOR SHARE")
            .bind(&row.owner).bind(&row.job).bind(&revision).bind(&handles).fetch_all(&mut *tx).await?;
        ensure!(
            records.len() == handles.len()
                && records.iter().all(|(_, r)| r["attachment"]["name"]
                    .as_str()
                    .and_then(|n| Path::new(n).extension()?.to_str())
                    .is_some_and(|s| matches!(
                        s.to_ascii_lowercase().as_str(),
                        "pdf" | "docx" | "doc"
                    ))),
            "missing or invalid owner-scoped EIP attachments"
        );
        if let Some((name,hash,raw))=sqlx::query_as::<_,(String,String,Option<String>)>("SELECT name,args_hash,result FROM tool_receipts WHERE owner=$1 AND job=$2 AND call_id=$3").bind(&row.owner).bind(&row.job).bind(&key).fetch_optional(&mut *tx).await?{
            ensure!(name=="eip_process_attachments" && hash==digest,"tool receipt changed");
            let mut saved:Value=serde_json::from_str(&raw.context("prior processing outcome unknown")?)?;
            ensure!(saved["eip_binding_revision"]==revision,"receipt generation unverified");
            saved.as_object_mut().context("invalid attachment receipt")?.remove("eip_binding_revision");
            return Ok(saved);
        }
        let used=sqlx::query("INSERT INTO tool_receipts(owner,job,call_id,name,args_hash,result) SELECT $1,$2,$3,'eip_process_attachments',$4,NULL WHERE (SELECT count(*) FROM tool_receipts WHERE owner=$1 AND job=$2 AND name='eip_process_attachments')<2").bind(&row.owner).bind(&row.job).bind(&key).bind(digest).execute(&mut *tx).await?;
        ensure!(
            used.rows_affected() == 1,
            "EIP processing batch limit exceeded"
        );
        tx.commit().await?;
        work.run(
            &revision,
            &handles,
            &records,
            args["instruction"].as_str().unwrap_or_default(),
        )
        .await
    }
}

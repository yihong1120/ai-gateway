//! Private prepared-calendar artifacts require owner-scoped byte verification and an
//! independent review before the coordinator can declare the whole delivery complete.
use super::{Engine, Input};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sqlx::{PgConnection, Row};
use std::collections::HashSet;

impl Engine {
    pub(super) async fn inspect_calendar(&self, row: &Input, args: &Value) -> Result<Value> {
        let id = args["artifact_id"].as_str().context("missing artifact")?;
        let mut db = self.db.acquire().await?;
        self.check_bound_job(&mut db, row).await?;
        let revision = row
            .state
            .roles
            .as_ref()
            .and_then(|j| j.pins.eip_revision())
            .context("missing private EIP binding")?;
        let (name,sha,bytes):(String,String,Vec<u8>)=sqlx::query_as(
            "SELECT a.name,a.sha,a.data FROM artifacts a JOIN eip_calendar_sources c ON (c.owner,c.job,c.artifact)=(a.owner,a.job,a.id) WHERE a.owner=$1 AND a.job=$2 AND a.id=$3 AND a.lifecycle='draft' AND c.revision=$4 AND octet_length(a.data) BETWEEN 1 AND 1048576 AND a.sha=encode(sha256(a.data),'hex')")
            .bind(&row.owner).bind(&row.job).bind(id).bind(revision).fetch_one(&mut *db).await?;
        let text = std::str::from_utf8(&bytes)?.trim_start_matches('\u{feff}');
        let start = args["start"].as_u64().unwrap_or(0) as usize;
        let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 50) as usize;
        let lines = text.lines().collect::<Vec<_>>();
        ensure!(start < lines.len(), "no blocks at selected position");
        let blocks=lines.iter().enumerate().skip(start).take(limit).map(|(i,line)| json!({"location":format!("line:{}",i+1),"text":line.chars().take(2000).collect::<String>()})).collect::<Vec<_>>();
        Ok(
            json!({"artifact_id":id,"name":name,"sha256":sha,"blocks":blocks,"total_blocks":lines.len(),"next_start":(start+limit<lines.len()).then_some(start+limit)}),
        )
    }
    pub(super) async fn inspect_job_output(&self, row: &Input, args: &Value) -> Result<Value> {
        let id = args["artifact_id"].as_str().context("missing artifact")?;
        let mut db = self.db.acquire().await?;
        self.check_bound_job(&mut db, row).await?;
        let files = self.calendar_outputs(&mut db, row).await?;
        let file = files
            .iter()
            .find(|f| f["id"] == id)
            .context("no such job artifact")?;
        if file["office"] != true && file["eip_document"] != true {
            drop(db);
            return self.inspect_calendar(row, args).await;
        }
        let name = file["name"]
            .as_str()
            .context("missing filename")?
            .to_owned();
        let sha = file["sha256"].as_str().context("missing sha256")?;
        let bytes:Vec<u8>=sqlx::query_scalar("SELECT data FROM artifacts WHERE owner=$1 AND job=$2 AND id=$3 AND sha=$4 AND sha=encode(sha256(data),'hex') AND lifecycle='draft'").bind(&row.owner).bind(&row.job).bind(id).bind(sha).fetch_one(&mut *db).await?;
        let pdf_reading: Option<Value> = if file["eip_document"] == true && name.ends_with(".pdf") {
            sqlx::query_scalar("SELECT result::jsonb FROM tool_receipts WHERE owner=$1 AND job=$2 AND call_id=$3 AND name='eip_pdf_reading' AND args_hash=$4 AND result::jsonb->>'artifact_id'=$5 AND result::jsonb->>'sha256'=$4 AND result::jsonb->>'revision'=$6")
                .bind(&row.owner).bind(&row.job).bind(format!("eip-pdf-reading:{id}")).bind(sha).bind(id)
                .bind(row.state.roles.as_ref().and_then(|j|j.pins.eip_revision())).fetch_optional(&mut *db).await?
        } else {
            None
        };
        drop(db);
        let sheet = args["sheet"].as_str().map(str::to_owned);
        let start = args["start"].as_u64().unwrap_or(0) as usize;
        let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 50) as usize;
        let mut result = if let Some(proof) = pdf_reading {
            let all = proof["blocks"].as_array().context("missing PDF reading")?;
            ensure!(start < all.len(), "PDF block out of range");
            json!({"blocks":all.iter().skip(start).take(limit).collect::<Vec<_>>(),"total_blocks":all.len(),"next_start":(start+limit<all.len()).then_some(start+limit),"notice":"依本次成果 PDF 的 SHA-256 核對逐頁文字與辨識行；圖像版面未經視覺檢查。"})
        } else if file["eip_document"] == true && name.ends_with(".docx") {
            tokio::task::spawn_blocking(move || {
                company_agent::inspect_office(&name, &bytes, start, limit, None)
            })
            .await??
        } else if file["eip_document"] == true || super::office_edits::format(&name).is_ok() {
            company_agent::bound_reads::document::read_data(args, &name, &bytes).await?
        } else if name.to_lowercase().ends_with(".dxf") {
            super::cad_delivery::inspect_dxf(&bytes, args).await?
        } else {
            tokio::task::spawn_blocking(move || {
                company_agent::inspect_office(&name, &bytes, start, limit, sheet.as_deref())
            })
            .await??
        };
        ensure!(
            result.to_string().len() <= 200_000,
            "selected output is too large; select fewer rows"
        );
        result["artifact_id"] = json!(id);
        result["sha256"] = json!(sha);
        result["name"] = file["name"].clone();
        Ok(result)
    }
    pub(super) async fn calendar_outputs(
        &self,
        db: &mut PgConnection,
        row: &Input,
    ) -> Result<Vec<Value>> {
        let revision = row.state.roles.as_ref().and_then(|j| j.pins.eip_revision());
        let office_enabled = row.state.roles.as_ref().is_some_and(|j| j.office);
        let files=sqlx::query(
            "SELECT a.id,a.name,a.sha,c.revision,a.lifecycle,octet_length(a.data) AS size,
             (a.sha=encode(sha256(a.data),'hex')) AS valid,
             EXISTS(SELECT 1 FROM tool_receipts t WHERE t.owner=a.owner AND t.job=a.job AND t.name IN ('create_word','create_spreadsheet_report','create_spreadsheet','create_slides','create_text','create_cad','edit_spreadsheet','edit_cad_text','edit_text_run','edit_artifact_text_run') AND t.result::jsonb->>'id'=a.id AND t.result::jsonb->>'name'=a.name AND t.result::jsonb->>'sha256'=a.sha) AS office,
             EXISTS(SELECT 1 FROM tool_receipts t WHERE t.owner=a.owner AND t.job=a.job AND t.name='eip_process_attachments'
                  AND t.result::jsonb->>'eip_binding_revision'=$3 AND (t.result::jsonb->'files') @> jsonb_build_array(jsonb_build_object('id',a.id,'name',a.name,'sha256',a.sha))) AS eip_processed,
             EXISTS(SELECT 1 FROM artifact_validations v WHERE (v.owner,v.job,v.artifact,v.sha)=(a.owner,a.job,a.id,a.sha) AND v.payload::jsonb->>'valid'='true') AS validated
             FROM artifacts a LEFT JOIN eip_calendar_sources c ON (c.owner,c.job,c.artifact)=(a.owner,a.job,a.id) WHERE a.owner=$1 AND a.job=$2 AND a.lifecycle<>'superseded' ORDER BY a.id LIMIT 31 FOR SHARE OF a")
            .bind(&row.owner).bind(&row.job).bind(revision).fetch_all(&mut *db).await?;
        ensure!(files.len() <= 30, "artifact limit exceeded");
        let mut output = Vec::new();
        for f in files {
            let office = f.get::<bool, _>("office");
            let name = f.get::<String, _>("name");
            let size = f.get::<i32, _>("size");
            let eip_document = f.get::<bool, _>("eip_processed")
                && f.get::<Option<String>, _>("revision").is_none()
                && name
                    .rsplit_once('.')
                    .is_some_and(|(_, ext)| matches!(ext, "pdf" | "docx"));
            let active = if eip_document {
                revision.is_some() && (1..=20_000_000).contains(&size)
            } else if office {
                office_enabled
                    && super::office_delivery::output_name(&name)
                    && (1..=20_000_000).contains(&size)
            } else {
                revision.is_some()
                    && f.get::<Option<String>, _>("revision").as_deref() == revision
                    && (1..=1048576).contains(&size)
            };
            ensure!(
                active && f.get::<bool, _>("valid") && f.get::<String, _>("lifecycle") == "draft",
                "unsupported or changed artifact"
            );
            output.push(json!({"id":f.get::<String,_>("id"),"sha256":f.get::<String,_>("sha"),"name":name,"eip_document":eip_document,"office":office,"validated":f.get::<bool,_>("validated")}));
        }
        Ok(output)
    }
}
pub(super) fn valid_selection(
    completion: &Value,
    files: &[Value],
    reads: &[Value],
    coordinator: bool,
) -> bool {
    let selected = completion["artifact_ids"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let ids: HashSet<_> = selected.iter().filter_map(Value::as_str).collect();
    if ids.len() != selected.len() || !ids.iter().all(|id| files.iter().any(|f| f["id"] == *id)) {
        return false;
    }
    !coordinator
        || completion["outcome"] != "completed"
        || (ids.len() == files.len()
            && files.iter().all(|f| {
                reads
                    .iter()
                    .any(|r| r["id"] == f["id"] && r["sha256"] == f["sha256"])
            }))
}
#[test]
fn completion_cannot_invent_or_omit_an_id_or_reuse_a_stale_review() {
    let f = json!({"id":"a","sha256":"sha"});
    let files = [f.clone()];
    let c = json!({"outcome":"completed","artifact_ids":["a"]});
    assert!(!valid_selection(&c, &files, &[], true));
    assert!(!valid_selection(
        &c,
        &files,
        &[json!({"id":"a","sha256":"stale"})],
        true
    ));
    assert!(!valid_selection(
        &json!({"outcome":"completed","artifact_ids":[]}),
        &files,
        &[f.clone()],
        true
    ));
    assert!(valid_selection(&c, &files, &[f], true));
    assert!(!valid_selection(
        &json!({"artifact_ids":["foreign"]}),
        &files,
        &[],
        false
    ));
}

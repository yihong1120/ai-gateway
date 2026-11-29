//! Grants for a WebUI job are its owner's active, immutable submission pins.
use super::{Engine, Input};
use anyhow::{ensure, Context, Result};
use company_agent::{
    bound_reads::{self, eip},
    synology::{
        self,
        binding::{self, Credentials},
    },
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::{collections::HashSet, path::PathBuf};
use zeroize::Zeroizing;

#[derive(Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Bindings {
    nas: Vec<String>,
    eip: Option<String>,
}
impl Bindings {
    pub(super) fn eip_revision(&self) -> Option<&str> {
        self.eip.as_deref()
    }
    pub(super) fn parse(body: &Value) -> Result<Self> {
        let mut nas: Vec<String> = serde_json::from_value(
            body.get("nas_binding_revisions")
                .cloned()
                .unwrap_or(json!([])),
        )?;
        if let Some(single) = body.get("nas_binding_revision").filter(|v| !v.is_null()) {
            let single = single.as_str().context("invalid NAS revision")?;
            if nas.is_empty() {
                nas.push(single.into())
            } else {
                ensure!(
                    nas.len() == 1 && nas[0] == single,
                    "NAS revision scope disagrees"
                )
            }
        }
        let mut prefixes = HashSet::new();
        ensure!(
            nas.len() <= 16
                && nas.iter().all(|r| r.len() == 32
                    && r.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    && prefixes.insert(&r[..8])),
            "invalid or ambiguous NAS revision"
        );
        let eip: Option<String> = serde_json::from_value(
            body.get("eip_binding_revision")
                .cloned()
                .unwrap_or(Value::Null),
        )?;
        ensure!(
            eip.as_ref().is_none_or(|r| (1..=128).contains(&r.len())
                && r.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))),
            "invalid EIP generation"
        );
        Ok(Self { nas, eip })
    }
    pub(super) fn empty(&self) -> bool {
        self.nas.is_empty() && self.eip.is_none()
    }
    pub(super) fn permits(&self, name: &str) -> bool {
        match name {
            "search_files" | "read_file" | "read_ocr" | "read_spreadsheet" => !self.nas.is_empty(),
            "eip_process_attachments"
            | "eip_calendar_prepare"
            | "eip_query"
            | "eip_attachments"
            | "eip_read_attachment"
            | "eip_calendar_query"
            | "eip_calendar_detail" => self.eip.is_some(),
            _ => super::bound_aux::permits(name, self.has_nas()),
        }
    }
    pub(super) fn has_nas(&self) -> bool {
        !self.nas.is_empty()
    }
}
enum NasRead {
    Data(Value),
    Bytes(Vec<u8>),
}
struct Grant<'a> {
    engine: &'a Engine,
    row: &'a Input,
}
impl eip::Grant for Grant<'_> {
    fn check<'a>(&'a self, db: &'a mut PgConnection, revision: &'a str) -> eip::GrantCheck<'a> {
        Box::pin(async move {
            let pins = &self
                .row
                .state
                .roles
                .as_ref()
                .ok_or(bound_reads::Error::Unavailable)?
                .pins;
            if pins.eip.as_deref() != Some(revision) {
                return Err(bound_reads::Error::Unavailable);
            }
            self.engine
                .check_bound_job(db, self.row)
                .await
                .map_err(|_| {
                    bound_reads::Error::Denied("binding_changed", "EIP 綁定或工作狀態已變更。")
                })
        })
    }
}
impl Engine {
    pub(super) async fn eip_accounts(&self) -> Result<&company_netask::AccountStore> {
        Ok(self
            .netask
            .get_or_try_init(company_netask::AccountStore::from_env)
            .await?)
    }
    pub(super) async fn check_pins(
        &self,
        db: &mut PgConnection,
        owner: &str,
        pins: &Bindings,
    ) -> Result<()> {
        if !pins.nas.is_empty() {
            let n:i64=sqlx::query_scalar("SELECT count(DISTINCT revision) FROM nas_bindings WHERE owner=$1 AND usable AND revision=ANY($2)").bind(owner).bind(&pins.nas).fetch_one(&mut *db).await?;
            ensure!(n == pins.nas.len() as i64, "NAS binding changed");
        }
        if let Some(rev) = &pins.eip {
            ensure!(
                self.eip_accounts()
                    .await?
                    .has_generation(owner, rev)
                    .await?,
                "EIP generation changed"
            );
        }
        Ok(())
    }
    pub(super) async fn check_bound_job(&self, db: &mut PgConnection, row: &Input) -> Result<()> {
        let Some(j) = row.state.roles.as_ref().filter(|j| j.scoped()) else {
            return Ok(());
        };
        self.active(&row.owner, &row.subject).await?;
        let body:Value=sqlx::query_scalar("SELECT payload::jsonb FROM web_jobs WHERE owner=$1 AND subject=$2 AND id=$3 AND engine_job=$4 AND kind='company' AND status='running' AND NOT cancel_requested")
            .bind(&row.owner).bind(&row.subject).bind(&row.id).bind(&row.job).fetch_one(&mut *db).await?;
        ensure!(
            Bindings::parse(&body)? == j.pins,
            "submission binding changed"
        );
        if !j.files.empty() {
            j.files
                .recheck(
                    db,
                    &row.owner,
                    &row.id,
                    body["references"].as_array().map_or(0, Vec::len),
                )
                .await?;
        }
        ensure!(
            j.local.pins()
                == body
                    .get("mounted_roots")
                    .cloned()
                    .unwrap_or_else(|| json!({})),
            "submitted folder scope changed"
        );
        self.local_roots.checked(&row.owner, &j.local).await?;
        self.check_pins(db, &row.owner, &j.pins).await
    }
    pub(super) async fn nas_credentials(
        db: &mut PgConnection,
        owner: &str,
        rev: &str,
    ) -> Result<(Credentials, String)> {
        let (cipher,hash):(Vec<u8>,String)=sqlx::query_as("SELECT ciphertext,account_hash FROM nas_bindings WHERE owner=$1 AND revision=$2 AND usable").bind(owner).bind(rev).fetch_one(db).await?;
        let key = PathBuf::from(std::env::var_os("DATA_DIR").context("missing private state")?)
            .join("company_agent/nas.key");
        let c = binding::decrypt(&key, owner, rev, Zeroizing::new(cipher))
            .map_err(|_| anyhow::anyhow!("NAS credential binding changed"))?;
        let expected = std::env::var("COMPANY_AGENT_NAS_URL")?;
        ensure!(
            c.url == expected.trim_end_matches('/') && c.account_hash() == hash,
            "NAS origin or identity changed"
        );
        let ep = Url::parse(&c.url)?;
        synology::checked_origin(&ep).map_err(|_| anyhow::anyhow!("invalid NAS origin"))?;
        Ok((c, hash))
    }
    async fn tool_progress(&self, row: &Input, description: &str) {
        // Progress is best effort. A busy pool must not block the transfer holding its NAS lease.
        if let Some(mut db) = self.db.try_acquire() {
            let update = sqlx::query(
                "UPDATE web_jobs SET progress=$4 WHERE owner=$1 AND id=$2 AND engine_job=$3
                 AND status='running' AND NOT cancel_requested AND progress IS DISTINCT FROM $4",
            )
            .bind(&row.owner)
            .bind(&row.id)
            .bind(&row.job)
            .bind(description)
            .execute(&mut *db);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(1), update).await;
        }
    }

    async fn nas_session(
        &self,
        row: &Input,
        rev: &str,
        tool: &str,
        args: &Value,
    ) -> Result<NasRead> {
        self.tool_progress(
            row,
            match tool {
                "nas_roots" | "nas_list" => "正在取得 NAS 資料夾清單",
                "nas_search" => "正在搜尋 NAS 檔案",
                "nas_read"
                    if args["path"]
                        .as_str()
                        .is_some_and(|s| s.to_ascii_lowercase().ends_with(".pdf")) =>
                {
                    "正在讀取 NAS 的 PDF 文件"
                }
                _ => "正在讀取 NAS 資料",
            },
        )
        .await;
        let (cred, hash) = {
            let mut db = self.db.acquire().await?;
            self.check_bound_job(&mut db, row).await?;
            Self::nas_credentials(&mut db, &row.owner, rev).await?
        };
        let lease = self
            .nas_sessions
            .lease(&row.owner, rev, &hash, &self.schema)?;
        let session = lease.session().await?;
        // A binding can be revoked and a job can be cancelled while DSM is logging in.
        self.check_bound_job(&mut *self.db.acquire().await?, row)
            .await?;
        let result = if tool == "download" {
            bound_reads::nas::read_bytes(
                &session,
                rev,
                args["root"].as_str().context("missing NAS root")?,
                args["path"].as_str().context("missing NAS path")?,
            )
            .await
            .map(NasRead::Bytes)
        } else if tool == "nas_read"
            && args["path"].as_str().is_some_and(|path| {
                std::path::Path::new(path)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("pptx"))
            })
        {
            use bound_reads::nas::PresentationProgress;
            let (send, mut updates) = tokio::sync::watch::channel(None);
            let read = row.presentations.read(&session, rev, args, move |phase| {
                send.send_replace(Some(phase));
            });
            let report = async {
                let mut next_download = tokio::time::Instant::now();
                while updates.changed().await.is_ok() {
                    if matches!(*updates.borrow(), Some(PresentationProgress::Download(_)))
                        && tokio::time::Instant::now() < next_download
                    {
                        // Coalesce chunks, then publish the latest percentage even if the
                        // connection stalls. Extraction can be shown immediately.
                        tokio::select! {
                            _ = tokio::time::sleep_until(next_download) => {},
                            _ = updates.wait_for(|p| matches!(p, Some(PresentationProgress::ReadSlides))) => {},
                        }
                    }
                    let phase = *updates.borrow_and_update();
                    let message = match phase {
                        Some(PresentationProgress::Download(percent)) => {
                            next_download =
                                tokio::time::Instant::now() + std::time::Duration::from_secs(5);
                            format!("正在下載 NAS 簡報（{percent}%）")
                        }
                        Some(PresentationProgress::ReadSlides) => {
                            "正在擷取簡報的投影片文字".to_owned()
                        }
                        None => continue,
                    };
                    self.tool_progress(row, &message).await;
                }
            };
            let (result, ()) = tokio::join!(read, report);
            result.map(NasRead::Data)
        } else {
            bound_reads::nas::perform(&session, rev, &cred, tool, args)
                .await
                .map(NasRead::Data)
        };
        drop(session);
        let logout = lease.finish().await;
        let result = result?;
        logout?;
        self.check_bound_job(&mut *self.db.acquire().await?, row)
            .await?;
        Ok(result)
    }
    pub(super) async fn nas_bytes(&self, row: &Input, root: &str, path: &str) -> Result<Vec<u8>> {
        let pins = &row.state.roles.as_ref().context("missing scope")?.pins;
        let rev = pins
            .nas
            .iter()
            .find(|r| root.starts_with(&format!("nas_{}_", &r[..8])))
            .context("NAS root unavailable")?;
        match self
            .nas_session(row, rev, "download", &json!({"root":root,"path":path}))
            .await?
        {
            NasRead::Bytes(bytes) => Ok(bytes),
            _ => anyhow::bail!("invalid NAS response"),
        }
    }
    async fn nas(&self, row: &Input, rev: &str, tool: &str, args: &Value) -> Result<Value> {
        match self.nas_session(row, rev, tool, args).await? {
            NasRead::Data(v) => Ok(v),
            _ => anyhow::bail!("invalid NAS response"),
        }
    }
    pub(super) async fn bound_roots(&self, row: &Input) -> Result<Vec<Value>> {
        let mut roots = vec![];
        for rev in &row
            .state
            .roles
            .as_ref()
            .context("missing role checkpoint")?
            .pins
            .nas
        {
            let batch = self.nas(row, rev, "nas_roots", &Value::Null).await?;
            roots.extend(
                batch
                    .as_array()
                    .context("invalid NAS roots")?
                    .iter()
                    .cloned(),
            );
        }
        Ok(roots)
    }
    pub(super) async fn bound_read(
        &self,
        row: &Input,
        id: &str,
        name: &str,
        args: &Value,
    ) -> Result<Value> {
        let pins = &row.state.roles.as_ref().context("missing scope")?.pins;
        let j = row.state.roles.as_ref().context("missing file journal")?;
        ensure!(j.permits(name), "tool is not in the job scope");
        if super::bound_aux::permits(name, pins.has_nas() || !j.files.empty() || !j.local.empty()) {
            return self.bound_aux(row, id, name, args).await;
        }
        if name.starts_with("eip_") {
            let rev = pins.eip.clone().context("missing EIP binding")?;
            let grant = Grant { engine: self, row };
            let scope = eip::Scope {
                db: &self.db,
                accounts: self.eip_accounts().await?,
                schema: &self.schema,
                owner: &row.owner,
                id: &row.job,
                rev,
                grant: &grant,
            };
            if name == "eip_process_attachments" {
                return self.process_agent_attachments(row, args).await;
            }
            if name == "eip_calendar_prepare" {
                return Ok(company_agent::calendar_drafts::prepare(&scope, args).await?);
            }
            return Ok(eip::execute(scope, name, args, Some(id)).await?);
        }
        let root = args["root"].as_str().context("NAS root missing")?;
        if name == "read_ocr" {
            return self.bound_ocr(row, root, args).await;
        }
        let mounted = j.local.get(root).is_some();
        let local = mounted || j.files.has(root);
        let rev = if local {
            None
        } else {
            Some(
                pins.nas
                    .iter()
                    .find(|r| root.starts_with(&format!("nas_{}_", &r[..8])))
                    .context("NAS root unavailable")?,
            )
        };
        let tool = match name {
            "read_file" => "nas_read",
            "search_files" => "nas_search",
            "read_spreadsheet" => "read_spreadsheet",
            _ => anyhow::bail!("unsupported read operation"),
        };
        // Persist a read once so a recovered model turn observes the same file version.
        let digest = format!("{:x}", Sha256::digest(bound_reads::json_text(args)));
        let mut tx = self.db.begin().await?;
        self.check_bound_job(&mut tx, row).await?;
        let previous:Option<(String,String,Option<String>)>=sqlx::query_as("SELECT name,args_hash,result FROM tool_receipts WHERE owner=$1 AND job=$2 AND call_id=$3").bind(&row.owner).bind(&row.job).bind(id).fetch_optional(&mut *tx).await?;
        if let Some((n, h, result)) = previous {
            ensure!(n == name && h == digest, "tool parameters changed");
            return Ok(serde_json::from_str(
                &result.context("prior NAS read outcome unavailable")?,
            )?);
        }
        sqlx::query("INSERT INTO tool_receipts(owner,job,call_id,name,args_hash,result) VALUES($1,$2,$3,$4,$5,NULL)").bind(&row.owner).bind(&row.job).bind(id).bind(name).bind(&digest).execute(&mut *tx).await?;
        tx.commit().await?;
        let data = if let Some(rev) = rev {
            self.nas(row, rev, tool, args).await?
        } else if mounted {
            self.mounted_tool(row, name, args).await?
        } else {
            self.upload_tool(row, name, args).await?
        };
        let mut tx = self.db.begin().await?;
        self.check_bound_job(&mut tx, row).await?;
        let updated=sqlx::query("UPDATE tool_receipts SET result=$6 WHERE owner=$1 AND job=$2 AND call_id=$3 AND name=$4 AND args_hash=$5 AND result IS NULL").bind(&row.owner).bind(&row.job).bind(id).bind(name).bind(digest).bind(data.to_string()).execute(&mut *tx).await?;
        ensure!(updated.rows_affected() == 1, "tool receipt changed");
        tx.commit().await?;
        Ok(data)
    }
    async fn bound_ocr(&self, row: &Input, root: &str, args: &Value) -> Result<Value> {
        let path = args["path"].as_str().context("missing NAS path")?;
        let page = args["page"].as_u64().unwrap_or(1) as usize;
        let suffix = std::path::Path::new(path)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        ensure!(
            matches!(suffix.as_str(), "pdf" | "png" | "jpg" | "jpeg")
                && (suffix == "pdf" || page == 1),
            "invalid OCR source"
        );
        let bytes = self.source_bytes(row, root, path).await?;
        let sha = format!("{:x}", Sha256::digest(&bytes));
        let key = format!("ocr:{sha}:{page}");
        let signature = bound_reads::canonical(&json!({"sha256":sha,"page":page}));
        let digest = format!("{:x}", Sha256::digest(&signature));
        let mut tx = self.db.begin().await?;
        self.check_bound_job(&mut tx, row).await?;
        let prior:Option<(String,Option<String>)>=sqlx::query_as("SELECT args_hash,result FROM tool_receipts WHERE owner=$1 AND job=$2 AND call_id=$3 AND name='ocr_page'").bind(&row.owner).bind(&row.job).bind(&key).fetch_optional(&mut *tx).await?;
        let raw = if let Some((hash, body)) = prior {
            ensure!(hash == digest, "OCR receipt changed");
            let value: Value =
                serde_json::from_str(&body.context("prior OCR result unavailable")?)?;
            tx.commit().await?;
            value
        } else {
            let taken=sqlx::query("INSERT INTO tool_receipts(owner,job,call_id,name,args_hash,result) SELECT $1,$2,$3,'ocr_page',$4,NULL WHERE (SELECT count(*) FROM tool_receipts WHERE owner=$1 AND job=$2 AND name='ocr_page')<10").bind(&row.owner).bind(&row.job).bind(&key).bind(&digest).execute(&mut *tx).await?;
            ensure!(taken.rows_affected() == 1, "OCR page budget exceeded");
            tx.commit().await?;
            let blocks = if suffix == "pdf" {
                let dir = tempfile::tempdir()?;
                let f = dir.path().join("input.pdf");
                tokio::fs::write(&f, &bytes).await?;
                bound_reads::pdf::ocr(&f, page).await?
            } else {
                let (png, _, _) = tokio::task::spawn_blocking(move || {
                    document_workflow::photos::vision_png(&bytes)
                })
                .await?
                .map_err(|_| anyhow::anyhow!("invalid image"))?;
                bound_reads::pdf::ocr_png(&png, page).await?
            };
            let value = json!({"page":page,"blocks":blocks,"notice":"OCR 辨識文字與區塊位置可能有誤。圖片頁在受限解析度下辨識，不能代替原圖校核。"});
            let mut tx = self.db.begin().await?;
            self.check_bound_job(&mut tx, row).await?;
            let applied=sqlx::query("UPDATE tool_receipts SET result=$4 WHERE owner=$1 AND job=$2 AND call_id=$3 AND result IS NULL").bind(&row.owner).bind(&row.job).bind(&key).bind(value.to_string()).execute(&mut *tx).await?;
            ensure!(applied.rows_affected() == 1, "lost OCR reservation");
            tx.commit().await?;
            value
        };
        let list = raw["blocks"].as_array().context("invalid OCR blocks")?;
        let start = args["start"].as_u64().unwrap_or(0) as usize;
        let end = start
            .saturating_add(args["limit"].as_u64().unwrap_or(3) as usize)
            .min(list.len());
        Ok(
            json!({"root":root,"path":path,"sha256":sha,"page":page,"notice":raw["notice"],"blocks":list.get(start..end).unwrap_or_default(),"total_blocks":list.len(),"next_start":(end<list.len()).then_some(end)}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const REV: &str = "01234567000000000000000000000000";
    #[test]
    fn legacy_and_explicit_scope_are_identical() {
        let old = Bindings::parse(&json!({"nas_binding_revision":REV})).unwrap();
        let pinned =
            Bindings::parse(&json!({"nas_binding_revisions":[REV],"nas_binding_revision":REV}))
                .unwrap();
        assert_eq!(old, pinned);
        assert!(!pinned.permits("eip_query"));
        assert!(!pinned.permits("eip_calendar_prepare"));
        assert!(pinned.permits("search_files") && pinned.permits("read_spreadsheet"));
    }
    #[test]
    fn ambiguous_malformed_or_conflicting_pins_fail() {
        let other = "01234567000000000000000000000001";
        for body in [
            json!({"nas_binding_revisions":[REV,other]}),
            json!({"nas_binding_revisions":[other],"nas_binding_revision":REV}),
            json!({"nas_binding_revisions":["x"]}),
            json!({"nas_binding_revisions":null}),
            json!({"eip_binding_revision":7}),
            json!({"eip_binding_revision":"outside/scope"}),
        ] {
            assert!(Bindings::parse(&body).is_err(), "{body}");
        }
        let eip = Bindings::parse(&json!({"eip_binding_revision":"a_B-c"})).unwrap();
        assert!(eip.permits("eip_calendar_detail") && !eip.permits("read_file"));
    }
}

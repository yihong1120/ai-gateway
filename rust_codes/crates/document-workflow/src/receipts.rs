//! Inspect, annotate and verify durable official-document output receipts.
use crate::{
    Result,
    catalog::{OutputCatalog, private_file},
    invalid,
};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Row, postgres::PgRow};
use std::{io::Read, path::Path, time::Duration};

const STATES: &[&str] = &[
    "writing",
    "unknown",
    "not_written",
    "stored",
    "deleting",
    "delete_unknown",
    "deleted",
];

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct OutputReceipt {
    pub id: String,
    pub owner: String,
    pub state: String,
    pub name: String,
    pub sha256: String,
    pub source: String,
    pub kind: String,
    pub job: Option<String>,
    pub size: u64,
    pub path: Option<String>,
    pub revision: i64,
    pub projection_pending: bool,
    pub review_required: bool,
}

impl OutputReceipt {
    pub(crate) fn require_same(&self, other: &Self) -> Result<()> {
        if self.id != other.id
            || self.owner != other.owner
            || self.name != other.name
            || self.sha256 != other.sha256
            || self.source != other.source
            || self.kind != other.kind
        {
            return Err(invalid("固定輸出識別的內容已變更，未覆寫或重送。"));
        }
        if self.size != 0 && other.size != 0 && self.size != other.size {
            return Err(invalid("輸出大小與收條不符，需核對。"));
        }
        if self.job.as_deref().is_some_and(|j| !j.is_empty())
            && other.job.as_deref().is_some_and(|j| !j.is_empty())
            && self.job != other.job
        {
            return Err(invalid("輸出工作與收條不符，需核對。"));
        }
        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct Verification {
    actor: String,
    outcome: &'static str,
    proof: Value,
}

impl OutputCatalog {
    pub(crate) fn decode_owned(&self, owner: &str, payload: &[u8]) -> Result<Value> {
        let plaintext = self
            .cipher
            .decrypt(std::str::from_utf8(payload)?)
            .map_err(|_| invalid("EIP 公文收條解密失敗。"))?;
        let mut envelope: Value = serde_json::from_slice(&plaintext)?;
        if envelope["owner"].as_str() != Some(owner) {
            return Err(invalid("EIP 公文收條擁有人不符。"));
        }
        envelope
            .as_object_mut()
            .and_then(|v| v.remove("value"))
            .ok_or_else(|| invalid("Invalid receipt payload."))
    }

    pub(crate) fn output_receipt(&self, row: &PgRow) -> Result<OutputReceipt> {
        let owner: String = row.try_get("owner")?;
        let mut data = self.decode_owned(&owner, row.try_get("payload")?)?;
        let fields = data
            .as_object_mut()
            .ok_or_else(|| invalid("Invalid receipt payload."))?;
        fields
            .entry("kind")
            .or_insert(json!("calendar_csv_pending_reminder"));
        fields.entry("size").or_insert(json!(0));
        for key in ["projection_pending", "review_required"] {
            fields.insert(key.into(), json!(row.try_get::<bool, _>(key)?));
        }
        for key in ["id", "state", "owner"] {
            fields.insert(key.into(), json!(row.try_get::<String, _>(key)?));
        }
        fields.insert("revision".into(), json!(row.try_get::<i64, _>("revision")?));
        Ok(serde_json::from_value(data)?)
    }

    pub async fn receipt(&self, owner: &str, id: &str) -> Result<OutputReceipt> {
        let query = format!(
            "SELECT * FROM {}.clarification_outputs WHERE id=$1 AND owner=$2",
            self.schema
        );
        let row = sqlx::query(&query)
            .bind(id)
            .bind(owner)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| invalid("No receipt exists for this owner and output ID."))?;
        self.output_receipt(&row)
    }

    pub(crate) fn review_status(&self, owner: &str, row: &PgRow) -> Result<Value> {
        let encrypted: Option<Vec<u8>> = row.try_get("review_evidence")?;
        let proof = match encrypted.filter(|v| !v.is_empty()) {
            Some(v) => self.decode_owned(owner, &v)?,
            None => json!({}),
        };
        Ok(
            json!({"updated":row.try_get::<f64,_>("updated")?,"review_required":row.try_get::<bool,_>("review_required")?,
            "review_reason":row.try_get::<Option<String>,_>("review_reason")?,"review_outcome":row.try_get::<Option<String>,_>("review_outcome")?,
            "mismatch_count":row.try_get::<i32,_>("mismatch_count")?,"proof":proof}),
        )
    }

    pub async fn list_receipts(
        &self,
        owner: &str,
        state: Option<&str>,
        limit: u16,
    ) -> Result<Vec<Value>> {
        if owner.is_empty()
            || state.is_some_and(|s| !STATES.contains(&s))
            || !(1..=100).contains(&limit)
        {
            return Err(invalid("Invalid receipt selection."));
        }
        let statement=format!("SELECT id,state,updated,review_required,review_reason,review_outcome,mismatch_count,review_evidence
            FROM {}.clarification_outputs WHERE owner=$1 AND ($2::text IS NULL OR state=$2) ORDER BY updated DESC,id DESC LIMIT $3",self.schema);
        let rows = sqlx::query(&statement)
            .bind(owner)
            .bind(state)
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                let mut result = self.review_status(owner, &row)?;
                result["id"] = json!(row.try_get::<String, _>("id")?);
                result["state"] = json!(row.try_get::<String, _>("state")?);
                Ok(result)
            })
            .collect()
    }

    pub async fn inspect_receipt(&self, owner: &str, id: &str) -> Result<Value> {
        let query = format!(
            "SELECT * FROM {}.clarification_outputs WHERE id=$1 AND owner=$2",
            self.schema
        );
        let row = sqlx::query(&query)
            .bind(id)
            .bind(owner)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| invalid("No receipt exists for this owner and output ID."))?;
        let receipt = self.output_receipt(&row)?;
        let verification = self.review_status(owner, &row)?;
        Ok(
            json!({"receipt":receipt,"verification":verification,"reviews":self.output_reviews(owner,id,50).await?}),
        )
    }

    pub(crate) async fn output_reviews(
        &self,
        owner: &str,
        id: &str,
        limit: u16,
    ) -> Result<Vec<Value>> {
        if !(1..=100).contains(&limit) {
            return Err(invalid("Invalid review limit."));
        }
        let query = format!(
            "SELECT * FROM {}.clarification_output_reviews WHERE output_id=$1 AND owner=$2 ORDER BY id DESC LIMIT $3",
            self.schema
        );
        let rows = sqlx::query(&query)
            .bind(id)
            .bind(owner)
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await?;
        let mut reviews = Vec::new();
        for row in rows {
            let mut review = self.decode_owned(owner, row.try_get("payload")?)?;
            if !review.is_object() {
                return Err(invalid("Invalid review metadata."));
            }
            for key in ["actor", "method", "outcome"] {
                review[key] = json!(row.try_get::<String, _>(key)?);
            }
            review["id"] = json!(row.try_get::<i64, _>("id")?);
            review["created"] = json!(row.try_get::<f64, _>("created")?);
            reviews.push(review);
        }
        Ok(reviews)
    }

    pub async fn annotate(
        &self,
        receipt: &OutputReceipt,
        actor: &str,
        outcome: &str,
        note: &str,
    ) -> Result<i64> {
        if !matches!(
            outcome,
            "needs_review" | "reported_missing" | "investigating"
        ) {
            return Err(invalid("Invalid review metadata."));
        }
        self.record_review(receipt, actor, "manual", outcome, note, &json!({}))
            .await
    }

    pub async fn reconcile(
        &self,
        receipt: &OutputReceipt,
        verification: &Verification,
    ) -> Result<i64> {
        self.record_review(
            receipt,
            &verification.actor,
            "webui_sha256",
            verification.outcome,
            "",
            &verification.proof,
        )
        .await
    }

    pub(crate) async fn record_review(
        &self,
        receipt: &OutputReceipt,
        actor: &str,
        method: &str,
        outcome: &str,
        note: &str,
        proof: &Value,
    ) -> Result<i64> {
        if !matches!(
            (method, outcome),
            (
                "manual",
                "needs_review" | "reported_missing" | "investigating"
            ) | (
                "webui_sha256",
                "verified" | "not_found" | "mismatch" | "unavailable"
            )
        ) || actor.trim().is_empty()
            || actor.chars().count() > 200
            || actor.contains(['\r', '\n', '\0'])
            || note.chars().count() > 2000
        {
            return Err(invalid("Invalid review metadata."));
        }
        if method == "webui_sha256" {
            if !matches!(
                outcome,
                "verified" | "not_found" | "mismatch" | "unavailable"
            ) {
                return Err(invalid("Invalid review metadata."));
            }
            let limit = if receipt.size == 0 {
                20_000_000
            } else {
                receipt.size
            };
            if outcome == "verified"
                && (proof["sha256"] != receipt.sha256
                    || !proof["bytes"].as_u64().is_some_and(|n| n <= limit))
            {
                return Err(invalid(
                    "Verified reviews require the matching content hash and byte count.",
                ));
            }
        }
        let protected = self
            .cipher
            .encrypt(&serde_json::to_vec(
                &json!({"owner":receipt.owner,"value":{"note":note,"proof":proof}}),
            )?)
            .into_bytes();
        let mut txn = self.pool.begin().await?;
        let query = format!(
            "SELECT * FROM {}.clarification_outputs WHERE id=$1 AND owner=$2 FOR UPDATE",
            self.schema
        );
        let current = sqlx::query(&query)
            .bind(&receipt.id)
            .bind(&receipt.owner)
            .fetch_optional(&mut *txn)
            .await?
            .ok_or_else(|| invalid("Receipt no longer exists."))?;
        let current = self.output_receipt(&current)?;
        current.require_same(receipt)?;
        if method == "webui_sha256"
            && matches!(
                current.state.as_str(),
                "deleting" | "delete_unknown" | "deleted"
            )
        {
            return Err(invalid(
                "Receipt changed during verification; inspect it again.",
            ));
        }
        if method == "webui_sha256" && outcome == "verified" {
            let query=format!("UPDATE {}.clarification_outputs SET state='stored',updated=EXTRACT(EPOCH FROM clock_timestamp()),revision=revision+1,
              projection_pending=(job_id IS NOT NULL),next_review=0,review_required=FALSE,review_outcome='verified',review_reason=NULL,mismatch_count=0 WHERE id=$1 AND owner=$2",self.schema);
            sqlx::query(&query)
                .bind(&receipt.id)
                .bind(&receipt.owner)
                .execute(&mut *txn)
                .await?;
        }
        let query = format!(
            "INSERT INTO {}.clarification_output_reviews(output_id,owner,actor,method,outcome,payload,created) VALUES($1,$2,$3,$4,$5,$6,EXTRACT(EPOCH FROM clock_timestamp())) RETURNING id",
            self.schema
        );
        let id = sqlx::query_scalar(&query)
            .bind(&receipt.id)
            .bind(&receipt.owner)
            .bind(actor)
            .bind(method)
            .bind(outcome)
            .bind(protected)
            .fetch_one(&mut *txn)
            .await?;
        txn.commit().await?;
        Ok(id)
    }
}

pub struct WebUiVerifier {
    client: Client,
    origin: Url,
    token: String,
}
impl WebUiVerifier {
    pub fn new(origin: &str, token_file: &Path) -> Result<Self> {
        let url = Url::parse(origin)?;
        // Verify the original spelling, including explicit default port 80.
        let suffix = origin
            .strip_prefix("http://127.0.0.1")
            .ok_or_else(|| invalid("Use the local loopback WebUI origin without a path."))?;
        if !suffix.is_empty()
            && !suffix
                .strip_prefix(':')
                .and_then(|s| {
                    s.parse::<u16>()
                        .ok()
                        .filter(|p| *p > 0 && s == p.to_string())
                })
                .is_some()
        {
            return Err(invalid(
                "Use the local loopback WebUI origin without a path.",
            ));
        }
        let mut body = String::new();
        private_file(token_file)?
            .take(32769)
            .read_to_string(&mut body)?;
        let token = body.trim();
        if token.is_empty()
            || token.chars().count() > 32768
            || token.chars().any(char::is_whitespace)
        {
            return Err(invalid("The token file must contain one bearer token."));
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            client,
            origin: url,
            token: token.into(),
        })
    }

    pub async fn principal(&self) -> Result<Value> {
        let principal: Value = self
            .client
            .get(self.origin.join("/api/v1/auths/")?)
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(principal)
    }

    pub async fn verify(&self, receipt: &OutputReceipt) -> Result<Verification> {
        let principal = self.principal().await?;
        let actor = principal["id"]
            .as_str()
            .filter(|s| !s.is_empty() && principal["role"] == "admin")
            .ok_or_else(|| invalid("WebUI administrator authentication is required."))?
            .to_owned();
        let (outcome, proof) = self
            .verify_content(receipt)
            .await
            .unwrap_or_else(|_| ("unavailable", json!({"reason":"webui_read_failed"})));
        Ok(Verification {
            actor,
            outcome,
            proof,
        })
    }

    async fn verify_content(&self, receipt: &OutputReceipt) -> Result<(&'static str, Value)> {
        let mut path = self.origin.clone();
        path.path_segments_mut()
            .map_err(|_| invalid("Invalid WebUI origin."))?
            .clear()
            .extend(["api", "v1", "files", &receipt.id]);
        let response = self
            .client
            .get(path.clone())
            .bearer_auth(&self.token)
            .send()
            .await?;
        if response.status() == 404 {
            return Ok(("not_found", json!({"reason":"file_not_found"})));
        }
        let item: Value = response.error_for_status()?.json().await?;
        let meta = &item["meta"];
        let data = &meta["data"];
        if !meta.is_object() || (!data.is_null() && !data.is_object()) {
            return Ok(("mismatch", json!({"reason":"invalid_file_metadata"})));
        }
        if item["id"] != receipt.id
            || item["user_id"] != receipt.owner
            || meta["file_hash"] != receipt.sha256
            || data["source_file_id"] != receipt.source
            || data["kind"] != receipt.kind
            || data["generated_by"] != "official_document_processor_pipe"
            || (!receipt.name.is_empty()
                && meta.get("name").unwrap_or(&item["filename"]) != &receipt.name)
        {
            return Ok((
                "mismatch",
                json!({"reason":"identity_or_provenance_mismatch"}),
            ));
        }
        path.path_segments_mut()
            .map_err(|_| invalid("Invalid WebUI origin."))?
            .push("content");
        path.set_query(Some("attachment=true"));
        let mut response = self
            .client
            .get(path)
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()?;
        let limit = if receipt.size == 0 {
            20_000_000
        } else {
            receipt.size
        };
        let mut size = 0u64;
        let mut digest = Sha256::new();
        while let Some(chunk) = response.chunk().await? {
            size += chunk.len() as u64;
            if size > limit {
                return Ok((
                    "mismatch",
                    json!({"reason":"file_size_limit","bytes":size,"limit":limit}),
                ));
            }
            digest.update(chunk);
        }
        let hex = format!("{:x}", digest.finalize());
        if hex != receipt.sha256 || (receipt.size != 0 && size != receipt.size) {
            Ok((
                "mismatch",
                json!({"reason":"content_mismatch","bytes":size,"sha256":hex}),
            ))
        } else {
            Ok(("verified", json!({"bytes":size,"sha256":hex})))
        }
    }
}

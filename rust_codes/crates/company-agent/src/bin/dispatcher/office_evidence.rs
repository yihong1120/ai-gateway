//! Resolve declared statistics only from this job's verified analysis operations.
use super::{list, Engine, Input};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::collections::{BTreeMap, HashSet};

pub(super) type Evidence = BTreeMap<String, Value>;

pub(super) fn requirements(input: &Value) -> Result<(HashSet<&str>, Vec<Value>)> {
    let mut keys = HashSet::new();
    let mut requirements = Vec::new();
    for r in list(input, "statistics") {
        ensure!(
            keys.insert(r["key"].as_str().context("須提供統計識別。")?),
            "統計識別重複。"
        );
        let mut rule = r.clone();
        if rule["start_row"].is_null() {
            rule["start_row"] = json!(1);
        }
        ensure!(
            rule["start_row"].as_u64().context("缺少起始列。")?
                <= rule["end_row"].as_u64().context("缺少結束列。")?,
            "統計範圍錯誤。"
        );
        requirements.push(rule);
    }
    Ok((keys, requirements))
}
impl Engine {
    pub(in super::super) async fn assignment_evidence(
        &self,
        db: &mut PgConnection,
        row: &Input,
        ids: &[Value],
    ) -> Result<Vec<Value>> {
        let mut result = Vec::new();
        let mut seen = HashSet::new();
        for requested in ids {
            let id = requested.as_str().context("無效的憑據識別。")?;
            ensure!(seen.insert(id), "重複引用統計憑據。");
            let mut proof: Value = sqlx::query_scalar(
                "SELECT payload::jsonb FROM analysis_evidence WHERE owner=$1 AND job=$2 AND id=$3",
            )
            .bind(&row.owner)
            .bind(&row.job)
            .bind(id)
            .fetch_one(&mut *db)
            .await?;
            proof["evidence_id"] = json!(id);
            result.push(proof);
        }
        self.verify_statistic_sources(row, result.iter()).await?;
        Ok(result)
    }
    pub(super) async fn plan_evidence(
        &self,
        db: &mut PgConnection,
        row: &Input,
        plan: &Value,
    ) -> Result<Evidence> {
        let mut evidence = Evidence::new();
        for rule in list(plan, "statistics") {
            let mut parameters = rule.clone();
            let key = parameters
                .as_object_mut()
                .context("無效的統計規格。")?
                .remove("key")
                .context("缺少統計識別。")?;
            let key = key.as_str().context("無效的統計識別。")?;
            let matches:Vec<(String,Value)>=sqlx::query_as("SELECT id,payload::jsonb FROM analysis_evidence WHERE owner=$1 AND job=$2 AND payload::jsonb->'parameters'=$3 AND payload::jsonb->>'algorithm'='constant_numeric_v1' AND payload::jsonb->>'tool'='analyze_spreadsheet' ORDER BY id")
                .bind(&row.owner).bind(&row.job).bind(parameters).fetch_all(&mut *db).await?;
            let versions: HashSet<_> = matches
                .iter()
                .map(|(_, p)| p["source"]["sha256"].as_str())
                .collect();
            ensure!(
                versions.len() == 1 && !versions.contains(&None),
                "缺少計畫所需統計或來源出現多個版本。"
            );
            let (id, mut p) = matches.into_iter().next().context("缺少統計。")?;
            p["evidence_id"] = json!(id);
            evidence.insert(key.to_owned(), p);
        }
        self.verify_statistic_sources(row, evidence.values())
            .await?;
        Ok(evidence)
    }
    async fn verify_statistic_sources<'a>(
        &self,
        row: &Input,
        proofs: impl Iterator<Item = &'a Value>,
    ) -> Result<()> {
        let mut seen = HashSet::new();
        for p in proofs {
            ensure!(
                p["tool"] == "analyze_spreadsheet" && p["algorithm"] == "constant_numeric_v1",
                "憑據不是已核對的試算表統計。"
            );
            let source = &p["source"];
            let root = source["root"].as_str().context("缺少來源。")?;
            let path = source["path"].as_str().context("缺少來源路徑。")?;
            let sha = source["sha256"].as_str().context("缺少來源雜湊。")?;
            ensure!(
                p["parameters"]["root"] == root && p["parameters"]["path"] == path,
                "統計範圍不符。"
            );
            if seen.insert((root, path, sha)) {
                let bytes = self.source_bytes(row, root, path).await?;
                ensure!(
                    format!("{:x}", Sha256::digest(bytes)) == sha,
                    "統計來源已變更。"
                );
            }
        }
        Ok(())
    }
}

pub(super) fn metric<'a>(s: &Value, evidence: &'a Evidence) -> Result<&'a Value> {
    let item = evidence
        .get(s["key"].as_str().context("缺少統計識別。")?)
        .context("找不到統計憑據。")?;
    item["result"]
        .get(s["metric"].as_str().context("缺少統計項目。")?)
        .context("找不到統計數值。")
}

/// Canonical decimal form keeps commas and scientific notation comparable without rounding
/// long identifiers or accepting a prefix of a different number.
fn decimal(s: &str) -> Option<(bool, String, i32)> {
    let s = s.trim_start_matches('+');
    let negative = s.starts_with('-');
    let s = s.strip_prefix('-').unwrap_or(s);
    let (digits, exponent) = s.split_once(['e', 'E']).unwrap_or((s, "0"));
    let exp: i32 = exponent.parse().ok()?;
    let digits = digits.replace(',', "");
    let (whole, fraction) = digits.split_once('.').unwrap_or((&digits, ""));
    if whole.is_empty()
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let value = format!("{whole}{fraction}");
    let value = value.trim_start_matches('0');
    if value.is_empty() {
        return Some((false, "0".into(), 0));
    }
    let trimmed = value.trim_end_matches('0');
    let power = exp
        .checked_sub(i32::try_from(fraction.len()).ok()?)?
        .checked_add(i32::try_from(value.len() - trimmed.len()).ok()?)?;
    Some((negative, trimmed.to_owned(), power))
}
pub(super) fn matches_text(template: &str, value: &Value, block: &str) -> Result<bool> {
    let (prefix, suffix) = template
        .split_once("{value}")
        .context("統計文字缺少預留位置。")?;
    if !value.is_number() {
        return Ok(block.contains(&template.replace(
            "{value}",
            if value.is_null() {
                "None"
            } else {
                value.as_str().unwrap_or_default()
            },
        )));
    }
    let expected = decimal(&value.to_string()).context("無效統計數值。")?;
    let pattern = format!(
        r"{}(?P<num>[+-]?(?:[0-9]{{1,3}}(?:,[0-9]{{3}})+|[0-9]+)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?)",
        regex::escape(prefix)
    );
    for capture in regex::Regex::new(&pattern)?.captures_iter(block) {
        let m = capture.name("num").unwrap();
        let rest = &block[m.end()..];
        if !rest.starts_with(suffix) {
            continue;
        }
        if rest.starts_with(|c: char| c.is_ascii_digit())
            || rest
                .strip_prefix(['.', ','])
                .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
        {
            continue;
        }
        if decimal(m.as_str()) == Some(expected.clone()) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verified_number_in_text_is_complete_and_equal() {
        let template = "總值 {value}";
        let value = json!(1200);
        assert!(matches_text(template, &value, "QA 總值 1,200.00").unwrap());
        assert!(matches_text(template, &value, "QA 總值 1.2e3").unwrap());
        assert!(!matches_text(template, &value, "QA 總值 1200.01").unwrap());
        assert!(!matches_text(template, &value, "QA 總值 12001").unwrap());
    }
}

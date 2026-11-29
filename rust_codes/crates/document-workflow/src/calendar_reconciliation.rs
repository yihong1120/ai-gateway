//! Resolve collisions using complete live snapshots, the installed model policy and quoted evidence.
use crate::{
    Result, calendar_rows::cached_review, catalog::OutputCatalog, group_analysis::Input, invalid,
    match_review, model_transport, review_batch,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, future::Future, sync::LazyLock};

static CONTRACT: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("calendar_reconciliation_contract.json"))
        .expect("calendar reconciliation contract")
});
static VALIDATOR: LazyLock<jsonschema::Validator> = LazyLock::new(|| {
    jsonschema::draft202012::new(&CONTRACT["validation"]).expect("calendar reconciliation schema")
});

pub struct Reviewer<'a> {
    pub valves: &'a Value,
    pub subject: &'a str,
    pub job: &'a Input,
    pub catalog: &'a OutputCatalog,
}

impl Reviewer<'_> {
    fn request(&self, message: Value) -> Result<model_transport::Request> {
        let configured = |key: &str, default: &str| -> Result<String> {
            self.valves
                .get(key)
                .map_or(Some(default), Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| invalid("行事曆核對模型設定無效。"))
        };
        let model = configured("calendar_reconciliation_model", "gemini-3.8-flash")?;
        let effort = configured("cloud_ocr_text_reasoning_effort", "low")?;
        let timeout = self
            .valves
            .get("cloud_ocr_text_timeout_seconds")
            .map_or(Some(120), Value::as_u64);
        if !matches!(
            model.as_str(),
            "gemini-3.5-flash-lite" | "gemini-3.8-flash" | "gemini-4-argon"
        ) || !matches!(effort.as_str(), "low" | "medium" | "high")
            || !timeout.is_some_and(|s| (30..=300).contains(&s))
        {
            return Err(invalid("行事曆核對模型設定無效。"));
        }
        let spec = json!({"purpose":"analysis","model":model,"developer":CONTRACT["prompt"],
            "message":message.to_string(),"source":"paddle_layout_ocr","schema":CONTRACT["transport"],
            "effort":effort,"tokens":4000,"timeout":timeout,"explicit_tokens":true});
        model_transport::Request::prepare(serde_json::from_value(spec)?, Some(self.subject))
            .map_err(invalid)
    }
}

fn decisions(
    response: &Value,
    chunks: &[usize],
    pending: &[(usize, String)],
    matches: &[Value],
) -> Result<Vec<(usize, Value)>> {
    if !VALIDATOR.is_valid(response) {
        return Err(invalid("行事曆核對格式不符。"));
    }
    let checks = response["checks"]
        .as_array()
        .ok_or_else(|| invalid("行事曆核對缺少結果。"))?;
    let mut indexed = BTreeMap::new();
    for check in checks {
        let index = check["index"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| invalid("行事曆核對識別碼無效。"))?;
        if indexed.insert(index, check).is_some() {
            return Err(invalid("行事曆核對辨識碼重複。"));
        }
    }
    if indexed.len() != chunks.len() {
        return Err(invalid("行事曆核對有漏項。"));
    }
    chunks
        .iter()
        .map(|index| {
            let check = indexed
                .get(index)
                .ok_or_else(|| invalid("行事曆核對有漏項。"))?;
            let slot = pending[*index].0;
            let result =
                match_review::verified(&matches[slot]["review_context"], check).map_err(invalid)?;
            Ok((slot, result))
        })
        .collect()
}

pub async fn resolve<F, Fut>(
    matches: &mut [Value],
    reviewer: Option<&Reviewer<'_>>,
    check: F,
) -> Result<()>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<()>>,
{
    let rows = matches
        .iter()
        .enumerate()
        .filter(|(_, m)| m["status"] == "conflict")
        .map(|(i, m)| (i, m["review_context"].to_string(), None))
        .collect();
    let plan = review_batch::plan(rows, reviewer.is_some(), 15).map_err(invalid)?;
    let mut updates = plan.manual;
    if let Some(reviewer) = reviewer {
        for chunk in plan.chunks {
            let input = chunk
                .iter()
                .map(|index| {
                    let ctx = &matches[plan.pending[*index].0]["review_context"];
                    let candidates = ctx["candidates"]
                        .as_array()
                        .ok_or_else(|| invalid("行事曆核對缺少候選項目。"))?
                        .iter()
                        .enumerate()
                        .map(|(n, c)| json!({"candidate_index":n,"event":c["event"]}))
                        .collect::<Vec<_>>();
                    Ok(json!({"index":index,"incoming":ctx["incoming"],"candidates":candidates}))
                })
                .collect::<Result<Vec<_>>>()?;
            let request = reviewer.request(json!({"events":input}))?;
            updates.extend(
                cached_review(
                    reviewer.catalog,
                    reviewer.job,
                    reviewer.subject,
                    request,
                    "visible-calendar-reconciliation",
                    &check,
                    |r| decisions(r, &chunk, &plan.pending, matches),
                )
                .await?,
            );
        }
    }
    for (slot, result) in updates {
        matches[slot] = result;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(title: &str, body: &str) -> Value {
        json!({"title":title,"description":format!("工程名稱：測試工程\n\n公文內容：\n{body}"),"custom_fields":["測試0001","","","",""],"start_date":"2026-09-11","end_date":"2026-09-11","all_day":"0","start_time":"630","end_time":"690","priority":"1"})
    }
    fn sample(relation: &str) -> (Vec<Value>, Value) {
        let incoming = event("設施會勘[AI產生](測試工程)", "請出席設施會勘。");
        let existing = event("材料品質檢驗", "請辦理材料品質檢驗。");
        let matches = vec![
            json!({"status":"conflict","review_context":{"incoming":incoming,"candidates":[{"event_id":"existing-1","comparison":"conflict","event":existing}]}}),
        ];
        let response = json!({"checks":[{"index":0,"candidates":[{"candidate_index":0,"relation":relation,"reason":"有兩項明確工作","incoming_quote":"設施會勘","existing_quote":"材料品質檢驗","identity_evidence":[],"difference_evidence":[{"kind":"work","incoming_quote":"設施會勘","existing_quote":"材料品質檢驗"}]}]}]});
        (matches, response)
    }

    #[test]
    fn different_source_grounded_work_can_share_the_same_day() {
        let (matches, response) = sample("distinct");
        let result = decisions(&response, &[0], &[(0, String::new())], &matches).unwrap();
        assert_eq!(result[0].1["status"], "new");
    }

    #[test]
    fn incomplete_check_uncertain_evidence_or_different_index_cannot_authorize() {
        let (matches, mut response) = sample("uncertain");
        let verify = |r: &Value| decisions(r, &[0], &[(0, String::new())], &matches);
        assert_eq!(verify(&response).unwrap()[0].1["status"], "conflict");
        response["checks"][0]["index"] = json!(1);
        assert!(verify(&response).is_err());
        response["checks"][0]["index"] = json!(0);
        response["checks"][0]["candidates"][0]["incoming_quote"] = json!("無此原文");
        assert!(verify(&response).is_err());
        response["checks"][0]["candidates"][0]["existing_quote"] = json!("短");
        assert!(verify(&response).is_err());
    }
}

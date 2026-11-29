//! Plan a manual EIP job from the current instruction, independently of attachment contents.
use super::{App, Choice, Context, Error, Result};
use company_netask::Session;
use document_workflow::{
    analysis_registry::{Reservation, cache_key},
    instruction_plan::Settings,
};
use serde_json::{Value, json};
use std::{collections::HashMap, future::Future, sync::Arc};

const UNCERTAIN: &str = "公文規劃的付費收條尚待核對，未重送規劃或執行附件工作。";
const INVALID: &str = "無法安全理解本次工作指令，請以較明確的方式重試。";
const SCOPE: &str = "eip-private-instruction-v1";

fn documents(value: Value) -> Result<Choice> {
    if !value["outputs"].is_object() && value["needs_clarification"] != true {
        return Err(Error::invalid(INVALID));
    }
    let plan = document_workflow::instruction_plan::Plan::parse(value)
        .map_err(|_| Error::invalid(INVALID))?;
    let preview = plan.eip_calendar.request != "none";
    let calendar = plan.outputs.calendar_csv || preview;
    if !plan.needs_clarification
        && !(plan.outputs.renamed_pdf || plan.outputs.editable_docx || calendar)
    {
        return Err(Error::invalid(INVALID));
    }
    Ok(Choice {
        pdf: plan.outputs.renamed_pdf,
        word: plan.outputs.editable_docx,
        calendar,
        preview,
        reminders: plan
            .calendar_operations
            .into_iter()
            .map(|op| (op.title, op.target, op.offset_days, true))
            .collect(),
        clarification: plan.clarification.filter(|s| !s.is_empty()),
    })
}

// The instruction receives no document details. They serve only to recheck
// that the request still refers to attachments this EIP session can see.
async fn selected(session: &Session, items: &[Value]) -> Result<Value> {
    let mut documents = HashMap::new();
    let mut pins = vec![];
    for item in items {
        let doc = &item["document"];
        let folder = doc["folder"].as_str().ok_or_else(Error::stale)?;
        let id = doc["id"].as_str().ok_or_else(Error::stale)?;
        let name = item["name"].as_str().ok_or_else(Error::stale)?;
        let url = item["url"].as_str().ok_or_else(Error::stale)?;
        if !documents.contains_key(&(folder, id)) {
            let current = session
                .document_detail(id, folder)
                .await
                .map_err(|_| Error::stale())?;
            documents.insert((folder, id), current);
        }
        let current = &documents[&(folder, id)]["attachments"];
        if !current
            .as_array()
            .is_some_and(|list| list.iter().any(|a| a["name"] == name && a["url"] == url))
        {
            return Err(Error::stale());
        }
        pins.push(json!([folder, id, name, url]));
    }
    Ok(Value::Array(pins))
}

pub(super) async fn resolve<F, Fut>(
    app: &App,
    owner: &str,
    job: &str,
    generation: &str,
    request: &Value,
    ctx: &Context,
    check: F,
) -> Result<Choice>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<Arc<Session>>>,
{
    let settings = Settings::from_valves(&ctx.valves).map_err(|_| Error::host())?;
    let text = request["instruction"].as_str().ok_or_else(Error::host)?;
    let prepared = settings
        .prepare(text, &ctx.subject)
        .map_err(|_| Error(503, "公文規劃器的專用模型設定無法使用。".into()))?;
    let items = request["selected"].as_array().ok_or_else(Error::stale)?;
    let authorize = || async {
        let session = check().await?;
        selected(&session, items).await
    };
    let pins = authorize().await?;
    let key = cache_key(
        SCOPE,
        "plan",
        vec![
            json!(owner),
            json!(generation),
            pins,
            prepared.fingerprint(),
        ],
    );
    let receipt = app
        .catalog
        .reserve_analysis(SCOPE, &key)
        .await
        .map_err(|_| Error(503, UNCERTAIN.into()))?;
    let value = match receipt {
        Reservation::Ready(plan) => plan,
        Reservation::Producer(lease) => {
            if let Err(e) = authorize().await {
                lease.not_started().await.map_err(|_| Error::host())?;
                return Err(e);
            }
            app.catalog
                .analysis_use(SCOPE, &key, owner, job)
                .await
                .map_err(|_| Error::host())?;
            let reply = prepared.execute().await;
            // Once the request was sent we cannot assume that a bad or missing reply
            // was free. Keep the existing unknown receipt until it can be reconciled.
            let plan = reply
                .get("value")
                .filter(|v| v.is_object())
                .cloned()
                .ok_or_else(|| Error(503, UNCERTAIN.into()))?;
            // Rejections are also paid planner results. Keep them so resubmission
            // of the same plan cannot silently make a second paid call.
            lease
                .publish(plan.clone())
                .await
                .map_err(|_| Error::host())?;
            plan
        }
    };
    authorize().await?;
    app.catalog
        .analysis_use(SCOPE, &key, owner, job)
        .await
        .map_err(|_| Error::host())?;
    documents(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_only_validated_manual_document_calendar_or_clarification_plans() {
        for unsupported in [
            json!({}),
            json!({"outputs":{"calendar_csv":false,"renamed_pdf":false,"editable_docx":false}}),
            json!({"outputs":{"calendar_csv":false},"calendar_operations":[{}]}),
            json!({"outputs":{"calendar_csv":false},"needs_clarification":true}),
            json!({"outputs":{"calendar_csv":false},"command":"publish"}),
            json!({"outputs":{"calendar_csv":false,"renamed_pdf":"true"}}),
            json!({"outputs":{"calendar_csv":false},"version":true}),
            json!({"outputs":[true,true,false]}),
        ] {
            assert!(documents(unsupported).is_err());
        }
        let preview=documents(json!({"outputs":{"renamed_pdf":false,"editable_docx":false,"calendar_csv":false},"eip_calendar":{"request":"write_after_confirmation"}})).unwrap();
        assert!(preview.calendar && preview.preview && !preview.pdf && !preview.word);
        let word =
            documents(json!({"outputs":{"calendar_csv":false,"renamed_pdf":false}})).unwrap();
        assert!(word.word && !word.pdf);
    }
}

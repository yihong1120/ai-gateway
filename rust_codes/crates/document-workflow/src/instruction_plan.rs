//! The official document planner receives just the current user instruction.
use crate::{Result, invalid, model_transport::Request};
use serde_json::{Value, json};

pub const PROMPT: &str = include_str!("instruction_planner_prompt.txt");

pub struct Settings {
    pub enabled: bool,
    pub max_input: usize,
    model: String,
    tokens: u64,
    timeout: u64,
}

impl Settings {
    pub fn from_valves(valves: &Value) -> Result<Self> {
        let fields = valves
            .as_object()
            .ok_or_else(|| invalid("公文規劃設定無效。"))?;
        let number = |key: &str, default: u64, min: u64, max: u64| {
            fields
                .get(key)
                .map_or(Some(default), Value::as_u64)
                .filter(|n| (min..=max).contains(n))
                .ok_or_else(|| invalid("公文規劃設定無效。"))
        };
        let model = fields
            .get("instruction_plan_model")
            .map_or(Some("DeepSeek-V4-Flash"), Value::as_str)
            .filter(|m| {
                matches!(
                    *m,
                    "Kimi-K2.5"
                        | "Kimi-K2.6"
                        | "grok-4.6"
                        | "DeepSeek-V4-Flash"
                        | "DeepSeek-V4-Pro"
                )
            })
            .ok_or_else(|| invalid("公文規劃模型不在允許清單。"))?;
        Ok(Self {
            enabled: fields
                .get("instruction_planning_enabled")
                .map_or(Some(true), Value::as_bool)
                .ok_or_else(|| invalid("公文規劃設定無效。"))?,
            max_input: number("instruction_plan_max_input_characters", 8000, 100, 20000)? as usize,
            model: model.to_owned(),
            timeout: number("instruction_plan_timeout_seconds", 30, 10, 120)?,
            tokens: number("instruction_plan_max_output_tokens", 800, 256, 2000)?,
        })
    }
    pub fn prepare_choice(
        &self,
        message: &str,
        options: &[String],
        subject: &str,
    ) -> Result<Prepared> {
        if message.trim().is_empty() || message.chars().count() > 20000 || options.is_empty() {
            return Err(invalid("期限選擇無效。"));
        }
        let spec = serde_json::from_value(
            json!({"purpose":"choice","model":self.model,"developer":include_str!("reminder_choice_prompt.txt"),"options":options,"message":message,"tokens":self.tokens,"timeout":self.timeout}),
        )?;
        Ok(Prepared(
            Request::prepare(spec, Some(subject)).map_err(invalid)?,
        ))
    }
    pub fn prepare(&self, message: &str, subject: &str) -> Result<Prepared> {
        let message = message.trim();
        if !self.enabled || message.is_empty() || message.chars().count() > self.max_input {
            return Err(invalid("公文規劃指令無法執行。"));
        }
        let spec = serde_json::from_value(json!({
            "purpose":"plan","model":self.model,"developer":PROMPT,"message":message,
            "tokens":self.tokens,"timeout":self.timeout
        }))?;
        Ok(Prepared(
            Request::prepare(spec, Some(subject)).map_err(invalid)?,
        ))
    }
}

pub struct Prepared(Request);
impl Prepared {
    pub fn fingerprint(&self) -> Value {
        json!([self.0.base, self.0.body])
    }
    pub async fn execute(self) -> Value {
        self.0.execute_with_status(true).await
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reminder {
    operation: String,
    #[serde(default = "verified")]
    anchor: String,
    pub target: String,
    pub offset_days: i32,
    pub title: String,
    #[serde(default = "yes")]
    all_day: bool,
}
fn verified() -> String {
    "verified_document_deadline".into()
}
fn yes() -> bool {
    true
}
fn one() -> u64 {
    1
}
fn current() -> String {
    "current_uploads".into()
}
fn none() -> String {
    "none".into()
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outputs {
    #[serde(default = "yes")]
    pub renamed_pdf: bool,
    #[serde(default = "yes")]
    pub editable_docx: bool,
    #[serde(default = "yes")]
    pub calendar_csv: bool,
}
impl Default for Outputs {
    fn default() -> Self {
        Self {
            renamed_pdf: true,
            editable_docx: true,
            calendar_csv: true,
        }
    }
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Calendar {
    #[serde(default = "none")]
    pub request: String,
}
impl Default for Calendar {
    fn default() -> Self {
        Self { request: none() }
    }
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    #[serde(default = "one")]
    version: u64,
    #[serde(default = "current")]
    scope: String,
    #[serde(default)]
    pub outputs: Outputs,
    #[serde(default)]
    pub eip_calendar: Calendar,
    #[serde(default)]
    pub calendar_operations: Vec<Reminder>,
    #[serde(default)]
    pub needs_clarification: bool,
    #[serde(default)]
    pub clarification: Option<String>,
}

impl Plan {
    pub fn parse(mut value: Value) -> Result<Self> {
        if let Some(outputs) = value.get_mut("outputs").and_then(Value::as_object_mut) {
            outputs.remove("searchable_ocr_pdf");
        }
        if !value.is_object()
            || ["outputs", "eip_calendar"]
                .iter()
                .any(|k| value.get(*k).is_some_and(|v| !v.is_object()))
            || value.get("calendar_operations").is_some_and(|xs| {
                !xs.as_array()
                    .is_some_and(|xs| xs.iter().all(Value::is_object))
            })
        {
            return Err(invalid("公文指令計畫無效。"));
        }
        let mut plan: Self = serde_json::from_value(value)?;
        let single_line = |s: &str, limit| {
            !s.is_empty() && s.chars().count() <= limit && !s.contains(['\r', '\n', '\0'])
        };
        plan.eip_calendar.request = plan.eip_calendar.request.trim().to_owned();
        plan.clarification = plan.clarification.map(|s| s.trim().to_owned());
        if plan.version != 1
            || plan.scope.trim() != "current_uploads"
            || !matches!(
                plan.eip_calendar.request.as_str(),
                "none" | "preview" | "write_after_confirmation"
            )
            || plan.calendar_operations.len() > 10
            || (!plan.calendar_operations.is_empty()
                && !plan.outputs.calendar_csv
                && plan.eip_calendar.request == "none")
            || plan
                .clarification
                .as_deref()
                .is_some_and(|s| !s.is_empty() && !single_line(s, 300))
            || plan.needs_clarification
                != plan.clarification.as_deref().is_some_and(|s| !s.is_empty())
        {
            return Err(invalid("公文指令計畫無效。"));
        }
        for op in &mut plan.calendar_operations {
            op.title = op.title.trim().to_owned();
            if op.operation != "add_relative_reminder"
                || op.anchor != "verified_document_deadline"
                || !matches!(
                    op.target.as_str(),
                    "single_verified_deadline" | "all_verified_deadlines"
                )
                || !(-365..=365).contains(&op.offset_days)
                || !single_line(&op.title, 120)
                || !op.all_day
            {
                return Err(invalid("公文相對提醒設定無效。"));
            }
        }
        Ok(plan)
    }
}

#[cfg(test)]
mod plan_tests {
    use super::*;
    #[test]
    fn accepts_legacy_preferences_and_requires_an_authorised_calendar_target() {
        let defaults = Plan::parse(json!({})).unwrap();
        assert!(
            defaults.outputs.calendar_csv
                && defaults.outputs.editable_docx
                && defaults.outputs.renamed_pdf
        );
        let op = json!({"operation":"add_relative_reminder","target":"all_verified_deadlines","offset_days":-2,"title":" 複查 "});
        let mut plan = json!({"outputs":{"calendar_csv":false,"searchable_ocr_pdf":true},"eip_calendar":{"request":"preview"},"calendar_operations":[op]});
        assert_eq!(
            Plan::parse(plan.clone()).unwrap().calendar_operations[0].title,
            "複查"
        );
        for invalid in [json!(true), json!("-2"), json!(-366)] {
            let mut bad = plan.clone();
            bad["calendar_operations"][0]["offset_days"] = invalid;
            assert!(Plan::parse(bad).is_err());
        }
        plan["eip_calendar"]["request"] = json!("none");
        assert!(Plan::parse(plan).is_err());
        for bad in [
            json!([]),
            json!({"calendar_operations":[[]]}),
            json!({"needs_clarification":true}),
            json!({"clarification":"ask"}),
            json!({"url":"https://example.org"}),
            json!({"outputs":null}),
        ] {
            assert!(Plan::parse(bad).is_err());
        }
    }
}

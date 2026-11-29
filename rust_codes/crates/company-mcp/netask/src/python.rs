//! In-process ABI for the external WebUI's synchronous calendar verification callbacks.
use super::calendar_wire as wire;
use pyo3::{exceptions::PyValueError, prelude::*};
fn fail(s: &'static str) -> PyErr {
    PyValueError::new_err(s)
}
#[pyfunction]
fn import_line(row: Vec<String>, user: &str) -> PyResult<String> {
    wire::import_line(row, user).map_err(fail)
}
#[pyfunction]
fn validate_wire(line: &str, user: &str) -> PyResult<Vec<String>> {
    Ok(wire::validate(line, user)
        .map_err(fail)?
        .into_iter()
        .map(str::to_owned)
        .collect())
}
#[pyfunction]
fn csv_minutes(value: &str, end: bool) -> PyResult<String> {
    wire::minutes(value, end).map_err(fail)
}
#[pyfunction]
#[pyo3(signature=(detail,fields,user,id,project,sharing=None))]
fn verify_detail(
    detail: &str,
    fields: Vec<String>,
    user: &str,
    id: &str,
    project: &str,
    sharing: Option<Vec<String>>,
) -> PyResult<bool> {
    let data = serde_json::from_str(detail).map_err(|_| fail("EIP 回應格式不符。"))?;
    wire::verify_detail(&data, &fields, user, id, project, sharing.as_deref()).map_err(fail)?;
    Ok(true)
}
#[pyfunction]
#[pyo3(signature=(row,staged,user,clocks,previous=None))]
fn calendar_candidate(
    row: &str,
    staged: Vec<String>,
    user: &str,
    clocks: (String, String),
    previous: Option<(String, String)>,
) -> PyResult<(String, Option<String>)> {
    super::calendar_preview::candidates(
        &serde_json::from_str(row).map_err(|_| fail("CSV 欄位無效。"))?,
        staged,
        user,
        (&clocks.0, &clocks.1),
        previous.as_ref().map(|(a, b)| (a.as_str(), b.as_str())),
    )
    .map_err(fail)
}
#[pyfunction]
fn alias_versions(line: &str) -> PyResult<Vec<String>> {
    super::calendar_preview::alias_versions(line).map_err(fail)
}
#[pyfunction]
fn select_events(
    aliases: Vec<Vec<String>>,
    states: std::collections::HashMap<String, String>,
    old: Vec<String>,
    initial: bool,
) -> PyResult<Vec<(usize, String)>> {
    super::calendar_preview::keys(aliases, &states, &old, initial).map_err(fail)
}
#[pyfunction]
fn import_payload(line: &str, user: &str) -> PyResult<String> {
    wire::import_payload(line, user).map_err(fail)
}
#[pyfunction]
fn committed_id(raw: &str, fields: Vec<String>, user: &str) -> PyResult<String> {
    wire::committed_id(
        &serde_json::from_str(raw).map_err(|_| fail("匯入後清單格式不符。"))?,
        &fields,
        user,
    )
    .map_err(fail)
}
#[pyfunction]
fn source_project(description: &str) -> Option<String> {
    super::calendar_edits::source_project(description)
}

#[pyfunction]
fn normalize_project(name: &str) -> String {
    super::calendar_edits::project_name(name)
}

#[pyfunction]
#[pyo3(signature=(op, raw, line, owner, id, project, sharing=None, metadata=None, fresh=true))]
#[allow(clippy::too_many_arguments)]
fn edit_event(
    op: &str,
    raw: &str,
    line: &str,
    owner: &str,
    id: &str,
    project: &str,
    sharing: Option<Vec<String>>,
    metadata: Option<&str>,
    fresh: bool,
) -> PyResult<String> {
    let detail = serde_json::from_str(raw).map_err(|_| fail("EIP 回應格式不符。"))?;
    let event = super::calendar_edits::Event {
        line,
        owner,
        id,
        project,
        sharing: sharing.as_deref(),
    };
    let extra = serde_json::from_str::<serde_json::Value>(metadata.unwrap_or("null"))
        .map_err(|_| fail("EIP 回應格式不符。"))?;
    let params = match op {
        "repair" => event.edit(&detail, fresh),
        "assign" => event.assign(&detail),
        "attached" => event.attached(
            &detail,
            extra.as_array().ok_or_else(|| fail("EIP 附件格式不符。"))?,
        ),
        "assigned" => event.assigned(&detail, &extra),
        "attach" => event.attach(
            &detail,
            extra["site"]
                .as_str()
                .ok_or_else(|| fail("EIP 附件站台資料不正確，未更新行程。"))?,
            extra["files"]
                .as_array()
                .ok_or_else(|| fail("行事曆附件數量不符合限制，未更新行程。"))?,
        ),
        _ => return Err(fail("未知的 EIP 行程操作。")),
    }
    .map_err(fail)?;
    Ok(params.to_string())
}
#[pyclass(name = "CalendarDelivery")]
struct PostImport(super::calendar_delivery::Delivery);
#[pymethods]
impl PostImport {
    #[new]
    fn new(kind: &str, owner: String, events: &str, files: &str) -> PyResult<Self> {
        let events = serde_json::from_str(events).map_err(|_| fail("行事曆更新格式不符。"))?;
        let files = serde_json::from_str(files).map_err(|_| fail("附件格式不符。"))?;
        super::calendar_delivery::Delivery::new(kind, owner, events, files)
            .map(Self)
            .map_err(fail)
    }
    fn advance(&mut self, reply: &str) -> PyResult<String> {
        let reply = serde_json::from_str(reply).map_err(|_| fail("行事曆更新格式不符。"))?;
        Ok(self.0.advance(reply).map_err(fail)?.to_string())
    }
}

#[pymodule]
fn _gateway_netask(module: &Bound<'_, PyModule>) -> PyResult<()> {
    super::login_wire::register(module)?;
    module.add_class::<PostImport>()?;
    module.add_function(wrap_pyfunction!(source_project, module)?)?;
    module.add_function(wrap_pyfunction!(normalize_project, module)?)?;
    module.add_function(wrap_pyfunction!(edit_event, module)?)?;
    module.add_function(wrap_pyfunction!(import_payload, module)?)?;
    module.add_function(wrap_pyfunction!(committed_id, module)?)?;
    module.add_function(wrap_pyfunction!(calendar_candidate, module)?)?;
    module.add_function(wrap_pyfunction!(alias_versions, module)?)?;
    module.add_function(wrap_pyfunction!(select_events, module)?)?;
    module.add_function(wrap_pyfunction!(import_line, module)?)?;
    module.add_function(wrap_pyfunction!(validate_wire, module)?)?;
    module.add_function(wrap_pyfunction!(csv_minutes, module)?)?;
    module.add_function(wrap_pyfunction!(verify_detail, module)?)?;
    Ok(())
}

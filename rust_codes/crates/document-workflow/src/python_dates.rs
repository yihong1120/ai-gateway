use crate::dates;
use pyo3::{exceptions::PyValueError, prelude::*};
use serde::de::DeserializeOwned;
use serde_json::Value;

fn decode<T: DeserializeOwned>(value: &str) -> PyResult<T> {
    serde_json::from_str(value).map_err(|_| PyValueError::new_err("相對期限推估欄位格式不完整。"))
}
#[pyfunction]
fn receipt_form_date(value: &str) -> Option<String> {
    dates::form_date(value)
}
#[pyfunction]
#[pyo3(signature=(received,receipt_reference,document_reference,issued,today))]
fn verified_receipt_date(
    received: Option<&str>,
    receipt_reference: &str,
    document_reference: &str,
    issued: &str,
    today: &str,
) -> PyResult<Option<String>> {
    dates::receipt_anchor(
        received,
        receipt_reference,
        document_reference,
        issued,
        today,
    )
    .map_err(PyValueError::new_err)
}
#[pyfunction]
fn period_matches(py: Python<'_>, evidence: &str, spec: &str) -> PyResult<bool> {
    let spec = decode(spec)?;
    Ok(py.allow_threads(|| dates::matches(evidence, &spec)))
}
#[pyfunction]
fn relative_add_days(anchor: &str, spec: &str) -> PyResult<String> {
    dates::add_days(anchor, &decode(spec)?).map_err(PyValueError::new_err)
}
#[pyfunction]
#[pyo3(signature=(evidence,spec,start,end,issued,receipt=None))]
fn relative_date_estimate(
    py: Python<'_>,
    evidence: &str,
    spec: &str,
    start: &str,
    end: &str,
    issued: &str,
    receipt: Option<(String, String, String, String)>,
) -> PyResult<String> {
    let spec = decode(spec)?;
    let start: Value = decode(start)?;
    let end: Value = decode(end)?;
    let context = receipt.as_ref().map(|(date, reference, actual, today)| {
        (
            date.as_str(),
            reference.as_str(),
            actual.as_str(),
            today.as_str(),
        )
    });
    py.allow_threads(|| dates::estimate(evidence, &spec, &start, &end, issued, context))
        .map(|v| v.to_string())
        .map_err(PyValueError::new_err)
}
#[pyfunction]
fn tentative_schedule(row: &str, suggestion: &str) -> PyResult<String> {
    dates::schedule(decode(row)?, &decode(suggestion)?)
        .map(|v| v.to_string())
        .map_err(PyValueError::new_err)
}
pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(receipt_form_date, module)?)?;
    module.add_function(wrap_pyfunction!(verified_receipt_date, module)?)?;
    module.add_function(wrap_pyfunction!(period_matches, module)?)?;
    module.add_function(wrap_pyfunction!(relative_add_days, module)?)?;
    module.add_function(wrap_pyfunction!(relative_date_estimate, module)?)?;
    module.add_function(wrap_pyfunction!(tentative_schedule, module)?)?;
    crate::source_dates::register(module)
}

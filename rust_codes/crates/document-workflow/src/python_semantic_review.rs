use crate::semantic_review::{self, Input, Reply};
use pyo3::{exceptions::PyValueError, prelude::*};
fn bad() -> PyErr {
    PyValueError::new_err("行事曆語意核對回應格式無效，未自動匯入。")
}
#[pyclass(name = "CalendarSemanticReview")]
pub(super) struct NativeReview(Input);
#[pymethods]
impl NativeReview {
    #[new]
    fn new(input: &str) -> PyResult<Self> {
        Ok(Self(serde_json::from_str(input).map_err(|_| bad())?))
    }
    fn optional_fields(&self, py: Python<'_>, event: &str) -> PyResult<String> {
        py.allow_threads(|| {
            let event = serde_json::from_str(event).map_err(|_| bad())?;
            let value = self
                .0
                .optional_fields(event)
                .map_err(|e| PyValueError::new_err(e.to_string()))?;
            serde_json::to_string(&value).map_err(|_| bad())
        })
    }
    fn prepare(&self, py: Python<'_>) -> PyResult<String> {
        py.allow_threads(|| {
            let r = self
                .0
                .prepare()
                .map_err(|e| PyValueError::new_err(e.to_string()))?;
            serde_json::to_string(&r).map_err(|_| bad())
        })
    }
    fn verify(&self, py: Python<'_>, reply: &str) -> PyResult<String> {
        py.allow_threads(|| {
            let reply: Reply = serde_json::from_str(reply).map_err(|_| bad())?;
            let r = semantic_review::review(&self.0, reply)
                .map_err(|e| PyValueError::new_err(e.to_string()))?;
            serde_json::to_string(&r).map_err(|_| bad())
        })
    }
}

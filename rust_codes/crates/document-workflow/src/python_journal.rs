use super::runtime;
use crate::calendar_journal::Journal;
use pyo3::{exceptions::PyValueError, prelude::*};
use std::collections::HashMap;
fn failure<T>(_: T) -> PyErr {
    PyValueError::new_err("行事曆匯入紀錄暫時無法使用。")
}
#[pyclass(name = "CalendarJournal")]
pub struct Store(Journal);
#[pymethods]
impl Store {
    #[new]
    fn new(py: Python<'_>, dsn: &str, schema: &str) -> PyResult<Self> {
        let rt = runtime()?;
        py.allow_threads(|| {
            let _entered = rt.enter();
            Journal::open(dsn, schema).map(Self).map_err(failure)
        })
    }
    fn statuses(&self, py: Python<'_>, keys: Vec<String>) -> PyResult<HashMap<String, String>> {
        let rt = runtime()?;
        py.allow_threads(|| rt.block_on(self.0.statuses(&keys)))
            .map_err(failure)
    }
    fn reserve(&self, py: Python<'_>, key: &str) -> PyResult<bool> {
        let rt = runtime()?;
        py.allow_threads(|| rt.block_on(self.0.reserve(key)))
            .map_err(failure)
    }
    fn source_manifest(&self, py: Python<'_>, key: &str) -> PyResult<Option<String>> {
        let rt = runtime()?;
        py.allow_threads(|| rt.block_on(self.0.source_manifest(key)))
            .map_err(failure)
    }
    fn reserve_source_batch(&self, py: Python<'_>, key: &str, manifest: &str) -> PyResult<()> {
        let rt = runtime()?;
        if py
            .allow_threads(|| rt.block_on(self.0.reserve_source(key, manifest)))
            .map_err(failure)?
        {
            Ok(())
        } else {
            Err(PyValueError::new_err(
                "來源排程已由另一工作處理且內容不同，須先核對；未重送。",
            ))
        }
    }
    fn reserve_event(&self, py: Python<'_>, keys: Vec<String>) -> PyResult<String> {
        let rt = runtime()?;
        py.allow_threads(|| rt.block_on(self.0.reserve_event(keys)))
            .map_err(failure)
    }
    #[pyo3(signature=(keys,event=None))]
    fn done(&self, py: Python<'_>, keys: Vec<String>, event: Option<&str>) -> PyResult<()> {
        let rt = runtime()?;
        py.allow_threads(|| rt.block_on(self.0.done(&keys, event)))
            .map_err(failure)
    }
}

#[pyclass(name = "ConfirmedCalendarWrite")]
pub struct Write(crate::calendar_write::Plan);
#[pymethods]
impl Write {
    #[new]
    fn new(raw: &str) -> PyResult<Self> {
        let events: Vec<serde_json::Value> = serde_json::from_str(raw).map_err(failure)?;
        crate::calendar_write::Plan::new(&events)
            .map(Self)
            .map_err(PyValueError::new_err)
    }
    fn advance(&mut self, reply: &str) -> PyResult<String> {
        let reply = serde_json::from_str(reply).map_err(failure)?;
        Ok(self
            .0
            .advance(&reply)
            .map_err(PyValueError::new_err)?
            .to_string())
    }
}

//! Compatibility bridge for the hosted workbench.
use super::*;
use pyo3::{
    exceptions::{PyTypeError, PyValueError},
    prelude::*,
};
struct PythonHost(Py<PyAny>);
impl PythonHost {
    async fn invoke(&self, op: &str, data: Value) -> PyResult<Py<PyAny>> {
        let future = Python::with_gil(|py| {
            let coroutine = self.0.bind(py).call1((op, data.to_string()))?;
            pyo3_async_runtimes::tokio::into_future(coroutine)
        })?;
        future.await
    }
}
impl Host for PythonHost {
    async fn call<'a>(&'a self, op: Action<'a>) -> Result<Value> {
        let (name, value) = match op {
            Action::Guard => ("guard", Value::Null),
            Action::Due => ("due", Value::Null),
            Action::Attention => ("attention", Value::Null),
            Action::Key(id) => ("key", json!(id)),
            Action::Status(key) => ("status", json!(key)),
            Action::Statuses(keys) => ("statuses", json!(keys)),
            Action::Matches(line) => ("matches", json!(line)),
            Action::Managed(id) => ("managed", json!(id)),
            Action::Unresolved(owner) => ("unresolved", json!(owner)),
            Action::State(id, state) => ("state", json!([id, state])),
            Action::Detail(id) => ("detail", json!(id)),
            Action::Backup(id, data) => ("backup", json!([id, data])),
            Action::Reserve(key) => ("reserve", json!(key)),
            Action::Delete { id, .. } => ("delete", json!(id)),
            Action::List(day) => ("list", json!(day)),
            Action::Done(key) => ("done", json!(key)),
        };
        let raw = self.invoke(name, value).await?;
        Python::with_gil(|py| {
            let s = raw.bind(py).extract::<&str>()?;
            serde_json::from_str(s).map_err(|_| error(INCOMPLETE))
        })
    }
    async fn download<'a>(&'a self, _: &'a str, file: &'a Value) -> Result<Vec<u8>> {
        let raw = self.invoke("download", file.clone()).await?;
        Ok(Python::with_gil(|py| raw.extract::<Vec<u8>>(py))?)
    }
}
#[pyfunction]
pub fn reconcile_managed_calendar(
    py: Python<'_>,
    owner: String,
    io: Py<PyAny>,
) -> PyResult<Bound<'_, PyAny>> {
    pyo3_async_runtimes::tokio::future_into_py(py, async move {
        run(&PythonHost(io), &owner)
            .await
            .map(|v| v.to_string())
            .map_err(|e| match e.downcast::<PyErr>() {
                Ok(original) => *original,
                Err(e) if e.to_string() == OFFSET_MISMATCH => PyTypeError::new_err(e.to_string()),
                Err(e) => PyValueError::new_err(e.to_string()),
            })
    })
}

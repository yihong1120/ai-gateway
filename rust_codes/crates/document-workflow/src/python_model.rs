//! Python ABI for the same cancellable, single-use Rust model request.
use crate::model_transport::{GRANT_ERROR, Request, subject_ok};
use pyo3::{exceptions::PyValueError, prelude::*};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
fn invalid() -> PyErr {
    PyValueError::new_err(GRANT_ERROR)
}
#[pyclass(name = "DocumentModelRequest")]
pub struct Prepared {
    request: Arc<Request>,
    sent: AtomicBool,
}
#[pymethods]
impl Prepared {
    #[staticmethod]
    fn verified_subject(owner: &str, profile: &Bound<'_, pyo3::types::PyDict>) -> PyResult<String> {
        fn field(profile: &Bound<'_, pyo3::types::PyDict>, key: &str) -> Option<String> {
            profile.get_item(key).ok().flatten()?.extract().ok()
        }
        if field(profile, "id").as_deref() != Some(owner) {
            return Err(PyValueError::new_err("公文使用者身分不符，未呼叫模型。"));
        }
        let subject = profile
            .get_item("oauth")?
            .and_then(|v| v.get_item("oidc").ok())
            .and_then(|v| v.get_item("sub").ok())
            .and_then(|v| v.extract::<String>().ok());
        if matches!(field(profile, "role").as_deref(), Some("user" | "admin"))
            && let Some(subject) = subject
            && subject_ok(&subject)
        {
            return Ok(subject);
        }
        Err(PyValueError::new_err(
            "公文用量缺少已驗證的使用者身分，請重新登入。",
        ))
    }

    #[new]
    #[pyo3(signature=(specification,subject=None))]
    fn new(specification: &str, subject: Option<&str>) -> PyResult<Self> {
        let input = serde_json::from_str(specification).map_err(|_| invalid())?;
        Ok(Self {
            request: Arc::new(Request::prepare(input, subject).map_err(PyValueError::new_err)?),
            sent: AtomicBool::new(false),
        })
    }
    #[getter]
    fn base(&self) -> &str {
        &self.request.base
    }
    #[getter]
    fn body(&self) -> String {
        self.request.body.to_string()
    }
    fn send<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        if self.sent.swap(true, Ordering::AcqRel) {
            return Err(PyValueError::new_err(
                "document request has already started",
            ));
        }
        let request = self.request.clone();
        let _ = pyo3_async_runtimes::tokio::init_with_runtime(super::runtime()?);
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            Ok(request.execute().await.to_string())
        })
    }
}

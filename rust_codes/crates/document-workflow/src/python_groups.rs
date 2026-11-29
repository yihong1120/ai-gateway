use crate::source_groups::{self as groups, Source, Sources};
use pyo3::{exceptions::PyValueError, prelude::*};
use std::collections::HashSet;

pub(super) fn error(error: Box<dyn std::error::Error + Send + Sync>) -> PyErr {
    match error.downcast::<PyErr>() {
        Ok(error) => *error,
        Err(error) => PyValueError::new_err(error.to_string()),
    }
}

#[pyfunction]
fn document_attachment_ids(ids: Vec<String>) -> Vec<String> {
    groups::attachment_ids(ids)
}
#[pyfunction]
fn document_source_kind(suffix: &str, mime: &str) -> Option<&'static str> {
    groups::source_kind(suffix, mime)
}
#[pyfunction]
fn admit_document_sources(
    kinds: Vec<Option<String>>,
    max_docs: usize,
    max_images: usize,
) -> PyResult<(&'static str, Vec<usize>)> {
    groups::admit(&kinds, max_docs, max_images).map_err(error)
}
#[pyfunction]
fn check_document_selection(
    ids: Vec<String>,
    groups: Vec<Vec<String>>,
    limit: usize,
) -> PyResult<()> {
    groups::check_selection(&ids, &groups, limit).map_err(error)
}
#[pyfunction]
fn check_prepared_documents(ids: Vec<String>, prepared: Vec<String>) -> PyResult<()> {
    groups::check_prepared(&ids, &prepared).map_err(error)
}

type TextSource = (String, Vec<String>, HashSet<usize>);

#[pyfunction]
fn verify_upload_groups(
    py: Python<'_>,
    raw: &str,
    inputs: Vec<TextSource>,
    unread: HashSet<String>,
    presentation: Py<PyAny>,
) -> PyResult<String> {
    py.allow_threads(|| {
        let grouping =
            serde_json::from_str(raw).map_err(|_| PyValueError::new_err("公文分組格式無效。"))?;
        let sources = Sources::new(
            inputs
                .into_iter()
                .map(|(id, lines, structural_lines)| Source {
                    id,
                    lines,
                    structural_lines,
                })
                .collect(),
        );
        let result = groups::verify(grouping, &sources, &unread, |s| {
            Ok(Python::with_gil(|py| {
                presentation.call1(py, (s,))?.extract::<String>(py)
            })?)
        })
        .map_err(error)?;
        serde_json::to_string(&result).map_err(|_| PyValueError::new_err("公文分組格式無效。"))
    })
}

#[pyfunction]
fn group_analysis_document(
    py: Python<'_>,
    raw: &str,
    sources: HashSet<String>,
    presentation: Py<PyAny>,
) -> PyResult<(String, String)> {
    py.allow_threads(|| {
        let payload =
            serde_json::from_str(raw).map_err(|_| PyValueError::new_err("公文欄位格式無效。"))?;
        let (primary, document) = groups::analysis_document(&payload, &sources, |s| {
            Ok(Python::with_gil(|py| {
                presentation.call1(py, (s,))?.extract::<String>(py)
            })?)
        })
        .map_err(error)?;
        Ok((primary, document.to_string()))
    })
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    #[cfg(feature = "catalog")]
    module.add_class::<Queue>()?;
    module.add_function(wrap_pyfunction!(group_analysis_document, module)?)?;
    module.add_function(wrap_pyfunction!(document_attachment_ids, module)?)?;
    module.add_function(wrap_pyfunction!(document_source_kind, module)?)?;
    module.add_function(wrap_pyfunction!(admit_document_sources, module)?)?;
    module.add_function(wrap_pyfunction!(check_document_selection, module)?)?;
    module.add_function(wrap_pyfunction!(check_prepared_documents, module)?)?;
    module.add_function(wrap_pyfunction!(verify_upload_groups, module)?)
}

#[cfg(feature = "catalog")]
#[pyclass(name = "DocumentUploadQueue")]
pub(super) struct Queue(crate::upload_queue::UploadQueue);

#[cfg(feature = "catalog")]
fn queue_error(error: Box<dyn std::error::Error + Send + Sync>) -> PyErr {
    if let Some(e) = error.downcast_ref::<std::io::Error>() {
        if e.kind() == std::io::ErrorKind::InvalidData {
            return PyValueError::new_err(e.to_string());
        }
    }
    PyValueError::new_err("公文工作佇列暫時無法使用。")
}

#[cfg(feature = "catalog")]
#[pymethods]
impl Queue {
    #[new]
    fn new(py: Python<'_>, dsn: &str, schema: &str) -> PyResult<Self> {
        let rt = super::runtime()?;
        py.allow_threads(|| {
            let _guard = rt.enter();
            crate::upload_queue::UploadQueue::open(dsn, schema)
                .map(Self)
                .map_err(queue_error)
        })
    }
    fn submit(
        &self,
        py: Python<'_>,
        owner: &str,
        chat: &str,
        request: &str,
        payload: &str,
        max_pending: i64,
        max_per_user: i64,
    ) -> PyResult<String> {
        let rt = super::runtime()?;
        py.allow_threads(|| {
            rt.block_on(
                self.0
                    .submit(owner, chat, request, payload, max_pending, max_per_user),
            )
        })
        .map_err(queue_error)
    }
}

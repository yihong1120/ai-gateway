//! In-process WebUI adapter for CPU-intensive document operations. Python code
//! already authenticated the owner and selected the admitted source path.
#[path = "python_dates.rs"]
mod dates;
#[path = "python_groups.rs"]
mod groups;
#[cfg(feature = "catalog")]
#[path = "python_journal.rs"]
mod journal;
#[path = "python_model.rs"]
mod model;
#[cfg(feature = "catalog")]
#[path = "python_pending.rs"]
mod pending;
#[path = "python_semantic_review.rs"]
mod semantic_review;
#[path = "python_sources.rs"]
mod sources;
use crate::{
    grounding,
    ocr::{self, ReadSettings},
    office, word,
};
use pyo3::{exceptions::PyValueError, prelude::*, types::PyBytes};
use std::{path::Path, sync::OnceLock};
use tokio::runtime::{Builder, Runtime};

fn error() -> PyErr {
    PyValueError::new_err("本機公文處理未完成。")
}
fn runtime() -> PyResult<&'static Runtime> {
    static RUNTIME: OnceLock<std::io::Result<Runtime>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
        })
        .as_ref()
        .map_err(|_| error())
}
fn opts(raw: &str) -> PyResult<ReadSettings> {
    serde_json::from_str(raw).map_err(|_| error())
}
fn cap(settings: &ReadSettings) -> Option<u64> {
    (!settings.large_sources).then_some(settings.max_pdf_size_mb as u64 * 1024 * 1024)
}
#[pyfunction]
fn verify_document(py: Python<'_>, raw: &str) -> PyResult<String> {
    py.allow_threads(|| {
        let input: grounding::Request = serde_json::from_str(raw).map_err(|_| error())?;
        let reply = match grounding::verify(&input) {
            Ok(doc) => serde_json::json!({"document":doc}),
            Err(err) => serde_json::json!({"validation_error":err.to_string()}),
        };
        serde_json::to_string(&reply).map_err(|_| error())
    })
}
#[pyfunction]
fn read_source(py: Python<'_>, path: &str, settings: &str) -> PyResult<String> {
    let settings = opts(settings)?;
    let executor = runtime()?;
    py.allow_threads(|| {
        executor.block_on(async {
            let pdf = office::normalize_for_read(Path::new(path), cap(&settings)).await?;
            let source = ocr::read_document(&pdf.path, &settings).await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(serde_json::to_string(&source)?)
        })
    })
    .map_err(|_| error())
}
#[pyfunction]
fn read_layout(py: Python<'_>, path: &str, settings: &str, spotting: bool) -> PyResult<String> {
    let settings = opts(settings)?;
    let executor = runtime()?;
    py.allow_threads(|| {
        executor.block_on(async {
            let pdf = office::normalize_for_read(Path::new(path), cap(&settings)).await?;
            let pages = word::layout(&pdf.path, &settings, spotting).await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(serde_json::to_string(&pages)?)
        })
    })
    .map_err(|_| error())
}
#[pyfunction]
#[pyo3(signature=(path,settings,spotting,selected=None))]
fn render_word<'py>(
    py: Python<'py>,
    path: &str,
    settings: &str,
    spotting: bool,
    selected: Option<&str>,
) -> PyResult<Bound<'py, PyBytes>> {
    let settings = opts(settings)?;
    let executor = runtime()?;
    let bytes = py
        .allow_threads(|| {
            executor.block_on(async {
                let pdf = office::normalize_for_read(Path::new(path), cap(&settings)).await?;
                match selected {
                    Some(json) => {
                        word::render_layout(&pdf.path, &settings, serde_json::from_str(json)?).await
                    }
                    None => word::render(&pdf.path, &settings, spotting).await,
                }
            })
        })
        .map_err(|_| error())?;
    Ok(PyBytes::new(py, &bytes))
}
#[pyfunction]
#[pyo3(signature=(data,format,duration=None))]
fn calendar_import<'py>(
    py: Python<'py>,
    data: &[u8],
    format: &str,
    duration: Option<u16>,
) -> PyResult<(String, Bound<'py, PyBytes>)> {
    let format = match format {
        "plain" => crate::CsvFormat::Plain,
        "netask-urlencoded-v1" => crate::CsvFormat::NetaskUrlencodedV1,
        _ => return Err(PyValueError::new_err("行事曆 CSV 格式標記無效。")),
    };
    let (metadata, payload) = py
        .allow_threads(|| -> crate::Result<_> {
            let records = crate::parse_with_origins(data, format, duration)?;
            let fields = |row: &crate::CalendarRow| {
                serde_json::Value::Object(
                    crate::HEADERS
                        .iter()
                        .zip(row)
                        .map(|(k, v)| (k.to_string(), serde_json::Value::String(v.clone())))
                        .collect(),
                )
            };
            let mut result = Vec::new();
            let mut rows = Vec::new();
            for (row, original) in records {
                let mut item = fields(&row);
                if let Some(src) = original {
                    item["_source_interval"] = fields(&src);
                }
                result.push(item);
                rows.push(row);
            }
            Ok((
                serde_json::to_string(&result)?,
                crate::transport_csv(&rows)?,
            ))
        })
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    Ok((metadata, PyBytes::new(py, &payload)))
}
#[pymodule]
fn _gateway_document(module: &Bound<'_, PyModule>) -> PyResult<()> {
    #[cfg(feature = "catalog")]
    module.add_function(wrap_pyfunction!(
        crate::calendar_evidence::calendar_evidence,
        module
    )?)?;
    #[cfg(feature = "catalog")]
    module.add_function(wrap_pyfunction!(
        crate::match_review::apply_calendar_review,
        module
    )?)?;
    #[cfg(feature = "catalog")]
    module.add_function(wrap_pyfunction!(
        crate::review_batch::plan_calendar_reviews,
        module
    )?)?;
    #[cfg(feature = "catalog")]
    module.add_function(wrap_pyfunction!(
        crate::review_batch::calendar_review_order,
        module
    )?)?;
    #[cfg(feature = "discovery")]
    module.add_class::<crate::calendar_search::Search>()?;
    #[cfg(feature = "discovery")]
    module.add_function(wrap_pyfunction!(
        crate::calendar_supersession::reconcile_managed_calendar,
        module
    )?)?;
    dates::register(module)?;
    crate::reminders::register(module)?;
    groups::register(module)?;
    sources::register(module)?;
    module.add_class::<semantic_review::NativeReview>()?;
    module.add_function(wrap_pyfunction!(calendar_import, module)?)?;
    #[cfg(feature = "catalog")]
    module.add_class::<journal::Store>()?;
    #[cfg(feature = "catalog")]
    module.add_class::<journal::Write>()?;
    #[cfg(feature = "catalog")]
    {
        module.add_class::<pending::Store>()?;
        module.add(
            "DocumentContinuations",
            module.getattr("DocumentRepository")?,
        )?;
    }
    module.add_class::<model::Prepared>()?;
    module.add_function(wrap_pyfunction!(verify_document, module)?)?;
    module.add_function(wrap_pyfunction!(read_source, module)?)?;
    module.add_function(wrap_pyfunction!(read_layout, module)?)?;
    module.add_function(wrap_pyfunction!(render_word, module)?)
}

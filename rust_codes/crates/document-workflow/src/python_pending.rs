use super::runtime;
use crate::{
    Result,
    catalog::OutputCatalog,
    continuations::{Record, Reminder},
};
use pyo3::{exceptions::PyValueError, prelude::*, types::PyBytes};
use std::path::Path;

#[pyclass(name = "DocumentRepository")]
pub struct Store(OutputCatalog);

fn failure<T>(_: T) -> PyErr {
    PyValueError::new_err("公文待確認紀錄暫時無法使用。")
}

fn managed_failure(err: Box<dyn std::error::Error + Send + Sync>) -> PyErr {
    if let Some(io) = err.downcast_ref::<std::io::Error>()
        && io.kind() == std::io::ErrorKind::InvalidData
    {
        PyValueError::new_err(io.to_string())
    } else {
        PyValueError::new_err("行程建立來源暫時無法使用。")
    }
}

fn record(value: Option<Record>) -> Result<Option<String>> {
    Ok(value.map(|row| serde_json::to_string(&row)).transpose()?)
}

#[pymethods]
impl Store {
    #[new]
    fn new(py: Python<'_>, dsn: &str, schema: &str, key: &str) -> PyResult<Self> {
        let rt = runtime()?;
        py.allow_threads(|| rt.block_on(OutputCatalog::connect(dsn, schema, Path::new(key))))
            .map(Self)
            .map_err(failure)
    }

    fn analysis_reserve<'py>(
        &self,
        py: Python<'py>,
        scope: String,
        key: String,
    ) -> PyResult<Bound<'py, PyAny>> {
        let store = self.0.clone();
        let _ = pyo3_async_runtimes::tokio::init_with_runtime(runtime()?);
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let value = store
                .reserve_analysis(&scope, &key)
                .await
                .map_err(analysis_failure)?;
            let claim = match value {
                crate::analysis_registry::Reservation::Ready(v) => AnalysisClaim {
                    ready: Some(v.to_string()),
                    lease: None,
                },
                crate::analysis_registry::Reservation::Producer(lease) => AnalysisClaim {
                    ready: None,
                    lease: Some(lease),
                },
            };
            Python::with_gil(|py| Py::new(py, claim))
        })
    }
    fn analysis_use(
        &self,
        py: Python<'_>,
        scope: &str,
        key: &str,
        owner: &str,
        job: &str,
    ) -> PyResult<()> {
        let rt = runtime()?;
        py.allow_threads(|| rt.block_on(self.0.analysis_use(scope, key, owner, job)))
            .map_err(analysis_failure)
    }
    // Ordinary cleanup needs only provenance. The complete Python history API also
    // returns legacy ciphertext as bytes, which can exceed the JSONB string bound.
    #[pyo3(signature=(identity,keys,limit,full))]
    fn managed_due(
        &self,
        py: Python<'_>,
        identity: &str,
        keys: Option<Vec<String>>,
        limit: i64,
        full: bool,
    ) -> PyResult<Vec<(String, Option<Py<PyBytes>>, Option<Py<PyBytes>>)>> {
        let rt = runtime()?;
        let rows = py
            .allow_threads(|| rt.block_on(self.0.due_managed(identity, keys, limit, full)))
            .map_err(managed_failure)?;
        rows.into_iter()
            .map(|row| {
                let metadata = serde_json::to_string(&row.metadata).map_err(failure)?;
                Ok((
                    metadata,
                    full.then(|| PyBytes::new(py, &row.payload).unbind()),
                    row.backup.as_deref().map(|b| PyBytes::new(py, b).unbind()),
                ))
            })
            .collect()
    }

    fn managed_event(&self, py: Python<'_>, request: &str) -> PyResult<String> {
        let rt = runtime()?;
        let op = serde_json::from_str(request)
            .map_err(|_| PyValueError::new_err("行程來源查核操作無效。"))?;
        py.allow_threads(|| {
            rt.block_on(async {
                Result::Ok(serde_json::to_string(&self.0.managed_event(op).await?)?)
            })
        })
        .map_err(managed_failure)
    }

    fn receipt(&self, py: Python<'_>, request: &str) -> PyResult<String> {
        let rt = runtime()?;
        let op = serde_json::from_str(request)
            .map_err(|_| PyValueError::new_err("Invalid receipt operation."))?;
        py.allow_threads(|| {
            rt.block_on(async { Result::Ok(serde_json::to_string(&self.0.receipt_op(op).await?)?) })
        })
        .map_err(|err| {
            if let Some(io) = err.downcast_ref::<std::io::Error>()
                && io.kind() == std::io::ErrorKind::InvalidData
            {
                PyValueError::new_err(io.to_string())
            } else {
                PyValueError::new_err("公文輸出收據暫時無法使用。")
            }
        })
    }

    fn put(
        &self,
        py: Python<'_>,
        owner: &str,
        chat: &str,
        fingerprint: &str,
        payload: &str,
        ttl: f64,
    ) -> PyResult<String> {
        let rt = runtime()?;
        py.allow_threads(|| {
            rt.block_on(async {
                let row = self
                    .0
                    .put_continuation(owner, chat, fingerprint, &Reminder::parse(payload)?, ttl)
                    .await?;
                Result::Ok(serde_json::to_string(&row)?)
            })
        })
        .map_err(failure)
    }

    fn get(
        &self,
        py: Python<'_>,
        owner: &str,
        chat: &str,
        claimed: bool,
    ) -> PyResult<Option<String>> {
        let rt = runtime()?;
        py.allow_threads(|| record(rt.block_on(self.0.get_continuation(owner, chat, claimed))?))
            .map_err(failure)
    }

    #[pyo3(signature=(owner,chat,fingerprint,generation=None))]
    fn claim(
        &self,
        py: Python<'_>,
        owner: &str,
        chat: &str,
        fingerprint: &str,
        generation: Option<i64>,
    ) -> PyResult<Option<String>> {
        let rt = runtime()?;
        py.allow_threads(|| {
            record(
                rt.block_on(
                    self.0
                        .claim_continuation(owner, chat, fingerprint, generation),
                )?,
            )
        })
        .map_err(failure)
    }

    fn advance(
        &self,
        py: Python<'_>,
        owner: &str,
        chat: &str,
        generation: i64,
        payload: &str,
    ) -> PyResult<bool> {
        let rt = runtime()?;
        py.allow_threads(|| {
            rt.block_on(self.0.advance_continuation(
                owner,
                chat,
                generation,
                &Reminder::parse(payload)?,
            ))
        })
        .map_err(failure)
    }

    fn finalize(&self, py: Python<'_>, owner: &str, chat: &str, generation: i64) -> PyResult<bool> {
        let rt = runtime()?;
        py.allow_threads(|| rt.block_on(self.0.finalize_continuation(owner, chat, generation)))
            .map_err(failure)
    }

    #[pyo3(signature=(owner,chat,generation=None))]
    fn discard(
        &self,
        py: Python<'_>,
        owner: &str,
        chat: &str,
        generation: Option<i64>,
    ) -> PyResult<bool> {
        let rt = runtime()?;
        py.allow_threads(|| rt.block_on(self.0.discard_continuation(owner, chat, generation)))
            .map_err(failure)
    }
}

fn analysis_failure(err: Box<dyn std::error::Error + Send + Sync>) -> PyErr {
    if err
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::InvalidData)
    {
        PyValueError::new_err(err.to_string())
    } else {
        PyValueError::new_err(crate::analysis_registry::UNAVAILABLE)
    }
}
#[pyclass]
struct AnalysisClaim {
    ready: Option<String>,
    lease: Option<crate::analysis_registry::Lease>,
}
#[pymethods]
impl AnalysisClaim {
    fn release(&mut self) {
        self.lease.take();
    }
    #[getter]
    fn ready(&self) -> Option<&str> {
        self.ready.as_deref()
    }
    #[pyo3(signature=(value=None))]
    fn finish<'py>(&mut self, py: Python<'py>, value: Option<&str>) -> PyResult<Bound<'py, PyAny>> {
        let v = value
            .map(serde_json::from_str)
            .transpose()
            .map_err(failure)?;
        let lease = self
            .lease
            .take()
            .ok_or_else(|| PyValueError::new_err("公文判讀收據已結束。"))?;
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            match v {
                Some(v) => lease.publish(v).await,
                None => lease.not_started().await,
            }
            .map_err(analysis_failure)
        })
    }
}

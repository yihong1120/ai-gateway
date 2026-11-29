//! Adapters for independently cancellable upload preparation and the photo codec worker.
use crate::{office, photos};
use pyo3::{exceptions::PyValueError, prelude::*, types::PyBytes};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Arc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn failure(error: Box<dyn std::error::Error + Send + Sync>) -> PyErr {
    if let Some(err) = error.downcast_ref::<std::io::Error>()
        && err.kind() == std::io::ErrorKind::InvalidData
    {
        return PyValueError::new_err(err.to_string());
    }
    PyValueError::new_err("附件無法讀取或轉換，請檢查來源與處理設定。")
}

#[pyfunction]
fn natural_source_order(names: Vec<String>) -> Vec<usize> {
    photos::natural_order(&names)
}

#[pyfunction]
fn render_source_photos(py: Python<'_>, raw: &str, decode_heif: Py<PyAny>) -> PyResult<()> {
    let settings =
        serde_json::from_str(raw).map_err(|_| PyValueError::new_err("圖片來源設定不符。"))?;
    py.allow_threads(|| {
        photos::render(&settings, |data, per, total, previous| {
            let (width, height, orientation, rgba) = Python::with_gil(|py| {
                decode_heif
                    .call1(py, (PyBytes::new(py, data), per, total, previous))?
                    .extract::<(u32, u32, u8, Vec<u8>)>(py)
            })?;
            Ok(photos::DecodedHeif {
                width,
                height,
                orientation,
                rgba,
            })
        })
    })
    .map_err(super::groups::error)
}

struct OfficeInput {
    _directory: tempfile::TempDir,
    path: PathBuf,
    digest: String,
}
#[pyclass]
struct OfficeSnapshot(Arc<OfficeInput>);
#[pymethods]
impl OfficeSnapshot {
    #[getter]
    fn digest(&self) -> &str {
        &self.0.digest
    }
    fn convert<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let input = self.0.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let pdf = office::normalize(&input.path, None)
                .await
                .map_err(failure)?;
            let bytes = tokio::fs::read(&pdf.path)
                .await
                .map_err(|e| failure(e.into()))?;
            Ok(Python::with_gil(|py| PyBytes::new(py, &bytes).unbind()))
        })
    }
}
#[pyfunction]
#[pyo3(signature=(source, suffix, max_mb=None))]
fn snapshot_office<'py>(
    py: Python<'py>,
    source: PathBuf,
    suffix: String,
    max_mb: Option<u64>,
) -> PyResult<Bound<'py, PyAny>> {
    if !matches!(suffix.as_str(), ".doc" | ".docx" | ".odt") {
        return Err(PyValueError::new_err(
            "附件只接受有效的 PDF、ODT、DOC、DOCX。",
        ));
    }
    pyo3_async_runtimes::tokio::future_into_py(py, async move {
        let result = async {
            let mut file = tokio::fs::File::open(source).await?;
            let before = file.metadata().await?;
            if !before.is_file() {
                return Err(crate::invalid("附件暫時無法讀取"));
            }
            let directory = tempfile::Builder::new()
                .prefix("eip-office-input-")
                .tempdir()?;
            let path = directory.path().join(format!("source{suffix}"));
            let mut copy = tokio::fs::File::create_new(&path).await?;
            let mut digest = Sha256::new();
            let mut buffer = vec![0_u8; 128 * 1024];
            let mut total = 0u64;
            loop {
                let n = file.read(&mut buffer).await?;
                if n == 0 {
                    break;
                }
                total += n as u64;
                if let Some(mb) = max_mb
                    && total > mb.saturating_mul(1024 * 1024)
                {
                    return Err(crate::invalid(&format!("文件超過 {mb} MB 的安全處理上限")));
                }
                digest.update(&buffer[..n]);
                copy.write_all(&buffer[..n]).await?;
            }
            copy.flush().await?;
            drop(copy);
            if total != before.len() || file.metadata().await?.modified()? != before.modified()? {
                return Err(crate::invalid("本次附件已變更，未開始處理。"));
            }
            let snapshot = Arc::new(OfficeInput {
                _directory: directory,
                path,
                digest: format!("{:x}", digest.finalize()),
            });
            let check = snapshot.clone();
            tokio::task::spawn_blocking(move || office::validate(&check.path)).await??;
            Ok(OfficeSnapshot(snapshot))
        }
        .await;
        result.map_err(failure)
    })
}
#[pyclass(name = "DocumentInputLimits", frozen)]
#[derive(Clone, Copy)]
struct InputLimits {
    large: bool,
    file_mb: u64,
    file_pages: usize,
    batch_mb: u64,
    batch_pages: usize,
}
impl InputLimits {
    fn check_bytes(&self, total: u64) -> crate::Result<()> {
        if !self.large && total > self.batch_mb.saturating_mul(1024 * 1024) {
            return Err(crate::invalid(&format!(
                "文件合計超過 {} MB 的安全處理上限",
                self.batch_mb
            )));
        }
        Ok(())
    }
    async fn measure(
        &self,
        path: PathBuf,
        source_bytes: u64,
        previous_bytes: u64,
        previous_pages: usize,
        photo: bool,
    ) -> crate::Result<(u64, usize)> {
        let mut file = tokio::fs::File::open(&path)
            .await
            .map_err(|_| crate::invalid("附件暫時無法讀取"))?;
        let bytes = file.metadata().await?.len();
        if !self.large && bytes > self.file_mb.saturating_mul(1024 * 1024) {
            return Err(crate::invalid(&format!(
                "PDF 超過 {} MB 的安全處理上限",
                self.file_mb
            )));
        }
        let mut signature = [0u8; 5];
        if file.read_exact(&mut signature).await.is_err() || signature != *b"%PDF-" {
            return Err(crate::invalid("附件不是有效的 PDF"));
        }
        let total = previous_bytes.saturating_add(bytes.max(source_bytes));
        if !photo {
            self.check_bytes(total)?;
        }
        let pages = crate::ocr::pdf_page_count(&path)
            .await?
            .ok_or_else(|| crate::invalid("無法確認 PDF 頁數；請確認 PDF 未加密或損毀"))?;
        if pages == 0 {
            return Err(crate::invalid("PDF 沒有可辨識的頁面"));
        }
        if !self.large && pages > self.file_pages {
            return Err(crate::invalid(&format!(
                "PDF 有 {pages} 頁，超過 {} 頁的安全處理上限",
                self.file_pages
            )));
        }
        let total_pages = previous_pages.saturating_add(pages);
        if !photo && !self.large && total_pages > self.batch_pages {
            return Err(crate::invalid(&format!(
                "文件轉 PDF 後合計有 {total_pages} 頁，超過 {} 頁的安全處理上限",
                self.batch_pages
            )));
        }
        Ok((total, total_pages))
    }
}
#[pymethods]
impl InputLimits {
    #[new]
    fn new(
        large: bool,
        file_mb: u64,
        file_pages: usize,
        batch_mb: u64,
        batch_pages: usize,
    ) -> Self {
        Self {
            large,
            file_mb,
            file_pages,
            batch_mb,
            batch_pages,
        }
    }
    fn preflight(&self, source_bytes: u64, previous: u64) -> PyResult<()> {
        if !self.large && source_bytes > self.file_mb.saturating_mul(1024 * 1024) {
            return Err(PyValueError::new_err(format!(
                "文件超過 {} MB 的安全處理上限",
                self.file_mb
            )));
        }
        self.check_bytes(previous.saturating_add(source_bytes))
            .map_err(failure)
    }
    fn pdf<'py>(
        &self,
        py: Python<'py>,
        path: PathBuf,
        source_bytes: u64,
        previous_bytes: u64,
        previous_pages: usize,
        photo: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let settings = *self;
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            settings
                .measure(path, source_bytes, previous_bytes, previous_pages, photo)
                .await
                .map_err(failure)
        })
    }
}

pub(super) fn register(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_class::<InputLimits>()?;
    module.add_function(wrap_pyfunction!(natural_source_order, module)?)?;
    module.add_function(wrap_pyfunction!(snapshot_office, module)?)?;
    module.add_function(wrap_pyfunction!(render_source_photos, module)?)
}

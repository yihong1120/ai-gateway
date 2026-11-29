//! Current provider requests in this process. A dropped or cancelled future
//! releases its guard before the next health sample.
use std::sync::atomic::{AtomicUsize, Ordering};
static OCR: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "semantic")]
static MODELS: AtomicUsize = AtomicUsize::new(0);
pub(crate) struct Guard(&'static AtomicUsize);
fn enter(counter: &'static AtomicUsize) -> Guard {
    counter.fetch_add(1, Ordering::Relaxed);
    Guard(counter)
}
impl Drop for Guard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}
pub(crate) fn ocr() -> Guard {
    enter(&OCR)
}
#[cfg(feature = "semantic")]
pub(crate) fn model() -> Guard {
    enter(&MODELS)
}
#[cfg(all(feature = "semantic", feature = "catalog"))]
pub fn activity() -> (usize, usize) {
    (MODELS.load(Ordering::Relaxed), OCR.load(Ordering::Relaxed))
}

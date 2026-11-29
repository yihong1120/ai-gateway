//! Server-side adapters for the stock Open WebUI model API and the installed Function ABI.
mod budget;
mod documents;
pub(crate) const DOCUMENT: &str = "official_document_processor";
pub(crate) mod pipe;
pub(crate) mod provider;
pub(crate) mod usage;

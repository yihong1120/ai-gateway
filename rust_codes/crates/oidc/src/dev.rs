//! Select the DEV WebUI role after the external OAuth manager verified the provider response.
use pyo3::prelude::*;
use serde_json::Value;

#[pyfunction]
fn webui_dev_role(userinfo_roles: &str, verified_token_roles: &str) -> Option<&'static str> {
    let roles: Value = serde_json::from_str(userinfo_roles).ok()?;
    let roles = if roles.is_null() {
        serde_json::from_str(verified_token_roles).ok()?
    } else {
        roles
    };
    let values = roles.as_array()?;
    if !values.iter().all(Value::is_string) {
        return None;
    }
    if values.iter().any(|v| v == "dev-admin") {
        Some("admin")
    } else if values.iter().any(|v| v == "dev-user") {
        Some("user")
    } else {
        None
    }
}
#[pymodule]
fn _gateway_webui_identity(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(webui_dev_role, module)?)
}

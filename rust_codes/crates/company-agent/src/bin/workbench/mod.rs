//! Routes for the authenticated Agent workbench.
use super::*;
use axum::extract::OriginalUri;
use axum::http::Uri;
mod capacity;
mod eip;
mod jobs;
mod nas;
mod sources;

pub(super) use jobs::Settings;

const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";
macro_rules! asset {
    ($file:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../company_agent/ui/",
            $file
        ))
        .as_slice()
    };
}
async fn assets(
    State(s): State<App>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Api<Response> {
    s.owner(&headers).await?;
    let (mime, data) = asset_for(&uri).ok_or(MISSING)?;
    let mut response = ([(header::CONTENT_TYPE, mime)], data).into_response();
    if mime.starts_with("text/html") {
        response.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CSP),
        );
    }
    Ok(response)
}
fn asset_for(uri: &Uri) -> Option<(&'static str, &'static [u8])> {
    const HTML: &str = "text/html; charset=utf-8";
    const CSS: &str = "text/css; charset=utf-8";
    const JS: &str = "application/javascript";
    Some(match uri.path() {
        "/agents" => (HTML, asset!("web_dashboard.html")),
        "/connections" | "/connections/" => (HTML, asset!("connections.html")),
        "/connections/app.js" => (JS, asset!("connections.js")),
        "/agents/app.js" => (JS, asset!("web_dashboard.js")),
        "/connections/app.css" | "/agents/app.css" => (CSS, asset!("web_dashboard.css")),
        "/agents/eip-document.js" => (JS, asset!("eip_document.js")),
        "/agents/eip-document.css" => (CSS, asset!("eip_document.css")),
        path if path.starts_with("/agents/eip/") => (HTML, asset!("eip_document.html")),
        _ => return None,
    })
}
pub(super) fn action(s: &App, headers: &HeaderMap) -> Api<()> {
    for (name, expected) in [("origin", s.origin.as_str()), ("x-company-action", "1")] {
        if headers.get_all(name).iter().count() != 1
            || headers.get(name).and_then(|v| v.to_str().ok()) != Some(expected)
        {
            return Err(Failure(StatusCode::FORBIDDEN, "請從本站工作頁操作。"));
        }
    }
    Ok(())
}
fn invalid(message: &'static str) -> Failure {
    Failure(StatusCode::BAD_REQUEST, message)
}
pub(super) fn routes() -> Router<App> {
    let mut router = Router::new();
    for path in [
        "/agents",
        "/connections",
        "/connections/",
        "/connections/app.js",
        "/connections/app.css",
        "/agents/app.js",
        "/agents/app.css",
        "/agents/eip-document.js",
        "/agents/eip-document.css",
        "/agents/eip/{job}/{handle}",
    ] {
        router = router.route(path, get(assets));
    }
    router
        .route("/agents/capacity", get(capacity::get_capacity))
        .merge(nas::routes())
        .route("/agents/jobs/{key}/web-sources", get(sources::list))
        .route("/agents/jobs/{key}/resume", post(jobs::resume))
        .route("/agents/jobs/{key}/followup", post(jobs::followup))
        .route("/agents/eip/{job}/{handle}/data", get(eip::data))
        .route(
            "/agents/eip/{job}/{handle}/attachments/{index}",
            get(eip::attachment),
        )
}

#[cfg(test)]
pub(super) mod tests;

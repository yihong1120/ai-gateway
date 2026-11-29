//! Compose the third-party UI's optional custom assets with the repository-owned chat UI.
use super::*;
use http_body_util::{BodyExt, Limited};
macro_rules! original {
    ($f:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../company_agent/ui/",
            $f
        ))
        .as_slice()
    };
}
pub(super) async fn serve(listener: &Listener, path: &str) -> Response<Body> {
    let (mime, separator, first, second) = match path {
        "/static/loader.js" => (
            "application/javascript",
            &b"\n;\n"[..],
            original!("web_sources.js"),
            original!("status_history.js"),
        ),
        "/static/custom.css" => (
            "text/css; charset=utf-8",
            &b"\n"[..],
            original!("status_history.css"),
            original!("web_sources.css"),
        ),
        _ => return json_error(StatusCode::NOT_FOUND, "Not Found"),
    };
    let request = Request::builder()
        .uri(path)
        .header(header::ACCEPT_ENCODING, "identity")
        .body(Body::empty())
        .unwrap();
    let Ok(upstream) = listener.request(request).await else {
        return json_error(StatusCode::BAD_GATEWAY, "Open WebUI unavailable");
    };
    let mut data = match upstream.status() {
        StatusCode::NOT_FOUND => Vec::new(),
        StatusCode::OK => {
            if upstream.headers().contains_key(header::CONTENT_ENCODING) {
                return json_error(StatusCode::BAD_GATEWAY, "Unexpected WebUI asset encoding");
            }
            if upstream
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|h| h.to_str().ok())
                .is_some_and(|s| s.starts_with("text/html"))
            {
                Vec::new()
            } else {
                let Ok(body) = Limited::new(upstream.into_body(), 4 * 1024 * 1024)
                    .collect()
                    .await
                else {
                    return json_error(StatusCode::BAD_GATEWAY, "Invalid WebUI asset");
                };
                body.to_bytes().to_vec()
            }
        }
        _ => return json_error(StatusCode::BAD_GATEWAY, "WebUI custom asset unavailable"),
    };
    let overlay = [separator, first, separator, second].concat();
    if !data.ends_with(&overlay) {
        data.extend_from_slice(&overlay)
    }
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        data,
    )
        .into_response()
}

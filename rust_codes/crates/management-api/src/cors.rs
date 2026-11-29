//! Credentialed CORS with the same explicit origins used for cookie mutations.
use crate::App;
use axum::{
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
const METHODS: &str = "DELETE, GET, HEAD, OPTIONS, PATCH, POST, PUT";
pub(crate) async fn handle(State(app): State<App>, req: Request, next: Next) -> Response {
    let Some(origin) = req.headers().get("origin").cloned() else {
        return next.run(req).await;
    };
    if app.settings.origins.is_empty() {
        return next.run(req).await;
    }
    let allowed = origin
        .to_str()
        .ok()
        .is_some_and(|s| app.settings.origins.contains(s));
    let preflight = req.method() == Method::OPTIONS
        && req.headers().contains_key("access-control-request-method");
    let mut response = if preflight {
        let method = req
            .headers()
            .get("access-control-request-method")
            .and_then(|s| s.to_str().ok())
            .unwrap_or_default();
        let valid = METHODS.split(", ").any(|s| s == method);
        let body = match (allowed, valid) {
            (true, true) => "OK",
            (false, true) => "Disallowed CORS origin",
            (true, false) => "Disallowed CORS method",
            (false, false) => "Disallowed CORS origin, method",
        };
        let mut r = (
            if allowed && valid {
                StatusCode::OK
            } else {
                StatusCode::BAD_REQUEST
            },
            body,
        )
            .into_response();
        r.headers_mut().insert(
            "access-control-allow-methods",
            HeaderValue::from_static(METHODS),
        );
        r.headers_mut()
            .insert("access-control-max-age", HeaderValue::from_static("600"));
        if let Some(h) = req.headers().get("access-control-request-headers") {
            r.headers_mut()
                .insert("access-control-allow-headers", h.clone());
        }
        r
    } else {
        next.run(req).await
    };
    response.headers_mut().insert(
        "access-control-allow-credentials",
        HeaderValue::from_static("true"),
    );
    if preflight || allowed {
        response
            .headers_mut()
            .append("vary", HeaderValue::from_static("Origin"));
    }
    if allowed {
        response
            .headers_mut()
            .insert("access-control-allow-origin", origin);
    }
    response
}

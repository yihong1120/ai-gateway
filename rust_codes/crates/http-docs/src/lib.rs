//! The documented JSON and the interactive clients of our two standalone HTTP services.
use axum::{Router, http::header, response::Html, routing::get};

pub fn routes<S>(title: &'static str, schema: &'static str) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route(
            "/openapi.json",
            get(move || async move { ([(header::CONTENT_TYPE, "application/json")], schema) }),
        )
        .route(
            "/docs",
            get(move || async move {
                Html(include_str!("swagger.html").replace("{service_title}", title))
            }),
        )
        .route(
            "/redoc",
            get(move || async move {
                Html(include_str!("redoc.html").replace("{service_title}", title))
            }),
        )
        .route(
            "/docs/oauth2-redirect",
            get(|| async { Html(include_str!("oauth2-redirect.html")) }),
        )
}

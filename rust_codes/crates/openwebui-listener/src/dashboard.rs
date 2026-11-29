use super::{Listener, json_error};
use axum::{
    body::Body,
    extract::Request,
    http::{Response, StatusCode, header},
    response::IntoResponse,
};
use http_body_util::{BodyExt, Limited};
use serde_json::Value;
use uuid::Uuid;

const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

pub(super) fn asset(name: &str) -> Response<Body> {
    let (kind, data) = match name {
        "app.css" => ("text/css; charset=utf-8", include_str!("../assets/app.css")),
        "app.js" => (
            "text/javascript; charset=utf-8",
            include_str!("../assets/app.js"),
        ),
        _ => return json_error(StatusCode::NOT_FOUND, "Not Found"),
    };
    (
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "no-store"),
        ],
        data,
    )
        .into_response()
}

fn unauthenticated(query: Option<&str>) -> Response<Body> {
    let csv = query.and_then(|v| {
        url::form_urlencoded::parse(v.as_bytes())
            .filter(|(key, _)| key == "csv")
            .last()
            .and_then(|(_, value)| Uuid::parse_str(&value).ok())
    });
    let redirect = match csv {
        Some(id) => format!("/auth?redirect=%2Feip%3Fcsv%3D{id}"),
        None => "/auth?redirect=%2Feip".into(),
    };
    (
        StatusCode::SEE_OTHER,
        [
            (header::LOCATION, redirect),
            (header::CACHE_CONTROL, "no-store".into()),
        ],
    )
        .into_response()
}

pub(super) async fn dashboard(listener: &Listener, request: Request) -> Response<Body> {
    let mut auth = Request::builder()
        .uri("/api/v1/auths/")
        .body(Body::empty())
        .unwrap();
    for key in [header::AUTHORIZATION, header::COOKIE] {
        for value in request.headers().get_all(&key) {
            auth.headers_mut().append(&key, value.clone());
        }
    }
    let Ok(response) = listener.request(auth).await else {
        return json_error(StatusCode::BAD_GATEWAY, "Open WebUI unavailable");
    };
    match response.status() {
        StatusCode::UNAUTHORIZED => return unauthenticated(request.uri().query()),
        StatusCode::FORBIDDEN => return json_error(StatusCode::FORBIDDEN, "Forbidden"),
        StatusCode::OK => (),
        _ => {
            return json_error(
                StatusCode::BAD_GATEWAY,
                "Open WebUI authentication unavailable",
            );
        }
    }
    let Ok(body) = Limited::new(response.into_body(), 128 * 1024)
        .collect()
        .await
    else {
        return json_error(StatusCode::BAD_GATEWAY, "Invalid Open WebUI session");
    };
    let user: Value = match serde_json::from_slice(&body.to_bytes()) {
        Ok(value) => value,
        Err(_) => return json_error(StatusCode::BAD_GATEWAY, "Invalid Open WebUI session"),
    };
    if !matches!(user["role"].as_str(), Some("user" | "admin"))
        || !user["id"].as_str().is_some_and(|v| !v.is_empty())
    {
        return json_error(
            StatusCode::FORBIDDEN,
            "你的 Open WebUI 帳號尚未獲准使用 EIP 工作台，請聯絡管理員。",
        );
    }
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_SECURITY_POLICY, CSP),
        ],
        include_str!("../assets/index.html"),
    )
        .into_response()
}

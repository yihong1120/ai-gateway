//! Company setup, Flutter and signed Windows release assets, served only after caller network authorization.
use axum::{
    Json,
    extract::Request,
    http::{HeaderValue, StatusCode},
    response::{Html, IntoResponse, Response},
};
use serde_json::json;
use std::path::{Path, PathBuf};
use tower::ServiceExt;
use tower_http::services::ServeFile;

const PAGE: &str = include_str!("../../../../examples/company_ai_access/ui/setup.html");
const JS: &str = include_str!("../../../../examples/company_ai_access/ui/setup.js");
const DOWNLOADS: [&str; 5] = [
    "Setup-CompanyAI.ps1",
    "Get-CompanyAIKey.ps1",
    "Start-CompanyCodex.ps1",
    "Start-CompanyAntigravity.ps1",
    "changdar-ai-setup.exe",
];

pub const LAUNCHER: &str = "/company-ai/v1/antigravity/Start-CompanyAntigravity.ps1";

pub fn matches(path: &str) -> bool {
    matches!(
        path,
        "/company-ai/network-access" | "/company-ai/setup" | "/company-ai/setup.js" | LAUNCHER
    ) || path.starts_with("/company-ai/portal/")
        || path
            .strip_prefix("/company-ai/downloads/")
            .is_some_and(|s| !s.is_empty() && !s.contains('/'))
}
pub async fn serve(req: Request, path: &str, delegated: bool) -> Response {
    let name = path
        .strip_prefix("/company-ai/portal/")
        .or_else(|| path.strip_prefix("/company-ai/downloads/"))
        .unwrap_or_default();
    if path == "/company-ai/network-access" {
        return Json(json!({"allowed":true})).into_response();
    }
    if path == "/company-ai/setup.js" {
        return ([("content-type", "application/javascript")], JS).into_response();
    }
    if path == "/company-ai/setup" {
        let prefix = if delegated {
            "/bff/ai_access/api/company-ai"
        } else {
            "/api/company-ai"
        };
        let mut page = PAGE
            .replace("<main>", &format!("<main data-api-prefix=\"{prefix}\">"))
            .replace("登入 AI 開發網站", "登入公司網站");
        if delegated {
            let target = req.uri().path_and_query().unwrap().as_str();
            let mut login = url::Url::parse("https://unused.invalid/bff/auth/oidc/login").unwrap();
            login.query_pairs_mut().append_pair("return_to", target);
            page = page.replace(
                "href=\"/auth\"",
                &format!("href=\"{}?{}\"", login.path(), login.query().unwrap()),
            );
        }
        let mut response = Html(page).into_response();
        response.headers_mut().insert("content-security-policy",HeaderValue::from_static("default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'"));
        return response;
    }
    if path.starts_with("/company-ai/portal/") {
        let Some(root) = std::env::var_os("AI_ACCESS_FLUTTER_DIR").filter(|v| !v.is_empty()) else {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"detail":{"code":"ai_access_flutter_not_installed"}})),
            )
                .into_response();
        };
        let root = match tokio::fs::canonicalize(root).await {
            Ok(p) => p,
            Err(_) => return StatusCode::NOT_FOUND.into_response(),
        };
        if Path::new(&name)
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return StatusCode::NOT_FOUND.into_response();
        }
        let target = root.join(name);
        let file = if tokio::fs::metadata(&target)
            .await
            .is_ok_and(|m| m.is_file())
        {
            target
        } else if Path::new(&name).extension().is_none() {
            root.join("index.html")
        } else {
            return StatusCode::NOT_FOUND.into_response();
        };
        return protected_file(&root, &file, req).await;
    }
    let chosen = if path == LAUNCHER {
        if req.uri().query().is_some_and(|q| !q.is_empty()) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"detail":{"code":"ai_access_query_not_allowed"}})),
            )
                .into_response();
        }
        "Start-CompanyAntigravity.ps1"
    } else {
        name
    };
    if !DOWNLOADS.contains(&chosen) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let root = std::env::var_os("RUST_MODEL_GATEWAY_WINDOWS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../examples/company_ai_access/windows")
        });
    let mut response = protected_file(&root, &root.join(chosen), req).await;
    if response.status().is_success() {
        response.headers_mut().insert(
            "content-type",
            HeaderValue::from_static("application/octet-stream"),
        );
        response.headers_mut().insert(
            "content-disposition",
            format!("attachment; filename=\"{chosen}\"")
                .parse()
                .unwrap(),
        );
    }
    response
}
async fn protected_file(root: &Path, target: &Path, req: Request) -> Response {
    let (Ok(root), Ok(target)) = (
        tokio::fs::canonicalize(root).await,
        tokio::fs::canonicalize(target).await,
    ) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !target.starts_with(root) {
        return StatusCode::NOT_FOUND.into_response();
    }
    ServeFile::new(target)
        .oneshot(req)
        .await
        .unwrap()
        .into_response()
}

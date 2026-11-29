use crate::{ApiResult, Service, gateway::source_ip};
use axum::{
    Router,
    extract::{ConnectInfo, Request, State},
    response::Response,
    routing::get,
};
use percent_encoding::percent_decode_str;
use std::{net::SocketAddr, sync::Arc};
pub(super) fn router() -> Router<Arc<Service>> {
    Router::new()
        .route("/company-ai/network-access", get(asset))
        .route("/company-ai/setup", get(asset))
        .route("/company-ai/setup.js", get(asset))
        .route("/company-ai/portal/", get(asset))
        .route("/company-ai/portal/{*name}", get(asset))
        .route("/company-ai/downloads/{name}", get(asset))
        .route(
            "/company-ai/v1/antigravity/Start-CompanyAntigravity.ps1",
            get(asset),
        )
}
async fn asset(
    State(state): State<Arc<Service>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    req: Request,
) -> ApiResult<Response> {
    source_ip(peer.ip(), req.headers(), &state.config)?;
    let path = percent_decode_str(req.uri().path())
        .decode_utf8()
        .map_err(|_| crate::ApiError::new(400, "ai_access_path_not_allowed"))?
        .into_owned();
    Ok(company_ai_assets::serve(req, &path, state.config.audience.is_some()).await)
}

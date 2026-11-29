//! Administration of tenants, deployments, invitations and site configuration.
use std::net::SocketAddr;

use axum::{Router, http::HeaderMap};
use serde_json::{Value, json};

use crate::{App, Error, err, identity::local::actor};

pub(crate) mod cleanup;
mod deployments;
mod invites;
mod playback;
mod sites;
mod streams;

pub(crate) fn routes() -> Router<App> {
    deployments::routes()
        .merge(invites::routes())
        .merge(streams::routes())
        .merge(sites::routes())
        .merge(playback::routes())
}

fn super_admin(user: &Value) -> bool {
    user["username"]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("ChangDar"))
        && matches!(user["role"].as_str(), Some("admin" | "super_admin"))
}
async fn operator(
    app: &App,
    h: &HeaderMap,
    peer: SocketAddr,
    global: bool,
) -> Result<Value, Error> {
    let user = actor(app, h, peer).await?;
    if super_admin(&user) || (!global && user["role"] == "admin") {
        return Ok(user);
    }
    Err(err(
        403,
        json!(if global {
            "Super admin only"
        } else {
            "Admin required"
        }),
    ))
}
fn coded(status: u16, code: &str) -> Error {
    err(status, json!({"code":code}))
}

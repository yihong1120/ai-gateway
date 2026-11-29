//! Local accounts, external identity providers, account recovery and the user directory.
mod account_admin;
mod accounts;
mod directory;
mod legal;
pub(crate) mod local;
pub(crate) mod recovery;
pub(crate) mod social;

use crate::App;
use axum::{
    Router,
    routing::{get, post},
};

pub(crate) fn routes() -> Router<App> {
    account_admin::routes()
        .merge(social::legacy::routes())
        .merge(social::routes())
        .merge(social::transactions::routes())
        .merge(accounts::routes())
        .merge(directory::routes())
        .route("/login", post(local::login))
        .route("/refresh", post(local::refresh))
        .route("/logout", post(local::logout))
        .route("/legal/documents", get(legal::documents))
        .route("/auth/verify-email", post(recovery::verify))
        .route("/auth/resend-verification", post(recovery::resend))
        .route("/password/forgot", post(recovery::forgot))
        .route("/password/reset", post(recovery::reset))
}

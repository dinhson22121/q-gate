mod handlers;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{delete, get, post};

use crate::application::CliManager;
use qgate_web::{ApiToken, MutationGuard};

pub const REQUEST_HEADER_VALUE: &str = "settings";
pub const MAX_BODY_BYTES: usize = 8 * 1024;

#[derive(Clone)]
pub struct ClisApiState {
    manager: Arc<CliManager>,
    guard: Arc<MutationGuard>,
}

impl ClisApiState {
    pub fn new(manager: Arc<CliManager>, allowed_hosts: Vec<String>, token: ApiToken) -> Self {
        Self { manager, guard: Arc::new(MutationGuard::new(REQUEST_HEADER_VALUE, &allowed_hosts, token)) }
    }
}

pub fn router(state: ClisApiState) -> Router {
    Router::new()
        .route("/api/clis", get(handlers::list))
        .route("/api/clis/install", post(handlers::install))
        .route("/api/clis/{cli}/cancel", post(handlers::cancel))
        .route("/api/clis/{cli}/check-update", post(handlers::check_update))
        .route("/api/clis/{cli}", delete(handlers::remove))
        .route_layer(middleware::from_fn_with_state(state.clone(), handlers::protect))
        .route_layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

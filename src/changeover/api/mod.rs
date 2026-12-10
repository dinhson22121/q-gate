mod handlers;

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post};

use crate::changeover::application::ChangeoverService;
use crate::web::{ApiToken, MutationGuard};

pub const REQUEST_HEADER_VALUE: &str = "settings";
pub const MAX_BODY_BYTES: usize = 4 * 1024;

#[derive(Clone)]
pub struct ChangeoverApiState {
    service: Arc<ChangeoverService>,
    guard: Arc<MutationGuard>,
}

impl ChangeoverApiState {
    pub fn new(service: Arc<ChangeoverService>, allowed_hosts: Vec<String>, token: ApiToken) -> Self {
        Self { service, guard: Arc::new(MutationGuard::new(REQUEST_HEADER_VALUE, &allowed_hosts, token)) }
    }
}

pub fn router(state: ChangeoverApiState) -> Router {
    Router::new()
        .route("/api/settings/changes/status", get(handlers::status))
        .route("/api/settings/changes/history", get(handlers::history))
        .route("/api/settings/changes/cancel", post(handlers::cancel))
        .route("/api/settings/restart", post(handlers::restart))
        .route_layer(middleware::from_fn_with_state(state.clone(), handlers::protect))
        .route_layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

#[cfg(test)]
mod tests;

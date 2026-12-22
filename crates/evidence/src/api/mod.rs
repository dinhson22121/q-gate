mod guard;
mod handlers;
mod runs;

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, put};

use crate::application::ManageEnvironments;
use qgate_web::{ApiToken, MutationGuard};

pub use guard::{REQUEST_HEADER, REQUEST_HEADER_VALUE};
pub use runs::{RunsApiState, runs_router};

pub const MAX_BODY_BYTES: usize = 16 * 1024;

#[derive(Clone)]
pub struct EvidenceApiState {
    service: Arc<ManageEnvironments>,
    guard: Arc<MutationGuard>,
}

impl EvidenceApiState {
    pub fn new(service: Arc<ManageEnvironments>, allowed_hosts: Vec<String>, token: ApiToken) -> Self {
        let guard = Arc::new(MutationGuard::new(guard::REQUEST_HEADER_VALUE, &allowed_hosts, token));
        Self { service, guard }
    }
}

pub fn router(state: EvidenceApiState) -> Router {
    Router::new()
        .route("/api/evidence/environments", get(handlers::list).post(handlers::create))
        .route("/api/evidence/environments/{id}", put(handlers::update).delete(handlers::delete))
        .route_layer(middleware::from_fn_with_state(state.clone(), guard::protect_mutations))
        .route_layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

#[cfg(test)]
mod tests;

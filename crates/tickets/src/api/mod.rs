mod handlers;
mod testable;

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post};

use crate::application::{JiraOauthGateway, JiraOauthService};
use qgate_settings::application::CredentialStore;
use qgate_web::{ApiToken, MutationGuard};

pub use testable::{TestableApiState, testable_router};

// The settings page hosts the "Connect Jira" button, so these routes accept its request header.
const REQUEST_HEADER_VALUE: &str = "settings";
const MAX_BODY_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub struct JiraOauthApiState {
    oauth: Arc<JiraOauthService<dyn JiraOauthGateway>>,
    credentials: Arc<dyn CredentialStore>,
    guard: Arc<MutationGuard>,
}

impl JiraOauthApiState {
    pub fn new(
        gateway: Arc<dyn JiraOauthGateway>,
        credentials: Arc<dyn CredentialStore>,
        allowed_hosts: &[String],
        token: ApiToken,
    ) -> Self {
        let guard = Arc::new(MutationGuard::new(REQUEST_HEADER_VALUE, allowed_hosts, token));
        Self { oauth: Arc::new(JiraOauthService::new(gateway)), credentials, guard }
    }
}

pub fn router(state: JiraOauthApiState) -> Router {
    Router::new()
        .route("/api/jira/oauth/connect", post(handlers::connect))
        .route("/api/jira/oauth/callback", get(handlers::callback))
        .route("/api/jira/oauth/status", get(handlers::status))
        .route_layer(middleware::from_fn_with_state(state.clone(), handlers::protect_mutations))
        .route_layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

#[cfg(test)]
mod tests;

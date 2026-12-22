mod guard;
mod handlers;
mod review_rules;

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{delete, get, post};

use crate::application::RulebookService;
use qgate_web::{ApiToken, MutationGuard};

pub use guard::{REQUEST_HEADER, REQUEST_HEADER_VALUE};

pub const MAX_BODY_BYTES: usize = 16 * 1024;

#[derive(Clone)]
pub struct RulebookApiState {
    service: Arc<RulebookService>,
    guard: Arc<MutationGuard>,
}

impl RulebookApiState {
    pub fn new(service: Arc<RulebookService>, allowed_hosts: Vec<String>, token: ApiToken) -> Self {
        let guard = Arc::new(MutationGuard::new(guard::REQUEST_HEADER_VALUE, &allowed_hosts, token));
        Self { service, guard }
    }
}

pub fn router(state: RulebookApiState) -> Router {
    Router::new()
        .route("/rulebook", get(review_rules::moved_rulebook))
        .route("/policy", get(review_rules::moved_policy))
        .route("/eval", get(review_rules::moved_eval))
        .route("/api/rulebook", get(handlers::get_rulebook))
        .route("/api/rulebook/repos", get(handlers::repos))
        .route("/api/rulebook/{repo}/rules/{id}/decision", post(handlers::decide))
        .route("/api/rulebook/{repo}/rules", post(handlers::team_rule))
        .route("/rules", get(review_rules::page))
        .route("/api/rules/global", get(review_rules::global).post(review_rules::save_global))
        .route("/api/rules/global/{id}", delete(review_rules::remove_global))
        .route("/api/rules/repo", get(review_rules::repository))
        .route("/api/rules/repo/{repo}/global/{id}", post(review_rules::set_enabled))
        .route("/api/rules/repo/{repo}/rules/{id}/make-global", post(review_rules::make_global))
        .route_layer(middleware::from_fn_with_state(state.clone(), guard::protect_mutations))
        .route_layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

#[cfg(test)]
mod review_rules_tests;
#[cfg(test)]
mod tests;

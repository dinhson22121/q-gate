mod bases;
mod handlers;
mod views;

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post};

use crate::application::{
    BaseRefreshConfig, CurrentProvenance, EvalBaseService, EvalStatus, EvalStore, GetEvalRun, ListEvalRuns, RepoModels,
};
use qgate_web::{ApiToken, MutationGuard};

pub const REQUEST_HEADER_VALUE: &str = "eval";
const MAX_BODY_BYTES: usize = 4 * 1024;

#[derive(Clone)]
pub struct EvalApiState {
    list: Arc<ListEvalRuns>,
    get: Arc<GetEvalRun>,
    status: Arc<EvalStatus>,
    current: Arc<dyn CurrentProvenance>,
    repo_models: Arc<dyn RepoModels>,
    bases: Arc<EvalBaseService>,
    base_config: Arc<dyn BaseRefreshConfig>,
    guard: Arc<MutationGuard>,
}

impl EvalApiState {
    pub fn new(
        store: Arc<dyn EvalStore>,
        current: Arc<dyn CurrentProvenance>,
        repo_models: Arc<dyn RepoModels>,
        bases: Arc<EvalBaseService>,
        base_config: Arc<dyn BaseRefreshConfig>,
        allowed_hosts: &[String],
        token: ApiToken,
    ) -> Self {
        Self {
            list: Arc::new(ListEvalRuns::new(store.clone())),
            get: Arc::new(GetEvalRun::new(store.clone())),
            status: Arc::new(EvalStatus::new(store)),
            current,
            repo_models,
            bases,
            base_config,
            guard: Arc::new(MutationGuard::new(REQUEST_HEADER_VALUE, allowed_hosts, token)),
        }
    }
}

pub fn router(state: EvalApiState) -> Router {
    Router::new()
        .route("/eval", get(handlers::page))
        .route("/api/eval/runs", get(handlers::list_runs))
        .route("/api/eval/runs/{id}", get(handlers::get_run))
        .route("/api/eval/status", get(handlers::status))
        .route("/api/eval/bases", get(bases::list))
        .route("/api/eval/bases/{repo}", get(bases::show))
        .route("/api/eval/bases/{repo}/build", post(bases::build))
        .route_layer(middleware::from_fn_with_state(state.clone(), bases::protect_mutations))
        .route_layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

#[cfg(test)]
mod tests;

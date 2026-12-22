mod guard;
mod handlers;
mod learn;
mod views;

use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::get;

use crate::application::{
    BackgroundEvalRunner, CurrentProvenance, EvalStatus, EvalStore, GetEvalRun, GetRuleResults, ListEvalRuns,
    RepoModels,
};
use qgate_web::{ApiToken, MutationGuard};

pub use learn::{LearnApiState, learn_router};

pub const REQUEST_HEADER_VALUE: &str = "eval";
const MAX_BODY_BYTES: usize = 4 * 1024;

#[derive(Clone)]
pub struct EvalApiState {
    list: Arc<ListEvalRuns>,
    get: Arc<GetEvalRun>,
    rules: Arc<GetRuleResults>,
    status: Arc<EvalStatus>,
    runner: Option<Arc<BackgroundEvalRunner>>,
    current: Arc<dyn CurrentProvenance>,
    repo_models: Arc<dyn RepoModels>,
    guard: Arc<MutationGuard>,
}

impl EvalApiState {
    pub fn new(
        store: Arc<dyn EvalStore>,
        current: Arc<dyn CurrentProvenance>,
        repo_models: Arc<dyn RepoModels>,
        allowed_hosts: &[String],
        token: ApiToken,
    ) -> Self {
        Self {
            list: Arc::new(ListEvalRuns::new(store.clone())),
            get: Arc::new(GetEvalRun::new(store.clone())),
            rules: Arc::new(GetRuleResults::new(store.clone())),
            status: Arc::new(EvalStatus::new(store)),
            runner: None,
            current,
            repo_models,
            guard: Arc::new(MutationGuard::new(REQUEST_HEADER_VALUE, allowed_hosts, token)),
        }
    }

    pub fn with_runner(mut self, runner: Arc<BackgroundEvalRunner>) -> Self {
        self.runner = Some(runner);
        self
    }
}

pub fn router(state: EvalApiState) -> Router {
    Router::new()
        .route("/api/eval/runs", get(handlers::list_runs).post(handlers::start_run))
        .route("/api/eval/runs/{id}", get(handlers::get_run))
        .route("/api/eval/rules", get(handlers::rule_results))
        .route("/api/eval/status", get(handlers::status))
        .route_layer(middleware::from_fn_with_state(state.guard.clone(), guard::protect_mutations))
        .route_layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

#[cfg(test)]
mod tests;

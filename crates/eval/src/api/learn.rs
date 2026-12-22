use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::StatusCode;
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::{Deserialize, Serialize};

use super::REQUEST_HEADER_VALUE;
use super::guard::protect_mutations;
use super::handlers::ApiError;
use crate::application::{LearnFromRepo, LearnScope, LearnStep, LearnView};
use qgate_web::{ApiToken, MutationGuard};

const MAX_BODY_BYTES: usize = 4 * 1024;
const HINT: &str = "body must be {\"repo\": string, \"cases_only\"?: boolean}";

#[derive(Clone)]
pub struct LearnApiState {
    service: Arc<LearnFromRepo>,
    guard: Arc<MutationGuard>,
}

impl LearnApiState {
    pub fn new(service: Arc<LearnFromRepo>, allowed_hosts: &[String], token: ApiToken) -> Self {
        Self { service, guard: Arc::new(MutationGuard::new(REQUEST_HEADER_VALUE, allowed_hosts, token)) }
    }
}

pub fn learn_router(state: LearnApiState) -> Router {
    Router::new()
        .route("/api/eval/learn", get(show).post(start))
        .route_layer(middleware::from_fn_with_state(state.guard.clone(), protect_mutations))
        .route_layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

#[derive(Serialize)]
struct LearnBody {
    repo: String,
    step: Option<LearnStep>,
    last_error: Option<String>,
    learned_at: Option<String>,
    cases: usize,
    without_case: Vec<String>,
    rules_cost_usd: f64,
    cases_cost_usd: f64,
}

fn body(repo: String, view: LearnView) -> LearnBody {
    let learned = view.learned.unwrap_or_default();
    LearnBody {
        repo,
        step: view.state.step,
        last_error: view.state.last_error,
        learned_at: learned.learned_at.map(|at| at.to_rfc3339()),
        cases: learned.cases.len(),
        without_case: learned.without_case,
        rules_cost_usd: learned.rules_cost_usd,
        cases_cost_usd: learned.cases_cost_usd,
    }
}

#[derive(Deserialize)]
struct RepoQuery {
    repo: String,
}

async fn show(State(state): State<LearnApiState>, Query(query): Query<RepoQuery>) -> Result<Json<LearnBody>, ApiError> {
    let view = state.service.view(&query.repo).await?;
    Ok(Json(body(query.repo, view)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartBody {
    repo: String,
    #[serde(default)]
    cases_only: bool,
}

async fn start(State(state): State<LearnApiState>, request: Bytes) -> Result<Response, ApiError> {
    let StartBody { repo, cases_only } =
        serde_json::from_slice(&request).map_err(|_| ApiError::BadRequest(HINT.into()))?;
    let scope = if cases_only { LearnScope::CasesOnly } else { LearnScope::RulesAndCases };
    state.service.start(&repo, scope).await?;
    let view = state.service.view(&repo).await?;
    Ok((StatusCode::ACCEPTED, Json(body(repo, view))).into_response())
}

#[cfg(test)]
#[path = "learn_tests.rs"]
mod tests;

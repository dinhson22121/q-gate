use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::response::IntoResponse;
use axum::routing::get;
use serde::Deserialize;

use super::handlers::{ApiError, ApiResult, blocking};
use crate::application::RecordRuns;

#[derive(Clone)]
pub struct RunsApiState {
    runs: Arc<RecordRuns>,
}

impl RunsApiState {
    pub fn new(runs: Arc<RecordRuns>) -> Self {
        Self { runs }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    limit: Option<usize>,
}

pub fn runs_router(state: RunsApiState) -> Router {
    Router::new()
        .route("/api/evidence/storage", get(storage))
        .route("/api/evidence/runs", get(list))
        .route("/api/evidence/runs/{id}", get(show))
        .with_state(state)
}

async fn storage(State(state): State<RunsApiState>) -> ApiResult {
    let runs = state.runs.clone();
    let report = blocking(move || Ok(runs.storage())).await?;
    Ok(Json(report).into_response())
}

async fn list(State(state): State<RunsApiState>, Query(query): Query<ListQuery>) -> ApiResult {
    let runs = state.runs.clone();
    let listed = blocking(move || runs.list(query.limit)).await?;
    Ok(Json(listed).into_response())
}

async fn show(State(state): State<RunsApiState>, Path(id): Path<String>) -> ApiResult {
    let id: i64 = id.parse().map_err(|_| ApiError::bad_request("invalid run id"))?;
    let runs = state.runs.clone();
    let run = blocking(move || runs.get(id)).await?;
    Ok(Json(run).into_response())
}

#[cfg(test)]
#[path = "runs_tests.rs"]
mod tests;

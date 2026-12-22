use std::collections::HashMap;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::EvalApiState;
use super::views::{RunDetailView, RunItem, StatusBody};
use crate::application::{BackgroundEvalState, EvalError};
use crate::domain::rule_results::RuleResultsSummary;

const DEFAULT_LIMIT: u32 = 30;

pub(super) enum ApiError {
    BadRequest(String),
    NotFound(String),
    Conflict(String),
    Unprocessable(String),
    Internal,
}

impl From<EvalError> for ApiError {
    fn from(error: EvalError) -> Self {
        match error {
            EvalError::InvalidInput(message) => Self::BadRequest(message),
            EvalError::NotFound(message) => Self::NotFound(message),
            EvalError::Busy(message) => Self::Conflict(message),
            other => {
                eprintln!("qgate eval api: {other}");
                Self::Internal
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            Self::NotFound(message) => (StatusCode::NOT_FOUND, message),
            Self::Conflict(message) => (StatusCode::CONFLICT, message),
            Self::Unprocessable(message) => (StatusCode::UNPROCESSABLE_ENTITY, message),
            Self::Internal => (StatusCode::INTERNAL_SERVER_ERROR, "internal error".into()),
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}

async fn blocking<T, F>(work: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, EvalError> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| {
            eprintln!("qgate eval api: worker failed: {e}");
            ApiError::Internal
        })?
        .map_err(ApiError::from)
}

#[derive(Serialize)]
pub(super) struct RunList {
    runs: Vec<RunItem>,
}

pub(super) async fn list_runs(
    State(state): State<EvalApiState>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<RunList>, ApiError> {
    let limit = match params.get("limit").map(|v| v.trim()).filter(|v| !v.is_empty()) {
        None => DEFAULT_LIMIT,
        Some(raw) => raw.parse().map_err(|_| ApiError::BadRequest("invalid limit".into()))?,
    };
    let entries = blocking(move || state.list.execute(limit)).await?;
    Ok(Json(RunList { runs: entries.iter().map(RunItem::from).collect() }))
}

pub(super) async fn get_run(
    State(state): State<EvalApiState>,
    Path(id): Path<i64>,
) -> Result<Json<RunDetailView>, ApiError> {
    let detail =
        blocking(move || state.get.execute(id)).await?.ok_or_else(|| ApiError::NotFound("not found".into()))?;
    Ok(Json(detail.into()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartRunRequest {
    repo: Option<String>,
    #[serde(default)]
    confirm_cost: bool,
}

pub(super) async fn start_run(State(state): State<EvalApiState>, body: Bytes) -> Result<Response, ApiError> {
    let request: StartRunRequest = serde_json::from_slice(&body)
        .map_err(|_| ApiError::Unprocessable("body must be {\"repo\": string|null, \"confirm_cost\": true}".into()))?;
    if !request.confirm_cost {
        return Err(ApiError::Unprocessable("confirm_cost must be true to start an eval run".into()));
    }
    let Some(runner) = state.runner.as_ref() else {
        return Err(ApiError::Internal);
    };
    let repo = request.repo.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
    runner.start(repo)?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "running": true }))).into_response())
}

#[derive(Deserialize, Default)]
pub(super) struct RulesQuery {
    repo: Option<String>,
}

pub(super) async fn rule_results(
    State(state): State<EvalApiState>,
    Query(query): Query<RulesQuery>,
) -> Result<Json<RuleResultsSummary>, ApiError> {
    let repo = query.repo.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
    let summary = blocking(move || state.rules.execute(repo.as_deref())).await?;
    Ok(Json(summary))
}

pub(super) async fn status(State(state): State<EvalApiState>) -> Result<Json<StatusBody>, ApiError> {
    let current = state.current.current().await;
    let repo_models = state.repo_models.list().await;
    let background = state.runner.as_ref().map_or_else(BackgroundEvalState::default, |r| r.state());
    let view = blocking(move || state.status.execute(current, &repo_models)).await?;
    Ok(Json(StatusBody::from_parts(view, background)))
}

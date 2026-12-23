use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use chrono::Utc;
use serde_json::{Value, json};

use super::DashboardState;
use crate::application::{DashboardSummary, GetRun, HistoryError, ListRuns, RecurringIssues, RunStatus, TicketHistory};
use qgate_web::ui::{self, Nav};

const DASHBOARD_HTML: &str = include_str!("assets/dashboard.html");

pub(super) enum ApiError {
    BadRequest(String),
    NotFound,
    Internal,
}

pub(super) fn error_body(message: &str) -> Json<Value> {
    Json(json!({ "error": message }))
}

impl From<HistoryError> for ApiError {
    fn from(err: HistoryError) -> Self {
        match err {
            HistoryError::InvalidInput(message) => Self::BadRequest(message),
            HistoryError::Storage(detail) => {
                eprintln!("qgate dashboard: {detail}");
                Self::Internal
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            Self::BadRequest(message) => (StatusCode::BAD_REQUEST, error_body(&message)).into_response(),
            Self::NotFound => (StatusCode::NOT_FOUND, error_body("not found")).into_response(),
            Self::Internal => (StatusCode::INTERNAL_SERVER_ERROR, error_body("internal error")).into_response(),
        }
    }
}

type ApiResult = Result<Json<Value>, ApiError>;

async fn blocking<T, F>(work: F) -> ApiResult
where
    T: serde::Serialize + Send + 'static,
    F: FnOnce() -> Result<T, HistoryError> + Send + 'static,
{
    let result = tokio::task::spawn_blocking(work).await.map_err(|err| {
        eprintln!("qgate dashboard: worker failed: {err}");
        ApiError::Internal
    })??;
    serde_json::to_value(result).map(Json).map_err(|err| {
        eprintln!("qgate dashboard: serialization failed: {err}");
        ApiError::Internal
    })
}

fn parse_param<T: std::str::FromStr>(params: &HashMap<String, String>, name: &str) -> Result<Option<T>, ApiError> {
    match params.get(name).map(|v| v.trim()).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(raw) => raw.parse().map(Some).map_err(|_| ApiError::BadRequest(format!("invalid {name}"))),
    }
}

pub(super) async fn healthz() -> &'static str {
    "ok"
}

pub(super) async fn index(State(state): State<DashboardState>) -> Html<String> {
    let html = ui::render(DASHBOARD_HTML, Nav::Dashboard);
    Html(match &state.token {
        Some(token) => token.inject(&html),
        None => html,
    })
}

pub(super) async fn not_found() -> ApiError {
    ApiError::NotFound
}

pub(super) async fn summary(State(state): State<DashboardState>) -> ApiResult {
    blocking(move || DashboardSummary::new(state.repository).execute(Utc::now())).await
}

pub(super) async fn recurring(State(state): State<DashboardState>) -> ApiResult {
    blocking(move || RecurringIssues::new(state.repository).execute(Utc::now())).await
}

pub(super) async fn list_runs(
    State(state): State<DashboardState>,
    Query(params): Query<HashMap<String, String>>,
) -> ApiResult {
    let status = parse_param::<RunStatus>(&params, "status")?;
    let limit = parse_param::<u32>(&params, "limit")?;
    let offset = parse_param::<u32>(&params, "offset")?.unwrap_or(0);
    let repo = params.get("repo").cloned();
    blocking(move || ListRuns::new(state.repository).execute(repo, status, limit, offset)).await
}

pub(super) async fn get_run(State(state): State<DashboardState>, Path(id): Path<String>) -> ApiResult {
    let id: i64 = id.parse().map_err(|_| ApiError::BadRequest("invalid run id".into()))?;
    let run = blocking(move || GetRun::new(state.repository).execute(id)).await?;
    if run.0.is_null() { Err(ApiError::NotFound) } else { Ok(run) }
}

pub(super) async fn get_ticket(State(state): State<DashboardState>, Path(key): Path<String>) -> ApiResult {
    blocking(move || TicketHistory::new(state.repository).execute(&key)).await
}

fn export_filename(repo: &str, sha7: &str, id: i64) -> String {
    let safe = |text: &str| -> String {
        text.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect()
    };
    let tag = if sha7.is_empty() { format!("run{id}") } else { safe(sha7) };
    format!("qgate-review-{}-{tag}.md", safe(repo))
}

pub(super) async fn export_run(State(state): State<DashboardState>, Path(id): Path<String>) -> Response {
    let Ok(id) = id.parse::<i64>() else {
        return (StatusCode::BAD_REQUEST, error_body("invalid run id")).into_response();
    };
    let repo = state.repository;
    let run = match tokio::task::spawn_blocking(move || GetRun::new(repo).execute(id)).await {
        Ok(Ok(Some(run))) => run,
        Ok(Ok(None)) => return (StatusCode::NOT_FOUND, error_body("not found")).into_response(),
        Ok(Err(err)) => return ApiError::from(err).into_response(),
        Err(err) => {
            eprintln!("qgate dashboard: worker failed: {err}");
            return ApiError::Internal.into_response();
        }
    };
    let Some(markdown) = run.report_md.clone() else {
        return (StatusCode::NOT_FOUND, error_body("this run has no exportable review (older run, or no report)"))
            .into_response();
    };
    let sha7: String = run.commit.clone().unwrap_or_default().chars().take(7).collect();
    let filename = export_filename(&run.repo_name, &sha7, run.id);
    (
        [
            (header::CONTENT_TYPE, "text/markdown; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{filename}\"")),
        ],
        markdown,
    )
        .into_response()
}

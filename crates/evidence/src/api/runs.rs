use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, Request, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderName, Response, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use futures::stream::{self, Stream};
use qgate_web::ui::{self, Nav};
use qgate_web::{ApiToken, MutationGuard};
use serde::Deserialize;
use tokio::io::AsyncReadExt;

use super::guard::REQUEST_HEADER_VALUE;
use super::handlers::{ApiError, ApiResult, blocking, error_response};
use crate::application::{RecordRuns, RunTicketEvidence};

const RUN_PAGE: &str = include_str!("assets/evidence-run.html");
const CHUNK_BYTES: usize = 64 * 1024;
const NOSNIFF: HeaderName = HeaderName::from_static("x-content-type-options");

#[derive(Clone)]
pub struct RunsApiState {
    runs: Arc<RecordRuns>,
    runner: Option<Arc<RunTicketEvidence>>,
    guard: Option<Arc<MutationGuard>>,
}

impl RunsApiState {
    pub fn new(runs: Arc<RecordRuns>) -> Self {
        Self { runs, runner: None, guard: None }
    }

    pub fn with_runner(mut self, runner: Arc<RunTicketEvidence>, allowed_hosts: Vec<String>, token: ApiToken) -> Self {
        self.runner = Some(runner);
        self.guard = Some(Arc::new(MutationGuard::new(REQUEST_HEADER_VALUE, &allowed_hosts, token)));
        self
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartRunBody {
    ticket: String,
    environment_id: i64,
}

async fn protect_mutations(State(state): State<RunsApiState>, request: Request, next: Next) -> Response<Body> {
    let Some(guard) = &state.guard else {
        return next.run(request).await;
    };
    match guard.check(request.method(), request.headers()) {
        Ok(()) => next.run(request).await,
        Err(rejection) => error_response(rejection.status, rejection.message),
    }
}

pub fn runs_router(state: RunsApiState) -> Router {
    Router::new()
        .route("/api/evidence/storage", get(storage))
        .route("/api/evidence/runs", get(list).post(start))
        .route("/api/evidence/runs/{id}", get(show))
        .route("/api/evidence/runs/{id}/files", get(files))
        .route("/api/evidence/runs/{id}/files/{part}/{name}", get(download))
        .route("/evidence/runs/{id}", get(run_page))
        .route("/evidence/runs/{id}/", get(run_page))
        .route_layer(middleware::from_fn_with_state(state.clone(), protect_mutations))
        .with_state(state)
}

fn parse_run_id(raw: &str) -> Result<i64, ApiError> {
    raw.parse().map_err(|_| ApiError::bad_request("invalid run id"))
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
    let id = parse_run_id(&id)?;
    let runs = state.runs.clone();
    let run = blocking(move || runs.get(id)).await?;
    Ok(Json(run).into_response())
}

async fn files(State(state): State<RunsApiState>, Path(id): Path<String>) -> ApiResult {
    let id = parse_run_id(&id)?;
    let runs = state.runs.clone();
    let parts = blocking(move || runs.files(id)).await?;
    Ok(Json(parts).into_response())
}

async fn download(
    State(state): State<RunsApiState>,
    Path((id, part, name)): Path<(String, String, String)>,
) -> ApiResult {
    let id = parse_run_id(&id)?;
    let runs = state.runs.clone();
    let filename = name.clone();
    let opened = blocking(move || runs.open_file(id, &part, &name)).await?;
    let disposition = if opened.kind.is_attachment() { "attachment" } else { "inline" };
    Response::builder()
        .header(CONTENT_TYPE, opened.kind.content_type())
        .header(CONTENT_LENGTH, opened.size.to_string())
        .header(CONTENT_DISPOSITION, format!("{disposition}; filename=\"{filename}\""))
        .header(NOSNIFF, "nosniff")
        .body(Body::from_stream(file_chunks(tokio::fs::File::from_std(opened.file))))
        .map_err(|_| ApiError::internal())
}

fn file_chunks(file: tokio::fs::File) -> impl Stream<Item = std::io::Result<Bytes>> {
    stream::try_unfold(file, |mut file| async move {
        let mut buffer = vec![0; CHUNK_BYTES];
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            return Ok(None);
        }
        buffer.truncate(read);
        Ok(Some((Bytes::from(buffer), file)))
    })
}

async fn run_page() -> Html<String> {
    Html(ui::render(RUN_PAGE, Nav::Evidence))
}

async fn start(State(state): State<RunsApiState>, body: Bytes) -> ApiResult {
    let Some(runner) = state.runner.clone() else {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "evidence runner is not configured"));
    };
    let req: StartRunBody =
        serde_json::from_slice(&body).map_err(|err| ApiError::bad_request(&format!("invalid request body: {err}")))?;
    let run = runner.start(&req.ticket, req.environment_id).await?;
    Ok((StatusCode::ACCEPTED, Json(run)).into_response())
}

#[cfg(test)]
#[path = "runs_tests.rs"]
mod tests;

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderName, Response};
use axum::response::{Html, IntoResponse};
use axum::routing::get;
use futures::stream::{self, Stream};
use serde::Deserialize;
use tokio::io::AsyncReadExt;

use super::handlers::{ApiError, ApiResult, blocking};
use crate::application::RecordRuns;

const RUN_PAGE: &str = include_str!("assets/evidence-run.html");
const CHUNK_BYTES: usize = 64 * 1024;
const NOSNIFF: HeaderName = HeaderName::from_static("x-content-type-options");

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
        .route("/api/evidence/runs/{id}/files", get(files))
        .route("/api/evidence/runs/{id}/files/{part}/{name}", get(download))
        .route("/evidence/runs/{id}", get(run_page))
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

async fn run_page() -> Html<&'static str> {
    Html(RUN_PAGE)
}

#[cfg(test)]
#[path = "runs_tests.rs"]
mod tests;

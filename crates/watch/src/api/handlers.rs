use std::path::{Path, PathBuf};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Query, Request, State};
use axum::http::{Response, StatusCode};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse};
use serde::Deserialize;
use serde_json::{Value, json};

use super::ReposApiState;
use crate::application::manage_repos::{DEFAULT_DISCOVER_PAGE_SIZE, MAX_IMPORTED_REPOS, ManageError, RepoBrowser};
use crate::application::pick_ticket::PickError;
use crate::application::ports::{RepoRegistry, WatchError, WatchedRepo};
use crate::domain::browse::DiscoverPage;
use crate::domain::main_tickets::LandedTicket;
use crate::domain::open_tickets::OpenTicket;
use qgate_web::ui::{self, Nav};

const REPOS_HTML: &str = include_str!("assets/repos.html");
const PATH_HINT: &str = "body must be {\"path\": \"<folder>\"} or {\"paths\": [\"<folder>\"]}";
const SCAN_HINT: &str =
    "body must be {\"path\": \"<folder>\", \"ticket\": \"<KEY>\"}, plus \"branch\" for an open branch";
const MAX_TICKET_LEN: usize = 64;
const MAX_BRANCH_LEN: usize = 255;
const MAX_QUERY_CHARS: usize = 100;
const SHORT_SHA_CHARS: usize = 7;

fn error_response(status: StatusCode, message: &str) -> Response<Body> {
    (status, Json(json!({ "error": message }))).into_response()
}

pub(super) struct ApiError(Box<Response<Body>>);

impl ApiError {
    fn new(status: StatusCode, message: &str) -> Self {
        Self(Box::new(error_response(status, message)))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response<Body> {
        *self.0
    }
}

fn manage_error(err: ManageError) -> ApiError {
    match err {
        ManageError::OutsideBase => ApiError::new(StatusCode::FORBIDDEN, &err.to_string()),
        ManageError::NotFound(_) => ApiError::new(StatusCode::NOT_FOUND, &err.to_string()),
        ManageError::TooManyRepos(_) => ApiError::new(StatusCode::CONFLICT, &err.to_string()),
        ManageError::NotADirectory(_) | ManageError::NotGitRoot(_) | ManageError::Watch(WatchError::InvalidRepo(_)) => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, &err.to_string())
        }
        other => {
            eprintln!("qgate repos: {other}");
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

type ApiResult = Result<Response<Body>, ApiError>;

pub(super) async fn protect_mutations<R: RepoRegistry, B: RepoBrowser>(
    State(state): State<ReposApiState<R, B>>,
    request: Request,
    next: Next,
) -> Response<Body> {
    match state.guard.check(request.method(), request.headers()) {
        Ok(()) => next.run(request).await,
        Err(rejection) => error_response(rejection.status, rejection.message),
    }
}

pub(super) async fn page<R: RepoRegistry, B: RepoBrowser>(State(state): State<ReposApiState<R, B>>) -> Html<String> {
    Html(state.guard.token().inject(&ui::render(REPOS_HTML, Nav::Repositories)))
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn host_base_for(base: &Path) -> String {
    std::env::var("REPOS_PATH").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| text(base))
}

fn discover_json(page: &DiscoverPage) -> Value {
    let base = text(&page.base);
    let host_base = host_base_for(&page.base);
    json!({
        "base": base,
        "host_base": host_base,
        "total": page.total,
        "page": page.page,
        "page_size": page.page_size,
        "total_pages": page.total_pages,
        "truncated": page.truncated,
        "query_too_short": page.query_too_short,
        "repos": page.repos.iter().map(|r| json!({
            "name": r.name,
            "path": text(&r.path),
            "rel_path": r.rel_path,
            "imported": r.imported,
        })).collect::<Vec<_>>(),
    })
}

fn repo_json(repo: &WatchedRepo) -> Value {
    json!({ "name": repo.name, "path": text(&repo.path), "exists": repo.path.is_dir() })
}

#[derive(Deserialize)]
pub(super) struct DiscoverQuery {
    q: Option<String>,
    page: Option<usize>,
    refresh: Option<String>,
}

pub(super) async fn discover<R: RepoRegistry, B: RepoBrowser>(
    State(state): State<ReposApiState<R, B>>,
    Query(query): Query<DiscoverQuery>,
) -> ApiResult {
    let q = query.q.unwrap_or_default();
    if q.chars().count() > MAX_QUERY_CHARS {
        return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "q must be at most 100 characters"));
    }
    let page = query.page.unwrap_or(1);
    let refresh = matches!(query.refresh.as_deref().map(str::trim), Some("1" | "true" | "yes"));
    let result = state.service.discover(&q, page, DEFAULT_DISCOVER_PAGE_SIZE, refresh).await.map_err(manage_error)?;
    Ok(Json(discover_json(&result)).into_response())
}

pub(super) async fn list<R: RepoRegistry, B: RepoBrowser>(State(state): State<ReposApiState<R, B>>) -> ApiResult {
    let repos = state.service.list().await.map_err(manage_error)?;
    let repos: Vec<Value> = repos.iter().map(repo_json).collect();
    let base = state.service.base_dir();
    let host_base = host_base_for(&base);
    Ok(Json(json!({ "repos": repos, "max_repos": MAX_IMPORTED_REPOS, "base": text(&base), "host_base": host_base }))
        .into_response())
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ImportBody {
    Single { path: String },
    Many { paths: Vec<String> },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PathBody {
    path: String,
}

fn parse_path(body: &Bytes) -> Result<String, ApiError> {
    serde_json::from_slice::<PathBody>(body)
        .map(|b| b.path)
        .map_err(|_| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, PATH_HINT))
}

pub(super) async fn import<R: RepoRegistry, B: RepoBrowser>(
    State(state): State<ReposApiState<R, B>>,
    body: Bytes,
) -> ApiResult {
    match serde_json::from_slice::<ImportBody>(&body) {
        Ok(ImportBody::Single { path }) => {
            let repo = state.service.import(&path).await.map_err(manage_error)?;
            Ok((StatusCode::CREATED, Json(json!({ "repo": repo_json(&repo) }))).into_response())
        }
        Ok(ImportBody::Many { paths }) if !paths.is_empty() => {
            let repos = state.service.import_many(&paths).await.map_err(manage_error)?;
            let repos: Vec<Value> = repos.iter().map(repo_json).collect();
            Ok((StatusCode::CREATED, Json(json!({ "repos": repos }))).into_response())
        }
        _ => Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, PATH_HINT)),
    }
}

#[derive(Deserialize)]
pub(super) struct TicketsQuery {
    path: Option<String>,
    q: Option<String>,
}

pub(super) async fn tickets<R: RepoRegistry, B: RepoBrowser>(
    State(state): State<ReposApiState<R, B>>,
    Query(query): Query<TicketsQuery>,
) -> ApiResult {
    let search = query.q.unwrap_or_default();
    if search.chars().count() > MAX_QUERY_CHARS {
        return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "q must be at most 100 characters"));
    }
    let Some(path) = query.path else {
        return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "query must be ?path=<folder>&q=<text>"));
    };
    let path = require_imported(&state, &path).await?;
    let list = state.scanner.tickets(&path, &search).await.map_err(pick_error)?;
    let tickets: Vec<Value> =
        list.open.iter().map(open_ticket_json).chain(list.tickets.iter().map(ticket_json)).collect();
    Ok(Json(json!({ "base_ref": list.base_ref, "tickets": tickets })).into_response())
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(SHORT_SHA_CHARS).collect()
}

fn open_ticket_json(ticket: &OpenTicket) -> Value {
    json!({
        "state": "open",
        "key": ticket.key,
        "branch": ticket.tip.branch,
        "sha": ticket.tip.sha,
        "short_sha": short_sha(&ticket.tip.sha),
        "subject": ticket.tip.subject,
        "author": ticket.tip.author,
        "committed_at": ticket.tip.committed_at,
    })
}

fn ticket_json(ticket: &LandedTicket) -> Value {
    json!({
        "state": "merged",
        "key": ticket.key,
        "branch": ticket.branch,
        "sha": ticket.sha,
        "short_sha": short_sha(&ticket.sha),
        "subject": ticket.subject,
        "author": ticket.author,
        "committed_at": ticket.committed_at,
        "style": ticket.style.as_str(),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScanBody {
    path: String,
    ticket: String,
    branch: Option<String>,
}

fn parse_scan(request: &Bytes) -> Result<ScanBody, ApiError> {
    let body: ScanBody = serde_json::from_slice(request).map_err(|_| scan_hint())?;
    let branch_ok = body.branch.as_deref().is_none_or(|branch| !branch.is_empty() && branch.len() <= MAX_BRANCH_LEN);
    if is_ticket_key(&body.ticket) && branch_ok { Ok(body) } else { Err(scan_hint()) }
}

fn scan_hint() -> ApiError {
    ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, SCAN_HINT)
}

fn is_ticket_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_TICKET_LEN
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(super) async fn scan<R: RepoRegistry, B: RepoBrowser>(
    State(state): State<ReposApiState<R, B>>,
    request: Bytes,
) -> ApiResult {
    let body = parse_scan(&request)?;
    let path = require_imported(&state, &body.path).await?;
    let started = state.scanner.scan(&path, &body.ticket, body.branch.as_deref()).await.map_err(pick_error)?;
    let reply = json!({
        "started": true,
        "ticket": started.key,
        "branch": started.branch,
        "base": started.base,
        "head": started.head,
        "base_ref": started.base_ref,
    });
    Ok((StatusCode::ACCEPTED, Json(reply)).into_response())
}

async fn require_imported<R: RepoRegistry, B: RepoBrowser>(
    state: &ReposApiState<R, B>,
    path: &str,
) -> Result<PathBuf, ApiError> {
    let repos = state.service.list().await.map_err(manage_error)?;
    if repos.iter().any(|r| r.path == Path::new(path)) {
        Ok(PathBuf::from(path))
    } else {
        Err(ApiError::new(StatusCode::NOT_FOUND, "that repository is not imported"))
    }
}

fn pick_error(err: PickError) -> ApiError {
    match err {
        PickError::Git(detail) => {
            eprintln!("qgate repos: ticket picker git failure: {detail}");
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
        other => ApiError::new(StatusCode::CONFLICT, &other.to_string()),
    }
}

pub(super) async fn remove<R: RepoRegistry, B: RepoBrowser>(
    State(state): State<ReposApiState<R, B>>,
    body: Bytes,
) -> ApiResult {
    let path = parse_path(&body)?;
    if state.service.remove(Path::new(&path)).await.map_err(manage_error)? {
        Ok(Json(json!({ "removed": true })).into_response())
    } else {
        Err(ApiError::new(StatusCode::NOT_FOUND, "that repository is not imported"))
    }
}

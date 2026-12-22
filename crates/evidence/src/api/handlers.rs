use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{Response, StatusCode};
use axum::response::IntoResponse;
use serde::de::DeserializeOwned;
use serde_json::json;

use super::EvidenceApiState;
use crate::application::EvidenceError;
use crate::domain::environment::EnvironmentDraft;
use qgate_tickets::application::TicketError;

pub(super) type ApiResult = Result<Response<Body>, ApiError>;

pub(super) fn error_response(status: StatusCode, message: &str) -> Response<Body> {
    (status, Json(json!({ "error": message }))).into_response()
}

pub(super) struct ApiError(Box<Response<Body>>);

impl ApiError {
    fn new(status: StatusCode, message: &str) -> Self {
        Self(Box::new(error_response(status, message)))
    }

    pub(super) fn bad_request(message: &str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub(super) fn unavailable(message: &str) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, message)
    }

    pub(super) fn internal() -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response<Body> {
        *self.0
    }
}

impl From<EvidenceError> for ApiError {
    fn from(err: EvidenceError) -> Self {
        match err {
            EvidenceError::Invalid(error) => Self::bad_request(&error.to_string()),
            EvidenceError::InvalidFlow(detail) => Self::bad_request(&detail),
            EvidenceError::PermissionDenied(error) => Self::new(StatusCode::FORBIDDEN, &error.to_string()),
            EvidenceError::NotFound => Self::new(StatusCode::NOT_FOUND, "environment not found"),
            EvidenceError::NameTaken => Self::new(StatusCode::CONFLICT, "an environment with this name already exists"),
            EvidenceError::InvalidRun(error) => Self::bad_request(&error.to_string()),
            EvidenceError::RunNotFound => Self::new(StatusCode::NOT_FOUND, "evidence run not found"),
            EvidenceError::PartNotFound => Self::new(StatusCode::NOT_FOUND, "the run has no such part"),
            EvidenceError::FileNotFound => Self::new(StatusCode::NOT_FOUND, "evidence file not found"),
            EvidenceError::InvalidFile(_) => Self::bad_request("evidence file name or type is not served"),
            EvidenceError::FlowNotFound => {
                Self::new(StatusCode::NOT_FOUND, "no flow for this part: generate the flows first")
            }
            EvidenceError::FlowPlan(error) => Self::new(StatusCode::CONFLICT, &error.to_string()),
            EvidenceError::Tickets(error) => ticket_failure(&error),
            EvidenceError::StorageUnavailable(status) => Self::new(StatusCode::CONFLICT, status.describe()),
            EvidenceError::ComponentUnavailable(detail) => Self::new(StatusCode::SERVICE_UNAVAILABLE, &detail),
            EvidenceError::ComponentInstall(detail)
            | EvidenceError::Execution(detail)
            | EvidenceError::Generation(detail) => {
                eprintln!("qgate evidence: {detail}");
                Self::new(StatusCode::BAD_GATEWAY, &detail)
            }
            EvidenceError::Storage(detail) => {
                eprintln!("qgate evidence: {detail}");
                Self::internal()
            }
        }
    }
}

fn ticket_failure(error: &TicketError) -> ApiError {
    let status = match error {
        TicketError::NotFound(_) => StatusCode::NOT_FOUND,
        TicketError::NotTestable(_) => StatusCode::BAD_REQUEST,
        TicketError::Unauthorized(_) => StatusCode::CONFLICT,
        TicketError::Unavailable(_) | TicketError::Config(_) => StatusCode::SERVICE_UNAVAILABLE,
        TicketError::Invalid(_) => StatusCode::BAD_GATEWAY,
    };
    ApiError::new(status, &error.to_string())
}

pub(super) async fn blocking<T, F>(work: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, EvidenceError> + Send + 'static,
{
    let result = tokio::task::spawn_blocking(work).await.map_err(|err| {
        eprintln!("qgate evidence: worker failed: {err}");
        ApiError::internal()
    })?;
    result.map_err(ApiError::from)
}

pub(super) fn parse_body<T: DeserializeOwned>(body: &Bytes) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|err| ApiError::bad_request(&format!("invalid request body: {err}")))
}

fn parse_id(raw: &str) -> Result<i64, ApiError> {
    raw.parse().map_err(|_| ApiError::bad_request("invalid environment id"))
}

pub(super) async fn list(State(state): State<EvidenceApiState>) -> ApiResult {
    let service = state.service.clone();
    let environments = blocking(move || service.list()).await?;
    Ok(Json(environments).into_response())
}

pub(super) async fn create(State(state): State<EvidenceApiState>, body: Bytes) -> ApiResult {
    let draft: EnvironmentDraft = parse_body(&body)?;
    let service = state.service.clone();
    let environment = blocking(move || service.create(draft)).await?;
    Ok((StatusCode::CREATED, Json(environment)).into_response())
}

pub(super) async fn update(State(state): State<EvidenceApiState>, Path(id): Path<String>, body: Bytes) -> ApiResult {
    let id = parse_id(&id)?;
    let draft: EnvironmentDraft = parse_body(&body)?;
    let service = state.service.clone();
    let environment = blocking(move || service.update(id, draft)).await?;
    Ok(Json(environment).into_response())
}

pub(super) async fn delete(State(state): State<EvidenceApiState>, Path(id): Path<String>) -> ApiResult {
    let id = parse_id(&id)?;
    let service = state.service.clone();
    blocking(move || service.delete(id)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub(super) async fn component_status(State(state): State<EvidenceApiState>) -> ApiResult {
    let Some(component) = &state.component else {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "evidence component manager not configured"));
    };
    Ok(Json(component.status()).into_response())
}

pub(super) async fn component_enable(State(state): State<EvidenceApiState>) -> ApiResult {
    let Some(component) = &state.component else {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "evidence component manager not configured"));
    };
    let status = component.enable();
    Ok((StatusCode::ACCEPTED, Json(status)).into_response())
}

pub(super) async fn component_disable(State(state): State<EvidenceApiState>) -> ApiResult {
    let Some(component) = &state.component else {
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "evidence component manager not configured"));
    };
    let status = component.disable()?;
    Ok(Json(status).into_response())
}

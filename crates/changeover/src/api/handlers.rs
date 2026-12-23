use axum::Json;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{Response, StatusCode};
use axum::middleware::Next;
use axum::response::IntoResponse;
use serde_json::{Value, json};

use super::ChangeoverApiState;
use crate::application::{ChangeError, ChangeRequest};
use crate::domain::JobKind;

const HISTORY_LIMIT: u32 = 20;
const RESTART_LABEL: &str = "re-initialise qgate components from the stored settings";
const REQUESTED_BY: &str = "settings-page";

pub(super) type ApiResult = Result<Json<Value>, ApiError>;

pub(super) struct ApiError(Box<Response<Body>>);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response<Body> {
        *self.0
    }
}

fn error(status: StatusCode, message: &str) -> Response<Body> {
    (status, Json(json!({ "error": message, "field": null }))).into_response()
}

fn failure(err: ChangeError) -> ApiError {
    ApiError(Box::new(match &err {
        ChangeError::Busy(_) | ChangeError::NotCancellable(_) => error(StatusCode::CONFLICT, &err.to_string()),
        ChangeError::Cooldown { .. } => error(StatusCode::TOO_MANY_REQUESTS, &err.to_string()),
        ChangeError::Storage(detail) => {
            eprintln!("qgate changes: {detail}");
            error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }))
}

fn to_json(value: impl serde::Serialize) -> ApiResult {
    serde_json::to_value(value).map(Json).map_err(|e| {
        eprintln!("qgate changes: cannot serialize response: {e}");
        ApiError(Box::new(error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")))
    })
}

pub(super) async fn protect(State(state): State<ChangeoverApiState>, request: Request, next: Next) -> Response<Body> {
    let checked = match request.method() {
        &axum::http::Method::GET | &axum::http::Method::HEAD => state.guard.check_token(request.headers()),
        method => state.guard.check(method, request.headers()),
    };
    match checked {
        Ok(()) => next.run(request).await,
        Err(rejection) => error(rejection.status, rejection.message),
    }
}

pub(super) async fn status(State(state): State<ChangeoverApiState>) -> ApiResult {
    to_json(state.service.status().map_err(failure)?)
}

pub(super) async fn history(State(state): State<ChangeoverApiState>) -> ApiResult {
    to_json(state.service.history(HISTORY_LIMIT).map_err(failure)?)
}

pub(super) async fn cancel(State(state): State<ChangeoverApiState>) -> ApiResult {
    to_json(state.service.cancel().await.map_err(failure)?)
}

pub(super) async fn restart(State(state): State<ChangeoverApiState>) -> ApiResult {
    let request = ChangeRequest {
        kind: JobKind::Restart,
        requested_by: REQUESTED_BY.into(),
        label: RESTART_LABEL.into(),
        payload: String::new(),
        confirm_loosening: false,
        confirm_checks: false,
    };
    to_json(state.service.request(request).await.map_err(failure)?)
}

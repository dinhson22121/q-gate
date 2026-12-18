use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{Response, StatusCode};
use axum::middleware::Next;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};

use super::ClisApiState;
use crate::domain::{CliError, CliKind, ComponentStatus};

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

#[derive(Serialize)]
struct ListResponse {
    components: Vec<ComponentStatus>,
}

#[derive(Deserialize)]
pub(super) struct InstallRequest {
    clis: Vec<CliKind>,
}

#[derive(Serialize)]
struct InstallResponse {
    started: Vec<CliKind>,
    components: Vec<ComponentStatus>,
}

#[derive(Serialize)]
struct ComponentResponse {
    component: ComponentStatus,
}

#[derive(Serialize)]
struct CheckUpdateResponse {
    updating: bool,
    component: ComponentStatus,
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response<Body> {
    (status, Json(ErrorBody { error: message.into() })).into_response()
}

fn map_error(err: CliError) -> Response<Body> {
    let status = match &err {
        CliError::UnknownCli(_) => StatusCode::NOT_FOUND,
        CliError::InvalidPolicy(_) => StatusCode::BAD_REQUEST,
        CliError::InUse(_) | CliError::ExternallyManaged(_) | CliError::NotReady(_) => StatusCode::CONFLICT,
        CliError::InsufficientDiskSpace { .. } => StatusCode::INSUFFICIENT_STORAGE,
        _ => StatusCode::BAD_GATEWAY,
    };
    error_response(status, err.to_string())
}

pub(super) async fn protect(State(state): State<ClisApiState>, request: Request, next: Next) -> Response<Body> {
    match state.guard.check(request.method(), request.headers()) {
        Ok(()) => next.run(request).await,
        Err(rejection) => error_response(rejection.status, rejection.message),
    }
}

pub(super) async fn list(State(state): State<ClisApiState>) -> Response<Body> {
    let components = state.manager.status_all().await;
    (StatusCode::OK, Json(ListResponse { components })).into_response()
}

pub(super) async fn install(State(state): State<ClisApiState>, Json(body): Json<InstallRequest>) -> Response<Body> {
    if body.clis.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "clis must not be empty");
    }
    match state.manager.install(&body.clis) {
        Ok(started) => {
            let components = state.manager.status_all().await;
            (StatusCode::ACCEPTED, Json(InstallResponse { started, components })).into_response()
        }
        Err(err) => map_error(err),
    }
}

pub(super) async fn cancel(State(state): State<ClisApiState>, Path(raw_cli): Path<String>) -> Response<Body> {
    let cli: CliKind = match raw_cli.parse() {
        Ok(c) => c,
        Err(err) => return map_error(err),
    };
    if let Err(err) = state.manager.cancel(cli) {
        return map_error(err);
    }
    let component = state.manager.status(cli).await;
    (StatusCode::OK, Json(ComponentResponse { component })).into_response()
}

pub(super) async fn check_update(State(state): State<ClisApiState>, Path(raw_cli): Path<String>) -> Response<Body> {
    let cli: CliKind = match raw_cli.parse() {
        Ok(c) => c,
        Err(err) => return map_error(err),
    };
    match state.manager.check_update(cli).await {
        Ok(updating) => {
            let component = state.manager.status(cli).await;
            let status = if updating { StatusCode::ACCEPTED } else { StatusCode::OK };
            (status, Json(CheckUpdateResponse { updating, component })).into_response()
        }
        Err(err) => map_error(err),
    }
}

pub(super) async fn remove(State(state): State<ClisApiState>, Path(raw_cli): Path<String>) -> Response<Body> {
    let cli: CliKind = match raw_cli.parse() {
        Ok(c) => c,
        Err(err) => return map_error(err),
    };
    if let Err(err) = state.manager.remove(cli) {
        return map_error(err);
    }
    let component = state.manager.status(cli).await;
    (StatusCode::OK, Json(ComponentResponse { component })).into_response()
}

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use serde::Deserialize;
use serde_json::json;

use super::SettingsApiState;
use super::handlers::{ApiError, ApiResult, error_response};
use crate::changeover::application::{ChangeError, ChangeRequest};
use crate::changeover::domain::JobKind;
use crate::settings::application::SettingsError;
use crate::settings::application::transfer::{
    ExportSettings, ListKeys, PreviewImport, TrustKey, UntrustKey, import_file_label,
};
use crate::settings::domain::transfer::TransferError;

const REQUESTED_BY: &str = "settings-page";

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct ImportQuery {
    file: Option<String>,
    #[serde(default)]
    confirm_loosening: bool,
    #[serde(default)]
    confirm_checks: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TrustRequest {
    public_key: String,
    label: String,
}

fn transfer_failure(err: TransferError) -> ApiError {
    let status = match &err {
        TransferError::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        TransferError::ChecksUnconfirmed(_) => StatusCode::CONFLICT,
        TransferError::Storage(detail) => {
            eprintln!("qgate settings: {detail}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    let message = if status == StatusCode::INTERNAL_SERVER_ERROR { "internal error".into() } else { err.to_string() };
    let field = match &err {
        TransferError::Invalid(e) => Some(e.field.clone()),
        _ => None,
    };
    let checks = match &err {
        TransferError::ChecksUnconfirmed(found) => found.clone(),
        _ => Vec::new(),
    };
    ApiError::new(
        (status, Json(json!({ "error": message, "field": field, "code": err.code(), "checks": checks })))
            .into_response(),
    )
}

fn change_failure(err: ChangeError) -> ApiError {
    let status = match &err {
        ChangeError::Busy(_) | ChangeError::NotCancellable(_) => StatusCode::CONFLICT,
        ChangeError::Cooldown { .. } => StatusCode::TOO_MANY_REQUESTS,
        ChangeError::Storage(detail) => {
            eprintln!("qgate settings: {detail}");
            return ApiError::new(error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal error", None));
        }
    };
    ApiError::new(error_response(status, &err.to_string(), None))
}

fn require_token(state: &SettingsApiState, headers: &HeaderMap) -> Result<(), ApiError> {
    state
        .guard
        .check_token(headers)
        .map_err(|rejection| ApiError::new(error_response(rejection.status, rejection.message, None)))
}

async fn offload<T, F>(work: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, ApiError> + Send + 'static,
{
    tokio::task::spawn_blocking(work).await.map_err(|err| {
        eprintln!("qgate settings: worker failed: {err}");
        ApiError::new(error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal error", None))
    })?
}

pub(super) async fn export(State(state): State<SettingsApiState>, headers: HeaderMap) -> ApiResult {
    require_token(&state, &headers)?;
    let (deps, keys) = (state.deps.clone(), state.keys.clone());
    let envelope =
        offload(move || ExportSettings::new(&deps, keys.as_ref()).execute().map_err(transfer_failure)).await?;
    Ok(Json(envelope))
}

pub(super) async fn keys(State(state): State<SettingsApiState>, headers: HeaderMap) -> ApiResult {
    require_token(&state, &headers)?;
    let keys = state.keys.clone();
    let overview = offload(move || ListKeys::new(keys.as_ref()).execute().map_err(ApiError::from)).await?;
    Ok(Json(json!({ "own": overview.own, "trusted": overview.trusted })))
}

pub(super) async fn trust(State(state): State<SettingsApiState>, body: Bytes) -> ApiResult {
    let request: TrustRequest = serde_json::from_slice(&body).map_err(|e| {
        ApiError::new(error_response(StatusCode::UNPROCESSABLE_ENTITY, &format!("invalid request body: {e}"), None))
    })?;
    let keys = state.keys.clone();
    let trusted = offload(move || {
        TrustKey::new(keys.as_ref()).execute(&request.public_key, &request.label).map_err(ApiError::from)
    })
    .await?;
    Ok(Json(json!({ "trusted": trusted })))
}

pub(super) async fn untrust(State(state): State<SettingsApiState>, Path(key_id): Path<String>) -> ApiResult {
    let keys = state.keys.clone();
    offload(move || UntrustKey::new(keys.as_ref()).execute(&key_id).map_err(ApiError::from)).await?;
    Ok(Json(json!({ "removed": true })))
}

pub(super) async fn preview(
    State(state): State<SettingsApiState>,
    Query(query): Query<ImportQuery>,
    body: Bytes,
) -> ApiResult {
    drop(query);
    let (deps, keys) = (state.deps.clone(), state.keys.clone());
    let preview =
        offload(move || PreviewImport::new(&deps, keys.as_ref()).execute(&body).map_err(transfer_failure)).await?;
    Ok(Json(serde_json::to_value(preview).map_err(|e| {
        eprintln!("qgate settings: cannot serialize preview: {e}");
        ApiError::new(error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal error", None))
    })?))
}

pub(super) async fn queue_import(
    State(state): State<SettingsApiState>,
    Query(query): Query<ImportQuery>,
    body: Bytes,
) -> ApiResult {
    let payload = String::from_utf8(body.to_vec())
        .map_err(|_| transfer_failure(TransferError::Malformed("the file is not valid UTF-8 text".into())))?;
    let (deps, keys) = (state.deps.clone(), state.keys.clone());
    let checked = payload.clone();
    let preview =
        offload(move || PreviewImport::new(&deps, keys.as_ref()).execute(checked.as_bytes()).map_err(transfer_failure))
            .await?;
    if !preview.loosened.is_empty() && !query.confirm_loosening {
        let error = SettingsError::LooseningUnconfirmed(preview.loosened);
        return Err(ApiError::from(error));
    }
    if !preview.check_commands.is_empty() && !query.confirm_checks {
        return Err(transfer_failure(TransferError::ChecksUnconfirmed(preview.check_commands)));
    }
    let label = import_file_label(query.file.as_deref(), &preview.key_id);
    let job = state
        .changes
        .request(ChangeRequest {
            kind: JobKind::Import,
            requested_by: REQUESTED_BY.into(),
            label,
            payload,
            confirm_loosening: query.confirm_loosening,
            confirm_checks: query.confirm_checks,
        })
        .await
        .map_err(change_failure)?;
    Ok(Json(json!({ "job": job })))
}

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Query, Request, State};
use axum::http::header::ORIGIN;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

use super::JiraOauthApiState;
use crate::application::OauthError;

const CALLBACK_PATH: &str = "/api/jira/oauth/callback";
const CONNECTED_REDIRECT: &str = "/settings?jira=connected";
const FAILED_REDIRECT: &str = "/settings?jira=error";
const CONNECT_BODY_HINT: &str = "body must be {\"site\": \"https://<your-site>.atlassian.net\"}";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConnectRequest {
    site: String,
}

#[derive(Deserialize)]
pub(super) struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
}

fn redirect_uri(headers: &HeaderMap) -> Option<String> {
    let origin = Url::parse(headers.get(ORIGIN)?.to_str().ok()?).ok()?;
    let base = origin.origin();
    base.is_tuple().then(|| format!("{}{CALLBACK_PATH}", base.ascii_serialization()))
}

type ApiResult = Result<Json<Value>, Box<Response>>;

pub(super) fn error_response(status: StatusCode, message: &str, field: Option<&str>) -> Response {
    (status, Json(json!({ "error": message, "field": field }))).into_response()
}

pub(super) async fn protect_mutations(
    State(state): State<JiraOauthApiState>,
    request: Request,
    next: Next,
) -> Response<Body> {
    match state.guard.check(request.method(), request.headers()) {
        Ok(()) => next.run(request).await,
        Err(rejection) => error_response(rejection.status, rejection.message, None),
    }
}

fn failure(error: &OauthError) -> Response {
    match error {
        OauthError::Site(e) => error_response(StatusCode::UNPROCESSABLE_ENTITY, &e.to_string(), Some("site")),
        OauthError::Discovery(_) | OauthError::Registration(_) | OauthError::Token(_) => {
            eprintln!("qgate jira oauth: {error}");
            error_response(StatusCode::BAD_GATEWAY, "could not reach the Jira authorization server", None)
        }
        OauthError::UnknownState => error_response(StatusCode::BAD_REQUEST, &error.to_string(), None),
        OauthError::Storage(detail) => internal_error(detail),
    }
}

pub(super) async fn connect(State(state): State<JiraOauthApiState>, headers: HeaderMap, body: Bytes) -> Response {
    answer(start_connection(&state, &headers, &body).await)
}

async fn start_connection(state: &JiraOauthApiState, headers: &HeaderMap, body: &Bytes) -> ApiResult {
    let request: ConnectRequest = serde_json::from_slice(body)
        .map_err(|_| error_response(StatusCode::UNPROCESSABLE_ENTITY, CONNECT_BODY_HINT, None))?;
    let redirect_uri = redirect_uri(headers)
        .ok_or_else(|| error_response(StatusCode::BAD_REQUEST, "missing or invalid Origin header", None))?;
    let authorize_url = state.oauth.connect(&request.site, &redirect_uri).await.map_err(|e| failure(&e))?;
    Ok(Json(json!({ "authorize_url": authorize_url })))
}

fn answer(result: ApiResult) -> Response {
    result.map_or_else(|error| *error, IntoResponse::into_response)
}

pub(super) async fn callback(State(state): State<JiraOauthApiState>, Query(query): Query<CallbackQuery>) -> Response {
    let (Some(code), Some(returned_state)) = (query.code, query.state) else {
        return Redirect::to(FAILED_REDIRECT).into_response();
    };
    match state.oauth.complete(&returned_state, &code, state.credentials.as_ref()).await {
        Ok(()) => Redirect::to(CONNECTED_REDIRECT).into_response(),
        Err(error) => {
            eprintln!("qgate jira oauth: callback failed: {error}");
            Redirect::to(FAILED_REDIRECT).into_response()
        }
    }
}

pub(super) async fn status(State(state): State<JiraOauthApiState>) -> Response {
    let read = tokio::task::spawn_blocking(move || state.oauth.status(state.credentials.as_ref())).await;
    match read {
        Ok(Ok(status)) => Json(json!({ "connected": status.connected, "site": status.site })).into_response(),
        Ok(Err(error)) => internal_error(&error.to_string()),
        Err(error) => internal_error(&format!("worker failed: {error}")),
    }
}

fn internal_error(detail: &str) -> Response {
    eprintln!("qgate jira oauth: {detail}");
    error_response(StatusCode::INTERNAL_SERVER_ERROR, "internal error", None)
}

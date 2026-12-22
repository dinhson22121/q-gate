use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use qgate_web::MutationGuard;

pub(super) async fn protect_mutations(
    State(guard): State<Arc<MutationGuard>>,
    request: Request,
    next: Next,
) -> Response<Body> {
    match guard.check(request.method(), request.headers()) {
        Ok(()) => next.run(request).await,
        Err(rejection) => (rejection.status, Json(json!({ "error": rejection.message }))).into_response(),
    }
}

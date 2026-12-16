use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::Response;
use axum::middleware::Next;

use super::EvidenceApiState;
use super::handlers::error_response;

pub use qgate_web::REQUEST_HEADER;
pub const REQUEST_HEADER_VALUE: &str = "evidence";

pub(super) async fn protect_mutations(
    State(state): State<EvidenceApiState>,
    request: Request,
    next: Next,
) -> Response<Body> {
    match state.guard.check(request.method(), request.headers()) {
        Ok(()) => next.run(request).await,
        Err(rejection) => error_response(rejection.status, rejection.message),
    }
}

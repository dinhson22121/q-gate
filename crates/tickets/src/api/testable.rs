use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::{Deserialize, Serialize};

use super::handlers::error_response;
use crate::application::{PickTestable, TicketError};
use crate::domain::{TicketKey, TicketSummary};

type PickFactory = Arc<dyn Fn() -> Result<PickTestable, TicketError> + Send + Sync>;

/// Settings can change while the server runs, so the use case is rebuilt from the current settings per request.
#[derive(Clone)]
pub struct TestableApiState {
    pick: PickFactory,
}

impl TestableApiState {
    pub fn new(pick: impl Fn() -> Result<PickTestable, TicketError> + Send + Sync + 'static) -> Self {
        Self { pick: Arc::new(pick) }
    }

    fn build(&self) -> Result<PickTestable, TicketError> {
        (self.pick)()
    }
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
}

#[derive(Serialize)]
struct TicketList {
    tickets: Vec<TicketSummary>,
}

pub fn testable_router(state: TestableApiState) -> Router {
    Router::new()
        .route("/api/tickets/testable", get(list))
        .route("/api/tickets/{key}/plan", get(plan))
        .with_state(state)
}

async fn list(State(state): State<TestableApiState>, Query(query): Query<SearchQuery>) -> Response {
    let result = match state.build() {
        Ok(pick) => pick.list(&query.q).await.map(|tickets| TicketList { tickets }),
        Err(error) => Err(error),
    };
    answer(result)
}

async fn plan(State(state): State<TestableApiState>, Path(raw_key): Path<String>) -> Response {
    let key = match TicketKey::parse(&raw_key) {
        Ok(key) => key,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, &error.to_string(), None),
    };
    let result = match state.build() {
        Ok(pick) => pick.plan(&key).await,
        Err(error) => Err(error),
    };
    answer(result)
}

fn answer<T: Serialize>(result: Result<T, TicketError>) -> Response {
    match result {
        Ok(body) => Json(body).into_response(),
        Err(error) => error_response(status_of(&error), &error.to_string(), None),
    }
}

fn status_of(error: &TicketError) -> StatusCode {
    match error {
        TicketError::NotFound(_) => StatusCode::NOT_FOUND,
        TicketError::NotTestable(_) => StatusCode::BAD_REQUEST,
        TicketError::Unauthorized(_) => StatusCode::CONFLICT,
        TicketError::Unavailable(_) | TicketError::Config(_) => StatusCode::SERVICE_UNAVAILABLE,
        TicketError::Invalid(_) => StatusCode::BAD_GATEWAY,
    }
}

#[cfg(test)]
#[path = "testable_tests.rs"]
mod tests;

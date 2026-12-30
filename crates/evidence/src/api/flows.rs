use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse};
use serde::Deserialize;

use super::EvidenceApiState;
use super::handlers::{ApiError, ApiResult, blocking, parse_body};
use crate::application::{EvidenceError, FlowPlans};
use crate::domain::flow::Flow;
use crate::domain::run::{PartLabel, TicketKey};
use qgate_web::ui::{self, Nav};

const FLOWS_HTML: &str = include_str!("assets/flows.html");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TicketQuery {
    ticket: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TicketBody {
    ticket: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DraftBody {
    flow: Flow,
    seen: Flow,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApproveBody {
    seen: Flow,
}

pub(super) async fn page(State(state): State<EvidenceApiState>) -> Html<String> {
    Html(state.guard.token().inject(&ui::render(FLOWS_HTML, Nav::Evidence)))
}

fn plans(state: &EvidenceApiState) -> Result<Arc<FlowPlans>, ApiError> {
    state.flows.clone().ok_or_else(|| ApiError::unavailable("flow generation is not configured"))
}

fn ticket_key(raw: &str) -> Result<TicketKey, EvidenceError> {
    Ok(TicketKey::parse(raw)?)
}

fn part_label(raw: &str) -> Result<PartLabel, EvidenceError> {
    Ok(PartLabel::parse(raw)?)
}

pub(super) async fn list(State(state): State<EvidenceApiState>, Query(query): Query<TicketQuery>) -> ApiResult {
    let flows = plans(&state)?;
    let ticket = ticket_key(&query.ticket)?;
    let parts = flows.list(&ticket).await?;
    Ok(Json(parts).into_response())
}

pub(super) async fn generate(State(state): State<EvidenceApiState>, body: Bytes) -> ApiResult {
    let body: TicketBody = parse_body(&body)?;
    let flows = plans(&state)?;
    let ticket = ticket_key(&body.ticket)?;
    let report = flows.generate(&ticket).await?;
    Ok(Json(report).into_response())
}

pub(super) async fn update(
    State(state): State<EvidenceApiState>,
    Path((ticket, part)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult {
    let body: DraftBody = parse_body(&body)?;
    let flows = plans(&state)?;
    let (ticket, part) = (ticket_key(&ticket)?, part_label(&part)?);
    let plan = blocking(move || flows.update_draft(&ticket, &part, &body.seen, body.flow)).await?;
    Ok(Json(plan).into_response())
}

pub(super) async fn approve(
    State(state): State<EvidenceApiState>,
    Path((ticket, part)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult {
    let body: ApproveBody = parse_body(&body)?;
    let flows = plans(&state)?;
    let (ticket, part) = (ticket_key(&ticket)?, part_label(&part)?);
    let plan = flows.approve(&ticket, &part, &body.seen).await?;
    Ok((StatusCode::OK, Json(plan)).into_response())
}

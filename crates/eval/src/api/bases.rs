use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::EvalApiState;
use super::handlers::ApiError;
use crate::application::{BaseRefreshSettings, BaseView, BuildSummary};
use crate::domain::eval_base::{SectionState, case_id};

const BUILD_HINT: &str = "body must be {} or {\"rebuild\": boolean}";

pub(super) async fn protect_mutations(
    State(state): State<EvalApiState>,
    request: Request,
    next: Next,
) -> Response<Body> {
    match state.guard.check(request.method(), request.headers()) {
        Ok(()) => next.run(request).await,
        Err(rejection) => (rejection.status, Json(json!({ "error": rejection.message }))).into_response(),
    }
}

#[derive(Serialize)]
pub(super) struct SectionItem {
    case_id: String,
    title: String,
    state: SectionState,
    files: usize,
}

#[derive(Serialize)]
pub(super) struct SummaryItem {
    built: usize,
    unchanged: usize,
    without_criteria: usize,
    kept_edited: usize,
    removed: usize,
    cost_usd: f64,
}

impl From<BuildSummary> for SummaryItem {
    fn from(summary: BuildSummary) -> Self {
        Self {
            built: summary.built.len(),
            unchanged: summary.unchanged,
            without_criteria: summary.without_criteria.len(),
            kept_edited: summary.kept_edited.len(),
            removed: summary.removed.len(),
            cost_usd: summary.cost_usd,
        }
    }
}

#[derive(Serialize)]
pub(super) struct BaseBody {
    repo: String,
    building: bool,
    message: Option<String>,
    last_error: Option<String>,
    last_summary: Option<SummaryItem>,
    checkpoint: Option<String>,
    checkpoint_lost: bool,
    sections: Vec<SectionItem>,
    unassigned: usize,
    source_files: Option<usize>,
    new_files: usize,
    pending: usize,
    auto_build: bool,
    refresh_days: u32,
}

fn body(repo: String, view: BaseView, settings: BaseRefreshSettings) -> BaseBody {
    let (plan, state) = (view.plan, view.state);
    let (checkpoint, sections, unassigned) = match view.base {
        Some(base) => {
            let sections = base.sections.iter().map(|section| SectionItem {
                case_id: case_id(&base.repo_name, &section.id),
                title: section.title.clone(),
                state: section.state,
                files: section.files.len(),
            });
            (Some(base.commit.clone()), sections.collect(), base.unassigned.len())
        }
        None => (None, Vec::new(), 0),
    };
    BaseBody {
        repo,
        building: state.building,
        message: state.message,
        last_error: state.last_error,
        last_summary: state.last_summary.map(SummaryItem::from),
        checkpoint,
        checkpoint_lost: plan.as_ref().is_some_and(|plan| plan.checkpoint_lost),
        sections,
        unassigned,
        source_files: plan.as_ref().map(|plan| plan.source_files),
        new_files: plan.as_ref().map_or(0, |plan| plan.new_files.len()),
        pending: plan.as_ref().map_or(0, |plan| plan.pending.len()),
        auto_build: settings.enabled,
        refresh_days: settings.refresh_days,
    }
}

pub(super) async fn list(State(state): State<EvalApiState>) -> Result<Response, ApiError> {
    let names: Vec<String> = state.bases.repos().await?.into_iter().map(|repo| repo.name).collect();
    Ok(Json(json!({ "repos": names })).into_response())
}

pub(super) async fn show(
    State(state): State<EvalApiState>,
    Path(repo): Path<String>,
) -> Result<Json<BaseBody>, ApiError> {
    let settings = state.base_config.current();
    let view = state.bases.view(&repo, settings.max_sections).await?;
    Ok(Json(body(repo, view, settings)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildBody {
    #[serde(default)]
    rebuild: bool,
}

pub(super) async fn build(
    State(state): State<EvalApiState>,
    Path(repo): Path<String>,
    request: Bytes,
) -> Result<Response, ApiError> {
    let BuildBody { rebuild } =
        serde_json::from_slice(&request).map_err(|_| ApiError::BadRequest(BUILD_HINT.into()))?;
    state.bases.start(&repo, state.base_config.current().max_sections, rebuild).await?;
    Ok((StatusCode::ACCEPTED, Json(json!({ "repo": repo, "building": true }))).into_response())
}

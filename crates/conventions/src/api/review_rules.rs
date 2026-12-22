use std::sync::LazyLock;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, Uri};
use axum::response::{Html, IntoResponse, Redirect};
use serde::Deserialize;
use serde_json::{Value, json};

use super::RulebookApiState;
use super::handlers::{ApiError, ApiResult, RepoQuery, parse_team_rule, to_json};
use crate::application::RepositoryRules;
use crate::domain::rulebook::RuleRef;
use qgate_web::ui::{self, Nav};

const SCRIPTS_SLOT: &str = "/*qgate:scripts*/";
static REVIEW_RULES_HTML: LazyLock<String> = LazyLock::new(|| {
    let scripts = concat!(
        include_str!("assets/review_rules_assistant.js"),
        include_str!("assets/review_rules_gate.js"),
        include_str!("assets/review_rules_testing.js"),
    );
    include_str!("assets/review_rules.html").replacen(SCRIPTS_SLOT, scripts, 1)
});
const ENABLED_HINT: &str = "body must be {\"enabled\": boolean}";
const MAKE_GLOBAL_HINT: &str = "body must be {\"title\": string}";

pub(super) async fn page(State(state): State<RulebookApiState>) -> Html<String> {
    Html(state.guard.token().inject(&ui::render(&REVIEW_RULES_HTML, Nav::ReviewRules)))
}

fn moved(uri: &Uri, part: &str) -> Redirect {
    let query = uri.query().map(|query| format!("?{query}")).unwrap_or_default();
    Redirect::temporary(&format!("/rules{query}{part}"))
}

pub(super) async fn moved_rulebook(uri: Uri) -> Redirect {
    moved(&uri, "#rules-panel")
}

pub(super) async fn moved_policy(uri: Uri) -> Redirect {
    moved(&uri, "#assistant")
}

pub(super) async fn moved_eval(uri: Uri) -> Redirect {
    moved(&uri, "#testing")
}

pub(super) async fn global(State(state): State<RulebookApiState>) -> ApiResult {
    Ok(Json(to_json(&state.service.global_rules().await?)?).into_response())
}

pub(super) async fn save_global(State(state): State<RulebookApiState>, body: Bytes) -> ApiResult {
    let rule = parse_team_rule(&body)?;
    Ok(Json(to_json(&state.service.save_global_rules(vec![rule]).await?)?).into_response())
}

pub(super) async fn remove_global(State(state): State<RulebookApiState>, Path(id): Path<String>) -> ApiResult {
    Ok(Json(to_json(&state.service.remove_global_rule(&id).await?)?).into_response())
}

fn repository_view(state: &RulebookApiState, repo: &str, rules: &RepositoryRules) -> Result<Value, ApiError> {
    let global = rules
        .global
        .rules
        .iter()
        .map(|rule| Ok(json!({ "rule": to_json(rule)?, "enabled": !rules.turned_off.contains(&rule.id) })))
        .collect::<Result<Vec<Value>, ApiError>>()?;
    let build = state.service.build_state(repo);
    Ok(json!({
        "repo": repo,
        "rulebook": to_json(&rules.rulebook)?,
        "global": global,
        "building": build.building,
        "last_error": build.last_error,
    }))
}

pub(super) async fn repository(State(state): State<RulebookApiState>, Query(query): Query<RepoQuery>) -> ApiResult {
    let repo = query.required()?;
    let rules = state.service.repository_rules(&repo).await?;
    Ok(Json(repository_view(&state, &repo, &rules)?).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnabledBody {
    enabled: bool,
}

pub(super) async fn set_enabled(
    State(state): State<RulebookApiState>,
    Path((repo, id)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult {
    let parsed: EnabledBody =
        serde_json::from_slice(&body).map_err(|_| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, ENABLED_HINT))?;
    state.service.set_global_rule_enabled(&repo, &id, parsed.enabled).await?;
    let rules = state.service.repository_rules(&repo).await?;
    Ok(Json(repository_view(&state, &repo, &rules)?).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MakeGlobalBody {
    title: String,
}

pub(super) async fn make_global(
    State(state): State<RulebookApiState>,
    Path((repo, id)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult {
    let MakeGlobalBody { title } =
        serde_json::from_slice(&body).map_err(|_| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, MAKE_GLOBAL_HINT))?;
    let rules = state.service.make_rule_global(&repo, RuleRef { id, title }).await?;
    Ok(Json(repository_view(&state, &repo, &rules)?).into_response())
}

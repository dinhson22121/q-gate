use std::net::SocketAddr;
use std::sync::Arc;

use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::*;
use crate::application::fakes::FakeSearch;
use crate::domain::{Ticket, TicketSummary};

fn key(raw: &str) -> TicketKey {
    TicketKey::parse(raw).unwrap()
}

fn summary(raw: &str, issue_type: &str, done: bool) -> TicketSummary {
    TicketSummary {
        key: key(raw),
        title: format!("{raw} title"),
        issue_type: issue_type.into(),
        status: Some("To Do".into()),
        done,
    }
}

fn ticket(raw: &str, issue_type: &str) -> Ticket {
    let mut ticket = Ticket::new(key(raw), format!("{raw} title"));
    ticket.issue_type = Some(issue_type.into());
    ticket.criteria = vec![format!("{raw} criterion")];
    ticket
}

fn state_over(search: FakeSearch, projects: &[&str]) -> TestableApiState {
    let search = Arc::new(search);
    let projects: Vec<String> = projects.iter().map(|p| p.to_string()).collect();
    TestableApiState::new(move || Ok(PickTestable::new(search.clone(), projects.clone())))
}

async fn base_url(state: TestableApiState) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, testable_router(state)).await.unwrap() });
    format!("http://{addr}")
}

async fn get(state: TestableApiState, path: &str) -> (StatusCode, Value) {
    let url = format!("{}{path}", base_url(state).await);
    let response = reqwest::get(url).await.unwrap();
    let status = response.status();
    (status, response.json().await.unwrap())
}

#[tokio::test]
async fn list_returns_only_stories_and_bugs_as_json() {
    let fake = FakeSearch::new(
        vec![summary("ABC-1", "Story", false), summary("ABC-2", "Task", false), summary("ABC-3", "Bug", true)],
        vec![],
    );
    let (status, body) = get(state_over(fake, &[]), "/api/tickets/testable?q=login").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"tickets": [
            {"key": "ABC-1", "title": "ABC-1 title", "issue_type": "Story", "status": "To Do", "done": false},
            {"key": "ABC-3", "title": "ABC-3 title", "issue_type": "Bug", "status": "To Do", "done": true}
        ]})
    );
}

#[tokio::test]
async fn list_without_a_query_string_is_allowed() {
    let (status, body) = get(state_over(FakeSearch::new(vec![], vec![]), &[]), "/api/tickets/testable").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"tickets": []}));
}

#[tokio::test]
async fn plan_returns_the_target_and_its_subtasks() {
    let fake = FakeSearch::new(vec![], vec![summary("ABC-11", "Sub-task", false)])
        .with_ticket("ABC-1", Ok(ticket("ABC-1", "Story")))
        .with_ticket("ABC-11", Ok(ticket("ABC-11", "Sub-task")));
    let (status, body) = get(state_over(fake, &["ABC"]), "/api/tickets/abc-1/plan").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["target"]["key"], "ABC-1");
    assert_eq!(body["target"]["kind"], "story");
    assert_eq!(body["target"]["criteria"], json!(["ABC-1 criterion"]));
    assert_eq!(body["subtasks"][0]["key"], "ABC-11");
    assert_eq!(body["subtasks"][0]["criteria"], json!(["ABC-11 criterion"]));
    assert!(body["subtasks"][0]["error"].is_null());
}

#[tokio::test]
async fn plan_with_a_failing_subtask_still_succeeds_with_an_error_field() {
    let fake = FakeSearch::new(vec![], vec![summary("ABC-11", "Sub-task", false)])
        .with_ticket("ABC-1", Ok(ticket("ABC-1", "Bug")))
        .with_ticket("ABC-11", Err(TicketError::Unavailable("timeout".into())));
    let (status, body) = get(state_over(fake, &[]), "/api/tickets/ABC-1/plan").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["subtasks"][0]["error"].as_str().is_some_and(|e| e.contains("timeout")));
}

#[tokio::test]
async fn invalid_key_is_a_bad_request() {
    let (status, body) = get(state_over(FakeSearch::new(vec![], vec![]), &[]), "/api/tickets/not-a-key/plan").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().is_some_and(|e| e.contains("invalid ticket key")));
    assert!(body["field"].is_null());
}

#[tokio::test]
async fn a_task_is_not_testable_and_a_bad_request() {
    let fake = FakeSearch::new(vec![], vec![]).with_ticket("ABC-5", Ok(ticket("ABC-5", "Task")));
    let (status, body) = get(state_over(fake, &[]), "/api/tickets/ABC-5/plan").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "ABC-5 is a Task; pick a Story or a Bug");
}

#[tokio::test]
async fn foreign_project_and_missing_ticket_are_not_found() {
    let fake = FakeSearch::new(vec![], vec![]).with_ticket("OPS-1", Ok(ticket("OPS-1", "Story")));
    let (foreign, _) = get(state_over(fake, &["ABC"]), "/api/tickets/OPS-1/plan").await;
    assert_eq!(foreign, StatusCode::NOT_FOUND);
    let (missing, _) = get(state_over(FakeSearch::new(vec![], vec![]), &[]), "/api/tickets/ABC-9/plan").await;
    assert_eq!(missing, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn tracker_errors_map_to_their_status_codes() {
    let cases = [
        (TicketError::Unauthorized("reconnect Jira in Settings".into()), StatusCode::CONFLICT),
        (TicketError::Unavailable("down".into()), StatusCode::SERVICE_UNAVAILABLE),
        (TicketError::Invalid("bad reply".into()), StatusCode::BAD_GATEWAY),
    ];
    for (error, expected) in cases {
        let fake = FakeSearch { listed: Err(error.clone()), ..FakeSearch::new(vec![], vec![]) };
        let (status, body) = get(state_over(fake, &[]), "/api/tickets/testable").await;
        assert_eq!(status, expected, "{error}");
        assert_eq!(body["error"], error.to_string());
    }
}

#[tokio::test]
async fn unauthorized_subtask_fails_the_plan_with_a_conflict() {
    let fake = FakeSearch::new(vec![], vec![summary("ABC-11", "Sub-task", false)])
        .with_ticket("ABC-1", Ok(ticket("ABC-1", "Story")))
        .with_ticket("ABC-11", Err(TicketError::Unauthorized("reconnect".into())));
    let (status, _) = get(state_over(fake, &[]), "/api/tickets/ABC-1/plan").await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn disabled_or_unconnected_jira_is_service_unavailable() {
    let state = TestableApiState::new(|| Err(TicketError::Config("Jira is turned off in Settings".into())));
    let (status, body) = get(state.clone(), "/api/tickets/testable").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body["error"].as_str().is_some_and(|e| e.contains("turned off")));
    let (plan_status, _) = get(state, "/api/tickets/ABC-1/plan").await;
    assert_eq!(plan_status, StatusCode::SERVICE_UNAVAILABLE);
}

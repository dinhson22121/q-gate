use std::sync::Arc;

use super::*;
use crate::application::fakes::FakeSearch;
use crate::domain::Ticket;

fn key(raw: &str) -> TicketKey {
    TicketKey::parse(raw).unwrap()
}

fn summary(raw: &str, issue_type: &str) -> TicketSummary {
    TicketSummary {
        key: key(raw),
        title: format!("{raw} title"),
        issue_type: issue_type.into(),
        status: Some("To Do".into()),
        done: false,
    }
}

fn ticket(raw: &str, issue_type: &str) -> Ticket {
    let mut ticket = Ticket::new(key(raw), format!("{raw} title"));
    ticket.issue_type = Some(issue_type.into());
    ticket.criteria = vec![format!("{raw} criterion")];
    ticket.description = "details".into();
    ticket
}

fn picker(fake: FakeSearch, projects: &[&str]) -> (PickTestable, Arc<FakeSearch>) {
    let search = Arc::new(fake);
    let picker = PickTestable::new(search.clone(), projects.iter().map(|p| p.to_string()).collect());
    (picker, search)
}

#[tokio::test]
async fn list_drops_results_that_are_not_stories_or_bugs() {
    let fake = FakeSearch::new(
        vec![
            summary("ABC-1", "Story"),
            summary("ABC-2", "Task"),
            summary("ABC-3", "Bug"),
            summary("ABC-4", "Sub-task"),
        ],
        vec![],
    );
    let (picker, _) = picker(fake, &[]);
    let listed = picker.list("login").await.unwrap();
    let keys: Vec<&str> = listed.iter().map(|t| t.key.as_str()).collect();
    assert_eq!(keys, vec!["ABC-1", "ABC-3"]);
}

#[tokio::test]
async fn list_asks_for_at_most_fifty_results_in_the_configured_projects() {
    let (picker, search) = picker(FakeSearch::new(vec![], vec![]), &["abc"]);
    picker.list("").await.unwrap();
    let requested = search.requested.lock().unwrap().clone();
    assert_eq!(requested.len(), 1);
    assert!(requested[0].0.contains("project in (\"ABC\")"), "{}", requested[0].0);
    assert_eq!(requested[0].1, 50);
}

#[tokio::test]
async fn list_reports_config_error_when_no_configured_project_is_valid() {
    let (picker, search) = picker(FakeSearch::new(vec![], vec![]), &["1x"]);
    let error = picker.list("login").await.unwrap_err();
    assert!(matches!(error, TicketError::Config(_)), "{error:?}");
    assert!(search.requested.lock().unwrap().is_empty());
}

#[tokio::test]
async fn list_propagates_unauthorized() {
    let fake = FakeSearch { listed: Err(TicketError::Unauthorized("no".into())), ..FakeSearch::new(vec![], vec![]) };
    let (picker, _) = picker(fake, &[]);
    assert!(matches!(picker.list("").await, Err(TicketError::Unauthorized(_))));
}

#[tokio::test]
async fn plan_for_a_story_keeps_jiras_subtask_order_and_loads_criteria() {
    let fake = FakeSearch::new(vec![], vec![summary("ABC-11", "Sub-task"), summary("ABC-10", "Sub-task")])
        .with_ticket("ABC-1", Ok(ticket("ABC-1", "Story")))
        .with_ticket("ABC-11", Ok(ticket("ABC-11", "Sub-task")))
        .with_ticket("ABC-10", Ok(ticket("ABC-10", "Sub-task")));
    let (picker, _) = picker(fake, &["ABC"]);
    let plan = picker.plan(&key("abc-1")).await.unwrap();
    assert_eq!(plan.target.kind, TestableKind::Story);
    assert_eq!(plan.target.criteria, vec!["ABC-1 criterion"]);
    let keys: Vec<&str> = plan.subtasks.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(keys, vec!["ABC-11", "ABC-10"]);
    assert_eq!(plan.subtasks[0].criteria, vec!["ABC-11 criterion"]);
    assert!(plan.subtasks.iter().all(|s| s.error.is_none()));
}

#[tokio::test]
async fn plan_for_a_bug_carries_its_subtasks() {
    let fake = FakeSearch::new(vec![], vec![summary("ABC-21", "Sub-task")])
        .with_ticket("ABC-2", Ok(ticket("ABC-2", "Bug")))
        .with_ticket("ABC-21", Ok(ticket("ABC-21", "Sub-task")));
    let (picker, _) = picker(fake, &[]);
    let plan = picker.plan(&key("ABC-2")).await.unwrap();
    assert_eq!(plan.target.kind, TestableKind::Bug);
    assert_eq!(plan.subtasks.len(), 1);
}

#[tokio::test]
async fn a_subtask_that_cannot_be_loaded_stays_in_the_plan_with_an_error() {
    let fake = FakeSearch::new(vec![], vec![summary("ABC-11", "Sub-task"), summary("ABC-12", "Sub-task")])
        .with_ticket("ABC-1", Ok(ticket("ABC-1", "Story")))
        .with_ticket("ABC-11", Err(TicketError::Unavailable("boom".into())))
        .with_ticket("ABC-12", Ok(ticket("ABC-12", "Sub-task")));
    let (picker, _) = picker(fake, &[]);
    let plan = picker.plan(&key("ABC-1")).await.unwrap();
    let failing = &plan.subtasks[0];
    assert_eq!(failing.key.as_str(), "ABC-11");
    assert_eq!(failing.title, "ABC-11 title");
    assert!(failing.criteria.is_empty());
    assert!(failing.error.as_deref().is_some_and(|e| e.contains("boom")));
    assert_eq!(plan.subtasks[1].criteria, vec!["ABC-12 criterion"]);
}

#[tokio::test]
async fn unauthorized_subtask_fails_the_whole_plan() {
    let fake = FakeSearch::new(vec![], vec![summary("ABC-11", "Sub-task")])
        .with_ticket("ABC-1", Ok(ticket("ABC-1", "Story")))
        .with_ticket("ABC-11", Err(TicketError::Unauthorized("reconnect".into())));
    let (picker, _) = picker(fake, &[]);
    assert!(matches!(picker.plan(&key("ABC-1")).await, Err(TicketError::Unauthorized(_))));
}

#[tokio::test]
async fn plan_refuses_a_task_with_a_clear_message() {
    let fake = FakeSearch::new(vec![], vec![]).with_ticket("ABC-5", Ok(ticket("ABC-5", "Task")));
    let (picker, _) = picker(fake, &[]);
    let error = picker.plan(&key("ABC-5")).await.unwrap_err();
    assert_eq!(error, TicketError::NotTestable("ABC-5 is a Task; pick a Story or a Bug".into()));
}

#[tokio::test]
async fn plan_refuses_an_issue_without_a_type() {
    let mut untyped = ticket("ABC-6", "Story");
    untyped.issue_type = None;
    let fake = FakeSearch::new(vec![], vec![]).with_ticket("ABC-6", Ok(untyped));
    let (picker, _) = picker(fake, &[]);
    assert!(
        matches!(picker.plan(&key("ABC-6")).await, Err(TicketError::NotTestable(m)) if m.contains("no issue type"))
    );
}

#[tokio::test]
async fn plan_refuses_a_foreign_project_without_calling_jira() {
    let fake = FakeSearch::new(vec![], vec![]).with_ticket("OPS-1", Ok(ticket("OPS-1", "Story")));
    let (picker, search) = picker(fake, &["ABC"]);
    assert_eq!(picker.plan(&key("OPS-1")).await, Err(TicketError::NotFound("OPS-1".into())));
    assert!(search.requested.lock().unwrap().is_empty());
}

#[tokio::test]
async fn plan_accepts_any_project_when_none_is_configured() {
    let fake = FakeSearch::new(vec![], vec![]).with_ticket("OPS-1", Ok(ticket("OPS-1", "Story")));
    let (picker, _) = picker(fake, &[]);
    assert!(picker.plan(&key("OPS-1")).await.is_ok());
}

#[tokio::test]
async fn plan_propagates_a_missing_ticket_as_not_found() {
    let (picker, _) = picker(FakeSearch::new(vec![], vec![]), &[]);
    assert_eq!(picker.plan(&key("ABC-9")).await, Err(TicketError::NotFound("ABC-9".into())));
}

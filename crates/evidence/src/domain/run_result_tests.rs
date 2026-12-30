use serde_json::json;

use super::*;
use crate::domain::flow_event::StepResult;
use crate::domain::flow_fixtures::valid_flow;

fn step(id: &str, outcome: FlowOutcome, message: Option<&str>, duration_ms: u64) -> StepResult {
    StepResult {
        id: id.into(),
        outcome,
        message: message.map(str::to_string),
        duration_ms,
        evidence: vec![format!("{id}.json")],
    }
}

fn flow_result(outcome: FlowOutcome, steps: Vec<StepResult>, not_run: &[&str], timed_out: bool) -> FlowRunResult {
    FlowRunResult {
        outcome,
        steps,
        video: None,
        trace: None,
        not_run: not_run.iter().map(|id| id.to_string()).collect(),
        exit_code: Some(0),
        timed_out,
        error: None,
    }
}

#[test]
fn passed_run_keeps_flow_titles_and_step_details() {
    let flow = valid_flow();
    let result = flow_result(FlowOutcome::Passed, vec![step("open_shop", FlowOutcome::Passed, None, 42)], &[], false);

    let built = build_run_result(&flow, &result);

    assert_eq!(built.title, "Buy one and confirm the stock drop");
    assert_eq!(built.outcome, FlowOutcome::Passed);
    assert!(!built.timed_out);
    assert_eq!(built.steps.len(), 1);
    assert_eq!(built.steps[0].id, "open_shop");
    assert_eq!(built.steps[0].title, "Open the shop");
    assert_eq!(built.steps[0].duration_ms, 42);
    assert_eq!(built.steps[0].evidence, vec!["open_shop.json"]);
    assert!(built.not_run.is_empty());
}

#[test]
fn failed_run_lists_steps_not_run_with_titles_and_timeout() {
    let flow = valid_flow();
    let steps = vec![
        step("open_shop", FlowOutcome::Passed, None, 10),
        step("order", FlowOutcome::Failed, Some("status 500"), 320),
    ];
    let result = flow_result(FlowOutcome::Failed, steps, &["order_status"], true);

    let built = build_run_result(&flow, &result);

    assert_eq!(built.outcome, FlowOutcome::Failed);
    assert!(built.timed_out);
    assert_eq!(built.steps[1].outcome, FlowOutcome::Failed);
    assert_eq!(built.steps[1].message.as_deref(), Some("status 500"));
    assert_eq!(built.steps[1].title, "Create the order");
    assert_eq!(built.not_run, vec![NotRunStep { id: "order_status".into(), title: "Order accepted".into() }]);
}

#[test]
fn unknown_step_ids_fall_back_to_the_id_as_title() {
    let flow = valid_flow();
    let steps = vec![step("ghost", FlowOutcome::Blocked, Some("no such step"), 1)];
    let result = flow_result(FlowOutcome::Blocked, steps, &["ghost_next"], false);

    let built = build_run_result(&flow, &result);

    assert_eq!(built.steps[0].title, "ghost");
    assert_eq!(built.not_run, vec![NotRunStep { id: "ghost_next".into(), title: "ghost_next".into() }]);
}

#[test]
fn serializes_to_the_documented_shape() {
    let flow = valid_flow();
    let steps = vec![step("open_shop", FlowOutcome::Passed, None, 5)];
    let result = flow_result(FlowOutcome::Passed, steps, &["order"], false);

    let value = serde_json::to_value(build_run_result(&flow, &result)).unwrap();

    assert_eq!(
        value,
        json!({
            "title": "Buy one and confirm the stock drop",
            "outcome": "passed",
            "timed_out": false,
            "steps": [{
                "id": "open_shop",
                "title": "Open the shop",
                "outcome": "passed",
                "message": null,
                "duration_ms": 5,
                "evidence": ["open_shop.json"]
            }],
            "not_run": [{"id": "order", "title": "Create the order"}]
        })
    );
}

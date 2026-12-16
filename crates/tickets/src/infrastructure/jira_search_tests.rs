use serde_json::{Value, json};

use super::*;

fn issue(key: &str, issue_type: Value, status: Value) -> Value {
    json!({"id": "1", "key": key, "fields": {
        "summary": format!("{key} summary"), "status": status, "issuetype": issue_type
    }})
}

fn reply(issues: Value) -> String {
    json!({"data": {"isLast": false, "nextPageToken": "t", "issues": issues}}).to_string()
}

fn in_progress() -> Value {
    json!({"name": "In Progress", "statusCategory": {"name": "In Progress"}})
}

#[test]
fn maps_issues_from_the_wrapped_reply() {
    let text = reply(json!([
        issue("QES-56", json!({"name": "Story"}), in_progress()),
        issue("QES-57", json!({"name": "Bug"}), json!({"name": "Done", "statusCategory": {"name": "Done"}})),
    ]));
    let found = summaries_from_text(&text).unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].key.as_str(), "QES-56");
    assert_eq!(found[0].title, "QES-56 summary");
    assert_eq!(found[0].issue_type, "Story");
    assert_eq!(found[0].status.as_deref(), Some("In Progress"));
    assert!(!found[0].done);
    assert!(found[1].done);
}

#[test]
fn accepts_a_reply_without_the_outer_data_object() {
    let text = json!({"issues": [issue("QES-1", json!({"name": "Story"}), json!(null))]}).to_string();
    let found = summaries_from_text(&text).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].status, None);
}

#[test]
fn skips_entries_with_an_unusable_key_or_no_issue_type() {
    let text = reply(json!([
        issue("not a key", json!({"name": "Story"}), json!(null)),
        issue("QES-2", json!(null), json!(null)),
        issue("QES-3", json!({"name": "  "}), json!(null)),
        {"key": "QES-4"},
        issue("QES-5", json!({"name": "Task"}), json!(null)),
    ]));
    let keys: Vec<String> = summaries_from_text(&text).unwrap().iter().map(|t| t.key.to_string()).collect();
    assert_eq!(keys, vec!["QES-5"]);
}

#[test]
fn done_category_is_matched_case_insensitively_on_the_name() {
    let status = json!({"name": "Closed", "statusCategory": {"name": " done "}});
    let text = reply(json!([issue("QES-9", json!({"name": "Bug"}), status)]));
    assert!(summaries_from_text(&text).unwrap()[0].done);
}

#[test]
fn reply_without_issues_is_invalid() {
    assert!(matches!(summaries_from_text(&json!({"data": {}}).to_string()), Err(TicketError::Invalid(_))));
}

#[test]
fn reply_that_is_not_json_is_invalid() {
    assert!(matches!(summaries_from_text("plain text"), Err(TicketError::Invalid(_))));
}

use serde_json::Value;

use crate::application::TicketError;
use crate::domain::{TicketKey, TicketSummary};

const DONE_CATEGORY: &str = "done";

pub fn summaries_from_text(text: &str) -> Result<Vec<TicketSummary>, TicketError> {
    let payload: Value =
        serde_json::from_str(text.trim()).map_err(|_| TicketError::Invalid("search reply is not JSON".into()))?;
    let data = payload.get("data").filter(|v| v.is_object()).unwrap_or(&payload);
    let issues = data
        .get("issues")
        .and_then(Value::as_array)
        .ok_or_else(|| TicketError::Invalid("search reply has no issues array".into()))?;
    Ok(issues.iter().filter_map(summary_from_issue).collect())
}

fn summary_from_issue(issue: &Value) -> Option<TicketSummary> {
    let key = TicketKey::parse(issue.get("key")?.as_str()?).ok()?;
    let fields = issue.get("fields")?;
    let issue_type = non_empty(fields.pointer("/issuetype/name")?.as_str()?)?;
    Some(TicketSummary {
        key,
        title: fields.get("summary").and_then(Value::as_str).unwrap_or_default().trim().to_string(),
        issue_type,
        status: fields.pointer("/status/name").and_then(Value::as_str).map(str::to_string),
        done: fields.pointer("/status/statusCategory/name").and_then(Value::as_str).is_some_and(is_done_category),
    })
}

fn non_empty(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn is_done_category(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case(DONE_CATEGORY)
}

#[cfg(test)]
#[path = "jira_search_tests.rs"]
mod tests;

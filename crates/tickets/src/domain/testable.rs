use serde::{Deserialize, Serialize};

use super::ticket_key::{TicketKey, is_valid_project};

const MAX_TEXT_CHARS: usize = 100;
const LUCENE_SPECIALS: &[char] =
    &['+', '-', '&', '|', '!', '(', ')', '{', '}', '[', ']', '^', '~', '*', '?', ':', '/', '\\', '"'];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestableKind {
    Story,
    Bug,
}

impl TestableKind {
    pub fn from_issue_type(issue_type: &str) -> Option<Self> {
        match issue_type.trim().to_lowercase().as_str() {
            "story" | "user story" => Some(Self::Story),
            "bug" => Some(Self::Bug),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TicketSummary {
    pub key: TicketKey,
    pub title: String,
    pub issue_type: String,
    pub status: Option<String>,
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestTarget {
    pub key: TicketKey,
    pub title: String,
    pub kind: TestableKind,
    pub url: Option<String>,
    pub status: Option<String>,
    pub description: String,
    pub criteria: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedSubtask {
    pub key: TicketKey,
    pub title: String,
    pub status: Option<String>,
    pub description: String,
    pub criteria: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestPlan {
    pub target: TestTarget,
    pub subtasks: Vec<PlannedSubtask>,
}

/// Returns `None` when projects are configured but none of them is a valid project key.
pub fn testable_query(projects: &[String], text: &str) -> Option<String> {
    let mut clauses = vec!["issuetype in (Story, Bug)".to_string()];
    if !projects.is_empty() {
        clauses.push(project_clause(projects)?);
    }
    clauses.extend(text_condition(text));
    Some(format!("{} ORDER BY updated DESC", clauses.join(" AND ")))
}

pub fn subtasks_query(parent: &TicketKey) -> String {
    format!("parent = \"{parent}\" ORDER BY rank ASC")
}

fn project_clause(projects: &[String]) -> Option<String> {
    let valid: Vec<String> = projects
        .iter()
        .map(|project| project.trim().to_ascii_uppercase())
        .filter(|project| is_valid_project(project))
        .map(|project| format!("\"{project}\""))
        .collect();
    (!valid.is_empty()).then(|| format!("project in ({})", valid.join(",")))
}

fn text_condition(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(key) = TicketKey::parse(text) {
        return Some(format!("key = \"{key}\""));
    }
    search_phrase(text).map(|phrase| format!("summary ~ \"{phrase}*\""))
}

fn search_phrase(text: &str) -> Option<String> {
    let cleaned: String =
        text.chars().map(|c| if c.is_control() || LUCENE_SPECIALS.contains(&c) { ' ' } else { c }).collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    // Jira rejects upper-case AND, OR and NOT as misplaced operators; the search itself ignores case.
    let capped: String = collapsed.to_lowercase().chars().take(MAX_TEXT_CHARS).collect();
    let phrase = capped.trim_end();
    (!phrase.is_empty()).then(|| escape_jql_string(phrase))
}

fn escape_jql_string(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
#[path = "testable_tests.rs"]
mod tests;

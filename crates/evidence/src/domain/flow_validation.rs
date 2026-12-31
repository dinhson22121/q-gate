use std::collections::BTreeSet;

use super::flow::{Action, Check, Flow, Step};
use super::flow_actions::check_action;

const TITLE_MAX_CHARS: usize = 200;
const STEP_ID_MAX_CHARS: usize = 40;
const MAX_STEPS: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowProblem {
    pub step: Option<String>,
    pub message: String,
}

#[derive(Default)]
pub(super) struct Earlier {
    pub(super) step_ids: BTreeSet<String>,
    pub(super) api_calls: BTreeSet<String>,
    pub(super) remembered: BTreeSet<String>,
    pub(super) page_open: bool,
    pub(super) page_seen: bool,
}

impl Earlier {
    fn absorb(&mut self, step: &Step) {
        self.step_ids.insert(step.id.clone());
        match &step.action {
            Action::ApiCall { .. } => {
                self.api_calls.insert(step.id.clone());
            }
            Action::OpenPage { .. } => {
                self.page_open = true;
                self.page_seen = false;
            }
            Action::Click { .. } => self.page_seen = false,
            Action::Check { check: Check::TextVisible { .. } } => self.page_seen = true,
            Action::Remember { name, .. } => {
                self.remembered.insert(name.clone());
            }
            _ => {}
        }
    }
}

pub fn validate(flow: &Flow) -> Result<(), Vec<FlowProblem>> {
    let mut problems = Vec::new();
    check_length(&mut problems, None, "title", &flow.title, TITLE_MAX_CHARS);
    super::flow_actions::reject_placeholders(&mut problems, None, "title", &flow.title);
    check_step_count(flow.steps.len(), &mut problems);
    check_steps(&flow.steps, &mut problems);
    check_last_step(&flow.steps, &mut problems);
    if problems.is_empty() { Ok(()) } else { Err(problems) }
}

pub(super) fn flag(problems: &mut Vec<FlowProblem>, step: Option<&str>, message: impl Into<String>) {
    problems.push(FlowProblem { step: step.map(str::to_owned), message: message.into() });
}

fn check_length(problems: &mut Vec<FlowProblem>, step: Option<&str>, label: &str, value: &str, max: usize) {
    let length = value.trim().chars().count();
    if length == 0 || length > max {
        flag(problems, step, format!("{label} must be 1-{max} characters"));
    }
}

fn check_step_count(count: usize, problems: &mut Vec<FlowProblem>) {
    if !(1..=MAX_STEPS).contains(&count) {
        flag(problems, None, format!("flow must have 1-{MAX_STEPS} steps"));
    }
}

fn check_steps(steps: &[Step], problems: &mut Vec<FlowProblem>) {
    let mut earlier = Earlier::default();
    for step in steps {
        check_step_header(step, &earlier, problems);
        check_action(&step.id, &step.action, &earlier, problems);
        earlier.absorb(step);
    }
}

fn check_step_header(step: &Step, earlier: &Earlier, problems: &mut Vec<FlowProblem>) {
    let id = step.id.as_str();
    let is_valid_id = !id.is_empty() && id.chars().count() <= STEP_ID_MAX_CHARS && id.chars().all(is_id_char);
    if !is_valid_id {
        flag(problems, Some(id), format!("id must be 1-{STEP_ID_MAX_CHARS} characters of a-z, 0-9, '_' or '-'"));
    } else if earlier.step_ids.contains(id) {
        flag(problems, Some(id), "id is already used by an earlier step");
    }
    check_length(problems, Some(id), "title", &step.title, TITLE_MAX_CHARS);
}

fn check_last_step(steps: &[Step], problems: &mut Vec<FlowProblem>) {
    let Some(last) = steps.last() else { return };
    if !matches!(last.action, Action::Check { .. } | Action::WaitUntil { .. }) {
        flag(problems, Some(last.id.as_str()), "the last step must be a check or wait_until");
    }
}

fn is_id_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'
}

#[cfg(test)]
#[path = "flow_validation_tests.rs"]
mod tests;

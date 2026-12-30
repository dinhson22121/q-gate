use serde::Serialize;

use super::flow::Flow;
use super::flow_event::{FlowOutcome, FlowRunResult};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunResult {
    pub title: String,
    pub outcome: FlowOutcome,
    pub timed_out: bool,
    pub steps: Vec<ResultStep>,
    pub not_run: Vec<NotRunStep>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResultStep {
    pub id: String,
    pub title: String,
    pub outcome: FlowOutcome,
    pub message: Option<String>,
    pub duration_ms: u64,
    pub evidence: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NotRunStep {
    pub id: String,
    pub title: String,
}

pub fn build_run_result(flow: &Flow, result: &FlowRunResult) -> RunResult {
    RunResult {
        title: flow.title.clone(),
        outcome: result.outcome,
        timed_out: result.timed_out,
        steps: result
            .steps
            .iter()
            .map(|step| ResultStep {
                id: step.id.clone(),
                title: title_of(flow, &step.id),
                outcome: step.outcome,
                message: step.message.clone(),
                duration_ms: step.duration_ms,
                evidence: step.evidence.clone(),
            })
            .collect(),
        not_run: result.not_run.iter().map(|id| NotRunStep { id: id.clone(), title: title_of(flow, id) }).collect(),
    }
}

fn title_of(flow: &Flow, id: &str) -> String {
    flow.steps.iter().find(|step| step.id == id).map_or_else(|| id.to_string(), |step| step.title.clone())
}

#[cfg(test)]
#[path = "run_result_tests.rs"]
mod tests;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::auth::FlowSecrets;
use super::environment::Environment;
use super::flow::Flow;
use super::run::PartOutcome;

pub const DEFAULT_STEP_TIMEOUT_MS: u64 = 15_000;
pub const MAX_RUN_TIMEOUT_MS: u64 = 10 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowOutcome {
    Passed,
    Failed,
    Blocked,
}

pub type Outcome = FlowOutcome;

impl From<FlowOutcome> for PartOutcome {
    fn from(outcome: FlowOutcome) -> Self {
        match outcome {
            FlowOutcome::Passed => Self::Passed,
            FlowOutcome::Failed => Self::Failed,
            FlowOutcome::Blocked => Self::Blocked,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepResult {
    pub id: String,
    pub outcome: FlowOutcome,
    pub message: Option<String>,
    pub duration_ms: u64,
    #[serde(default)]
    pub evidence: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowRunResult {
    pub outcome: FlowOutcome,
    pub steps: Vec<StepResult>,
    pub video: Option<String>,
    pub trace: Option<String>,
    pub not_run: Vec<String>,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlowRunRequest {
    pub run_id: String,
    pub flow: Flow,
    pub environment: Environment,
    pub output_dir: PathBuf,
    pub step_timeout_ms: u64,
    pub secrets: Option<FlowSecrets>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum FlowEvent {
    StepStarted {
        id: String,
    },
    StepFinished {
        id: String,
        outcome: FlowOutcome,
        #[serde(default)]
        message: Option<String>,
        #[serde(default)]
        duration_ms: u64,
        #[serde(default)]
        evidence: Vec<String>,
    },
    FlowFinished {
        outcome: FlowOutcome,
        #[serde(default)]
        video: Option<String>,
        #[serde(default)]
        trace: Option<String>,
        #[serde(default)]
        not_run: Vec<String>,
    },
}

#[derive(Debug, Default)]
pub struct ParsedFlowOutput {
    pub steps: Vec<StepResult>,
    pub outcome: Option<FlowOutcome>,
    pub video: Option<String>,
    pub trace: Option<String>,
    pub not_run: Vec<String>,
    pub malformed_lines: Vec<String>,
}

pub fn parse_flow_events(stdout: &str) -> ParsedFlowOutput {
    let mut parsed = ParsedFlowOutput::default();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<FlowEvent>(trimmed) {
            Ok(FlowEvent::StepStarted { .. }) => {}
            Ok(FlowEvent::StepFinished { id, outcome, message, duration_ms, evidence }) => {
                parsed.steps.push(StepResult { id, outcome, message, duration_ms, evidence });
            }
            Ok(FlowEvent::FlowFinished { outcome, video, trace, not_run }) => {
                parsed.outcome = Some(outcome);
                parsed.video = video;
                parsed.trace = trace;
                parsed.not_run = not_run;
            }
            Err(_) => {
                parsed.malformed_lines.push(trimmed.to_string());
            }
        }
    }
    parsed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_step_and_flow_events_cleanly() {
        let stdout = concat!(
            "{\"event\":\"step_started\",\"id\":\"s1\"}\n",
            "{\"event\":\"step_finished\",\"id\":\"s1\",\"outcome\":\"passed\",\"message\":null,\"duration_ms\":42,\"evidence\":[\"01-s1.json\"]}\n",
            "{\"event\":\"flow_finished\",\"outcome\":\"passed\",\"video\":\"video.webm\",\"trace\":\"trace.zip\",\"not_run\":[]}\n"
        );
        let parsed = parse_flow_events(stdout);
        assert!(parsed.malformed_lines.is_empty());
        assert_eq!(parsed.outcome, Some(FlowOutcome::Passed));
        assert_eq!(parsed.steps.len(), 1);
        assert_eq!(parsed.steps[0].id, "s1");
        assert_eq!(parsed.steps[0].evidence, vec!["01-s1.json"]);
        assert_eq!(parsed.video.as_deref(), Some("video.webm"));
        assert_eq!(parsed.trace.as_deref(), Some("trace.zip"));
    }

    #[test]
    fn records_malformed_lines_and_missing_flow_finished() {
        let stdout = concat!("{\"event\":\"step_started\",\"id\":\"s1\"}\n", "{broken json\n");
        let parsed = parse_flow_events(stdout);
        assert_eq!(parsed.outcome, None);
        assert_eq!(parsed.malformed_lines, vec!["{broken json"]);
    }

    #[test]
    fn maps_flow_outcome_to_part_outcome() {
        assert_eq!(PartOutcome::from(FlowOutcome::Passed), PartOutcome::Passed);
        assert_eq!(PartOutcome::from(FlowOutcome::Failed), PartOutcome::Failed);
        assert_eq!(PartOutcome::from(FlowOutcome::Blocked), PartOutcome::Blocked);
    }
}

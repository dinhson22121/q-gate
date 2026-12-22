use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const MAX_PARTS: usize = 50;
const MAX_PROJECT_CHARS: usize = 32;
const MAX_NUMBER_DIGITS: usize = 10;
const E2E: &str = "E2E";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RunError {
    #[error("'{0}' is not a Jira key such as SHOP-12")]
    InvalidKey(String),
    #[error("a run needs between 1 and {MAX_PARTS} parts")]
    PartCount,
    #[error("part {0} appears twice")]
    DuplicatePart(String),
    #[error("the environment name is empty")]
    EmptyEnvironment,
    #[error("the run has no part {0}")]
    UnknownPart(usize),
    #[error("part {0} already has a result")]
    PartRecorded(String),
    #[error("the run has already finished")]
    Finished,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TicketKey(String);

impl TicketKey {
    pub fn parse(raw: &str) -> Result<Self, RunError> {
        let key = raw.trim();
        let invalid = || RunError::InvalidKey(key.to_string());
        let (project, number) = key.split_once('-').ok_or_else(invalid)?;
        let mut letters = project.chars();
        let project_ok = letters.next().is_some_and(|c| c.is_ascii_uppercase())
            && letters.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            && project.len() <= MAX_PROJECT_CHARS;
        let number_ok =
            !number.is_empty() && number.len() <= MAX_NUMBER_DIGITS && number.chars().all(|c| c.is_ascii_digit());
        if project_ok && number_ok { Ok(Self(key.to_string())) } else { Err(invalid()) }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TicketKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for TicketKey {
    type Error = RunError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<TicketKey> for String {
    fn from(key: TicketKey) -> Self {
        key.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum PartLabel {
    SubTask(TicketKey),
    E2e,
}

impl PartLabel {
    pub fn parse(raw: &str) -> Result<Self, RunError> {
        if raw.trim().eq_ignore_ascii_case(E2E) { Ok(Self::E2e) } else { TicketKey::parse(raw).map(Self::SubTask) }
    }

    pub fn dir_name(&self) -> &str {
        match self {
            Self::SubTask(key) => key.as_str(),
            Self::E2e => E2E,
        }
    }
}

impl TryFrom<String> for PartLabel {
    type Error = RunError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<PartLabel> for String {
    fn from(label: PartLabel) -> Self {
        label.dir_name().to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartOutcome {
    Passed,
    Failed,
    Blocked,
    NotRun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Passed,
    Failed,
    Blocked,
}

impl RunStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Self::Running, Self::Passed, Self::Failed, Self::Blocked].into_iter().find(|status| status.as_str() == value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunPart {
    pub label: PartLabel,
    pub outcome: Option<PartOutcome>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvidenceRun {
    id: i64,
    ticket: TicketKey,
    environment: String,
    folder: String,
    started_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
    status: RunStatus,
    parts: Vec<RunPart>,
}

pub struct RunRecord {
    pub id: i64,
    pub ticket: TicketKey,
    pub environment: String,
    pub folder: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub status: RunStatus,
    pub parts: Vec<RunPart>,
}

impl EvidenceRun {
    pub fn start(
        ticket: TicketKey,
        environment: &str,
        labels: Vec<PartLabel>,
        folder: String,
        started_at: DateTime<Utc>,
    ) -> Result<Self, RunError> {
        let environment = environment.trim();
        if environment.is_empty() {
            return Err(RunError::EmptyEnvironment);
        }
        if labels.is_empty() || labels.len() > MAX_PARTS {
            return Err(RunError::PartCount);
        }
        for (index, label) in labels.iter().enumerate() {
            if labels[..index].contains(label) {
                return Err(RunError::DuplicatePart(label.dir_name().to_string()));
            }
        }
        let parts = labels.into_iter().map(|label| RunPart { label, outcome: None }).collect();
        Ok(Self {
            id: 0,
            ticket,
            environment: environment.to_string(),
            folder,
            started_at,
            finished_at: None,
            status: RunStatus::Running,
            parts,
        })
    }

    pub fn restore(record: RunRecord) -> Self {
        let RunRecord { id, ticket, environment, folder, started_at, finished_at, status, parts } = record;
        Self { id, ticket, environment, folder, started_at, finished_at, status, parts }
    }

    pub fn with_id(self, id: i64) -> Self {
        Self { id, ..self }
    }

    pub fn with_folder(self, folder: String) -> Self {
        Self { folder, ..self }
    }

    pub fn with_outcome(self, index: usize, outcome: PartOutcome) -> Result<Self, RunError> {
        if self.finished_at.is_some() {
            return Err(RunError::Finished);
        }
        let part = self.parts.get(index).ok_or(RunError::UnknownPart(index))?;
        if part.outcome.is_some() {
            return Err(RunError::PartRecorded(part.label.dir_name().to_string()));
        }
        let parts = self
            .parts
            .iter()
            .enumerate()
            .map(|(i, part)| if i == index { RunPart { outcome: Some(outcome), ..part.clone() } } else { part.clone() })
            .collect();
        Ok(Self { parts, ..self })
    }

    pub fn finish(self, finished_at: DateTime<Utc>) -> Result<Self, RunError> {
        if self.finished_at.is_some() {
            return Err(RunError::Finished);
        }
        let parts: Vec<RunPart> = self
            .parts
            .iter()
            .map(|part| RunPart { outcome: Some(part.outcome.unwrap_or(PartOutcome::NotRun)), ..part.clone() })
            .collect();
        let status = overall_status(&parts);
        Ok(Self { parts, status, finished_at: Some(finished_at), ..self })
    }

    pub fn should_continue(&self) -> bool {
        self.finished_at.is_none()
            && !self.parts.iter().any(|part| matches!(part.outcome, Some(PartOutcome::Failed | PartOutcome::Blocked)))
    }

    pub fn id(&self) -> i64 {
        self.id
    }

    pub fn ticket(&self) -> &TicketKey {
        &self.ticket
    }

    pub fn environment(&self) -> &str {
        &self.environment
    }

    pub fn folder(&self) -> &str {
        &self.folder
    }

    pub fn started_at(&self) -> DateTime<Utc> {
        self.started_at
    }

    pub fn finished_at(&self) -> Option<DateTime<Utc>> {
        self.finished_at
    }

    pub fn status(&self) -> RunStatus {
        self.status
    }

    pub fn parts(&self) -> &[RunPart] {
        &self.parts
    }
}

fn overall_status(parts: &[RunPart]) -> RunStatus {
    let has = |wanted: PartOutcome| parts.iter().any(|part| part.outcome == Some(wanted));
    if has(PartOutcome::Failed) {
        RunStatus::Failed
    } else if has(PartOutcome::Blocked) || has(PartOutcome::NotRun) {
        RunStatus::Blocked
    } else {
        RunStatus::Passed
    }
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;

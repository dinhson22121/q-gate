use std::ops::AddAssign;

use serde::{Deserialize, Serialize};

use super::agent_results::{AgentReport, TicketContext};
use super::checks::CheckResult;
use super::finding::Finding;
use super::gate::{GateDecision, GateStamp};
use super::requirements::RequirementsReport;
use super::unverifiable::Unverifiable;
use super::verification::RejectedFinding;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

impl AddAssign for TokenUsage {
    fn add_assign(&mut self, other: Self) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum SkipReason {
    Deleted,
    Binary,
    Ignored,
    TooLarge,
    UnreadableSource,
    NoContentChange,
    ReviewFailed(String),
}

impl SkipReason {
    pub fn leaves_review_incomplete(&self) -> bool {
        matches!(self, Self::TooLarge | Self::UnreadableSource | Self::ReviewFailed(_))
    }

    pub fn describe(&self) -> String {
        match self {
            Self::Deleted => "deleted".into(),
            Self::Binary => "binary".into(),
            Self::Ignored => "ignored by config".into(),
            Self::TooLarge => "too large".into(),
            Self::UnreadableSource => "source file that is not plain UTF-8 text".into(),
            Self::NoContentChange => "no content change".into(),
            Self::ReviewFailed(reason) => format!("review failed: {reason}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedFile {
    pub path: String,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncludedCommit {
    pub sha: String,
    pub subject: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SettingsStamp {
    pub version: i64,
    pub gate: GateStamp,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ReviewReport {
    pub files_reviewed: Vec<String>,
    pub skipped: Vec<SkippedFile>,
    pub findings: Vec<Finding>,
    pub rejected: Vec<RejectedFinding>,
    pub requirements: Option<RequirementsReport>,
    pub checks: Vec<CheckResult>,
    pub agents: Option<AgentReport>,
    pub ticket: Option<TicketContext>,
    pub gate: GateDecision,
    pub usage: TokenUsage,
    pub estimated_cost_usd: Option<f64>,
    pub audited: bool,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub unverifiable: Vec<Unverifiable>,
    #[serde(default)]
    pub settings: Option<SettingsStamp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub included_commits: Vec<IncludedCommit>,
}

impl ReviewReport {
    pub fn is_incomplete(&self) -> bool {
        self.skipped.iter().any(|s| s.reason.leaves_review_incomplete())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_usage_accumulates() {
        let mut total = TokenUsage::default();
        total += TokenUsage { input_tokens: 1, output_tokens: 2, cache_read_tokens: 3, cache_write_tokens: 4 };
        total += TokenUsage { input_tokens: 1, output_tokens: 1, cache_read_tokens: 1, cache_write_tokens: 1 };
        assert_eq!(
            total,
            TokenUsage { input_tokens: 2, output_tokens: 3, cache_read_tokens: 4, cache_write_tokens: 5 }
        );
    }

    #[test]
    fn report_is_incomplete_only_when_a_file_was_left_unreviewed() {
        let mut report = ReviewReport {
            files_reviewed: vec![],
            skipped: vec![SkippedFile { path: "a".into(), reason: SkipReason::Binary }],
            findings: vec![],
            rejected: vec![],
            requirements: None,
            checks: vec![],
            agents: None,
            ticket: None,
            gate: GateDecision {
                passed: true,
                blocking: vec![],
                unmet_criteria: vec![],
                failed_checks: vec![],
                incomplete: false,
                ..GateDecision::default()
            },
            usage: TokenUsage::default(),
            estimated_cost_usd: None,
            audited: false,
            notes: vec![],
            unverifiable: vec![],
            settings: None,
            included_commits: Vec::new(),
        };
        assert!(!report.is_incomplete());
        assert!(SkipReason::UnreadableSource.leaves_review_incomplete());
        assert!(SkipReason::UnreadableSource.describe().contains("UTF-8"));
        report.skipped.push(SkippedFile { path: "b".into(), reason: SkipReason::ReviewFailed("x".into()) });
        assert!(report.is_incomplete());
        assert_eq!(report.skipped[1].reason.describe(), "review failed: x");
    }
}

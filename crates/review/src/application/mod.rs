pub mod agent_ports;
pub mod batching;
pub mod caching_reviewer;
pub mod feedback_identity;
pub mod ports;
pub mod preflight;
pub mod redaction;
pub mod retry_criteria;
pub mod review_changes;
pub mod run_agents;
pub mod supplementary_checks;
pub mod supplementary_ports;
pub mod work_in_progress;

pub use crate::domain::agent_results::{
    AgentReport, DesignMismatch, DesignMismatchKind, RuleAssessment, RuleComplianceStatus, RuleViolation, TestEvidence,
    TestResult, TestScenario, TestVerdict, TicketBrief, TicketContext, UncheckedFile,
};
pub use crate::domain::callers::{CallerContext, CallerSite};
pub use crate::domain::checks::{CheckOutcome, CheckResult, CheckSpec};
pub use crate::domain::feedback::{FeedbackMark, FindingFeedback};
pub use crate::domain::finding::{Category, Confidence, Finding, PreventionRule, Severity};
pub use crate::domain::gate::{GateDecision, GatePolicy, GateStamp, UnverifiablePolicy};
pub use crate::domain::report::{IncludedCommit, ReviewReport, SettingsStamp, SkipReason, SkippedFile, TokenUsage};
pub use crate::domain::reproduce::{Demotion, Reproduce};
pub use crate::domain::requirements::{
    AcceptanceCriterion, CriterionAssessment, CriterionStatus, EvidenceRef, HumanInput, HumanMark, Requirements,
    RequirementsReport, apply_human_marks,
};
pub use crate::domain::unverifiable::{Unverifiable, UnverifiableReason, UnverifiableSubject, collect_unverifiable};
pub use caching_reviewer::CachingCodeReviewer;
pub use feedback_identity::{FindingIdentity, finding_identity};
pub use ports::HumanVerifications;
pub use preflight::{AgentPlan, ModelPreflight, ProbeFailure, ProbeMemo, ReviewPreflight};
pub use review_changes::{NoProgress, ReviewChanges, ReviewError, ReviewProgress, ReviewSettings};
pub use run_agents::{AgentRun, AgentSuite};
pub use supplementary_checks::{RunSupplementaryChecks, SupplementarySettings};
pub use supplementary_ports::{
    CommitChange, CommitChanges, ExportedSnapshot, QualityChecks, QualityRequest, RegressionChecks, RegressionRequest,
    SnapshotExporter, ToolOutcome,
};

pub mod dry_run;
pub mod fields;
pub mod gate;
pub mod json;
pub mod preview;
pub mod proposal;

pub use dry_run::{DryRunReport, DryRunRow, RunFacts, passes, summarize};
pub use fields::{FieldAccess, Sensitivity, WEBHOOK_FIELD, classify, settable_paths};
pub use gate::GateField;
pub use preview::{DiffLine, LineKind, PreviewSection, render_preview};
pub use proposal::{
    ApplyOutcome, ApprovalError, ApprovalPlan, ApprovalRequest, DraftCheck, DraftGate, DraftRule, DraftSetting,
    ExistingRule, MAX_DESCRIPTION_CHARS, Proposal, ProposalContent, ProposalContext, ProposalDraft, ProposalStatus,
    RejectedItem, RuleAction, RuleApproval, RuleChange, SettingChange, validate_draft,
};

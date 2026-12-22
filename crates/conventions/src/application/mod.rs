pub mod build;
pub mod changes;
pub mod global_rules;
pub mod ports;
pub mod reviewer;
pub mod service;

#[cfg(any(test, feature = "test-support"))]
pub mod fakes;
#[cfg(test)]
mod tests;

pub use crate::domain::global::GlobalRules;
pub use crate::domain::rulebook::{Rule, RuleDraft, RuleKind, RuleRef, RuleStatus, Rulebook, TeamRule};
pub use crate::domain::sources::SourceFile;
pub use build::{BuildRulebook, LearnedRules, repo_key};
pub use global_rules::{RepositoryRules, effective_rulebook};
pub use ports::{
    CheckRequest, ConventionsError, DraftRequest, RepoReader, RuleDecision, RuleModel, RulebookStore, SharedRule,
    ViolationDraft,
};
pub use reviewer::RulebookReviewer;
pub use service::{BuildState, RulebookService};

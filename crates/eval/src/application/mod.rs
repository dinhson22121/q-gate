pub mod auto_import;
pub mod background;
pub mod base_service;
pub mod baseline;
pub mod build_base;
pub mod import;
pub mod learn_cases;
pub mod local_cases;
pub mod ports;
pub mod queries;
pub mod run_eval;

#[cfg(test)]
pub(crate) mod test_support;

pub use crate::domain::case::{GoldenCase, parse_case, render_case};
pub use crate::domain::compare::{Comparison, DEFAULT_MAX_DROP, compare};
pub use crate::domain::run::EvalRun;
pub use crate::domain::unfinished::{RunSetup, UnfinishedRun};
pub use auto_import::{AutoImportMerged, AutoImported, RepoScan, WatchMerges};
pub use background::{BackgroundEvalRunner, BackgroundEvalState, EvalExecutor};
pub use base_service::{BaseEnvironment, BaseRepo, EvalBaseService};
pub use baseline::{BaselineRef, CompareToBaseline};
pub use build_base::{
    BaseModel, BaseStore, BuildEvalBase, BuildOptions, BuildPlan, BuildProgress, BuildSummary, Codebase, Costed,
    SectionCode, SplitRequest,
};
pub use import::{FileImportSink, ImportRun, ImportSink, ImportedCase, LocalImportSink, StoredCase};
pub use learn_cases::{
    FailedLearns, LearnEnvironment, LearnFromRepo, LearnScope, LearnState, LearnStep, LearnView, Learned,
    LearnedCaseStore, RuleCaseModel, RuleLearner,
};
pub use local_cases::{AddLocalCase, AddOutcome, ManageLocalCases};
pub use ports::{
    AutoImportConfig, AutoImportLedger, AutoImportSettings, BaseFile, CaseRepository, CaseWorkspace, ChangeExporter,
    Clock, CommitWorkspace, CurrentProvenance, EvalError, EvalStore, ExportedChange, FindingJudgment, ImportCriterion,
    ImportFinding, ImportTicket, ImportableRun, Insertion, LoadedCase, LocalCaseFilter, LocalCaseStore,
    MaterializedRepo, MergeCandidate, MergeCandidates, MergeDetector, MergeWatchedRepo, MergeWatchedRepos, NewCase,
    RepoModel, RepoModels, ReviewJob, ReviewRunner, RunSource, UnfinishedRuns,
};
pub use queries::{
    CheckModelEval, EvalStatus, GetEvalRun, GetRuleResults, ListEvalRuns, ModelCoverage, ModelEval, RunDetail,
    RunEntry, StatusView,
};
pub use run_eval::{EvalOptions, EvalProgress, LocalCaseSource, MAX_RUNS, NoEvalProgress, RunEval};

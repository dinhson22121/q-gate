use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;

use crate::domain::case::{CaseError, CaseRule, GoldenCase};
use crate::domain::local_case::{LocalCase, LocalCaseStatus};
use crate::domain::merge_import::{MergeEvidence, RunFacts};
use crate::domain::run::EvalRun;
use crate::domain::scoring::CaseScore;
use crate::domain::unfinished::{RunSetup, UnfinishedRun};
use qgate_history::application::RunProvenance;
use qgate_review::application::{Category, Requirements, ReviewReport, Severity, TicketContext};

pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EvalError {
    #[error("{0}")]
    InvalidInput(String),
    #[error("{0}")]
    NotFound(String),
    #[error(transparent)]
    Case(#[from] CaseError),
    #[error("case workspace failed: {0}")]
    Workspace(String),
    #[error("{0}")]
    CommitUnavailable(String),
    #[error("review of case '{case_id}' (run {repetition}) failed: {message}")]
    Review { case_id: String, repetition: u32, message: String },
    #[error("eval storage failed: {0}")]
    Storage(String),
    #[error("{0}")]
    Runner(String),
    #[error("{0}")]
    Busy(String),
    #[error("import failed: {0}")]
    Import(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedCase {
    pub case: GoldenCase,
    pub base_dir: PathBuf,
    pub patch: String,
    pub content_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseFile {
    pub path: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCase {
    pub case: GoldenCase,
    pub base_files: Vec<BaseFile>,
    pub patch: String,
}

pub trait CaseRepository: Send + Sync {
    fn ids(&self) -> Result<Vec<String>, EvalError>;
    fn load(&self, id: &str) -> Result<LoadedCase, EvalError>;
    fn write(&self, case: &NewCase) -> Result<(), EvalError>;
}

pub struct MaterializedRepo {
    pub root: PathBuf,
    pub base: String,
    pub head: String,
    pub lease: Box<dyn Send + Sync>,
}

pub trait CaseWorkspace: Send + Sync {
    fn materialize<'a>(&'a self, case: &'a LoadedCase) -> BoxFuture<'a, Result<MaterializedRepo, EvalError>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewJob {
    pub repo: PathBuf,
    pub base: String,
    pub head: String,
    pub requirements: Option<Requirements>,
    pub ticket: Option<TicketContext>,
    pub rule: Option<CaseRule>,
    pub with_tests: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalCaseFilter {
    pub repo_name: Option<String>,
    pub status: Option<LocalCaseStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Insertion {
    Inserted,
    Duplicate { existing_id: String },
}

pub trait LocalCaseStore: Send + Sync {
    fn insert_if_new(&self, case: &LocalCase) -> Result<Insertion, EvalError>;
    fn list(&self, filter: &LocalCaseFilter) -> Result<Vec<LocalCase>, EvalError>;
    fn get(&self, id: &str) -> Result<Option<LocalCase>, EvalError>;
    fn set_status(&self, id: &str, status: LocalCaseStatus) -> Result<bool, EvalError>;
    fn delete(&self, id: &str) -> Result<bool, EvalError>;
}

pub trait CommitWorkspace: Send + Sync {
    fn materialize<'a>(&'a self, case: &'a LocalCase) -> BoxFuture<'a, Result<MaterializedRepo, EvalError>>;
}

pub trait ReviewRunner: Send + Sync {
    fn run<'a>(&'a self, job: &'a ReviewJob) -> BoxFuture<'a, Result<ReviewReport, EvalError>>;
}

pub trait EvalStore: Send + Sync {
    fn save(&self, run: &EvalRun) -> Result<i64, EvalError>;
    fn get(&self, id: i64) -> Result<Option<EvalRun>, EvalError>;
    fn latest(&self) -> Result<Option<EvalRun>, EvalError>;
    fn latest_full(&self) -> Result<Option<EvalRun>, EvalError>;
    fn previous_full_to(&self, id: i64) -> Result<Option<EvalRun>, EvalError>;
    fn latest_full_for(&self, provenance: &RunProvenance) -> Result<Option<EvalRun>, EvalError>;
    fn latest_full_with(&self, model: &str, prompt_hash: &str) -> Result<Option<EvalRun>, EvalError>;
    fn list(&self, limit: u32) -> Result<Vec<EvalRun>, EvalError>;
}

/// Results of runs that did not end yet, kept apart so they can never serve as a baseline.
pub trait UnfinishedRuns: Send + Sync {
    fn begin(&self, setup: &RunSetup, at: DateTime<Utc>) -> Result<i64, EvalError>;
    fn record(&self, id: i64, result: &CaseScore) -> Result<(), EvalError>;
    fn find_unfinished(&self, setup: &RunSetup) -> Result<Option<UnfinishedRun>, EvalError>;
    fn finish(&self, id: i64, setup: &RunSetup) -> Result<(), EvalError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindingJudgment {
    Accepted,
    Dismissed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportFinding {
    pub file: String,
    pub line: u32,
    pub category: Category,
    pub severity: Severity,
    pub judgment: Option<FindingJudgment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportCriterion {
    pub text: String,
    pub expect_met: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportTicket {
    pub key: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportableRun {
    pub run_id: i64,
    pub repo_name: String,
    pub repo_path: PathBuf,
    pub commit: String,
    pub ticket: Option<ImportTicket>,
    pub criteria: Vec<ImportCriterion>,
    pub findings: Vec<ImportFinding>,
}

pub trait RunSource: Send + Sync {
    fn load(&self, run_id: i64) -> Result<ImportableRun, EvalError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedChange {
    pub base_commit: String,
    pub head_commit: String,
    pub base_files: Vec<BaseFile>,
    pub patch: String,
}

pub trait ChangeExporter: Send + Sync {
    fn export<'a>(
        &'a self,
        repo: &'a std::path::Path,
        commit: &'a str,
        base_branch: &'a str,
    ) -> BoxFuture<'a, Result<ExportedChange, EvalError>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoModel {
    pub repo: String,
    pub model: String,
}

pub trait RepoModels: Send + Sync {
    fn list<'a>(&'a self) -> BoxFuture<'a, Vec<RepoModel>>;
}

pub trait CurrentProvenance: Send + Sync {
    fn current<'a>(&'a self) -> BoxFuture<'a, RunProvenance>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeCandidate {
    pub branch: String,
    pub base_commit: String,
    pub facts: RunFacts,
    pub run: ImportableRun,
}

pub trait MergeCandidates: Send + Sync {
    fn candidates(&self, repo_path: &Path, limit: u32) -> Result<Vec<MergeCandidate>, EvalError>;
}

pub trait MergeDetector: Send + Sync {
    fn base_tip<'a>(&'a self, repo: &'a Path, base_ref: &'a str) -> BoxFuture<'a, Result<Option<String>, EvalError>>;

    fn detect<'a>(
        &'a self,
        repo: &'a Path,
        head: &'a str,
        scan_base: &'a str,
        base_ref: &'a str,
    ) -> BoxFuture<'a, Result<Option<MergeEvidence>, EvalError>>;
}

pub trait AutoImportLedger: Send + Sync {
    fn is_recorded(&self, run_id: i64) -> Result<bool, EvalError>;
    fn record(&self, run_id: i64, case_id: &str, at: DateTime<Utc>) -> Result<(), EvalError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeWatchedRepo {
    pub path: PathBuf,
    pub remote: String,
    pub base_ref: String,
}

pub trait MergeWatchedRepos: Send + Sync {
    fn list<'a>(&'a self) -> BoxFuture<'a, Vec<MergeWatchedRepo>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoImportSettings {
    pub enabled: bool,
    pub retention_cap: usize,
}

pub trait AutoImportConfig: Send + Sync {
    fn current(&self) -> AutoImportSettings;
}

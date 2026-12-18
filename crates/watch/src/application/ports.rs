use std::future::Future;
use std::path::Path;

use futures::future::BoxFuture;

pub use crate::domain::freshness::ReflogHead;
use crate::domain::main_tickets::MainCommit;
use crate::domain::open_tickets::OpenBranch;
pub use crate::domain::repo::{CommitEvent, CommitVerdict, WatchedRepo};

#[derive(Debug, thiserror::Error)]
pub enum WatchError {
    #[error("git failed: {0}")]
    Git(String),
    #[error("not a git repository root: {0}")]
    InvalidRepo(String),
    #[error("repository registry error: {0}")]
    Registry(String),
    #[error("review failed: {0}")]
    Review(String),
    #[error("invalid configuration: {0}")]
    Config(String),
    #[error("another qgate watcher is already running{}", pid.map(|p| format!(" (pid {p})")).unwrap_or_default())]
    AlreadyRunning { pid: Option<u32> },
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub trait RepoInspector: Send + Sync + 'static {
    fn remote_refs(
        &self,
        repo: &Path,
        remote: &str,
    ) -> impl Future<Output = Result<Vec<(String, String)>, WatchError>> + Send;

    fn ref_reflog(
        &self,
        repo: &Path,
        ref_name: &str,
    ) -> impl Future<Output = Result<Option<ReflogHead>, WatchError>> + Send;

    fn merge_base(
        &self,
        repo: &Path,
        a: &str,
        b: &str,
    ) -> impl Future<Output = Result<Option<String>, WatchError>> + Send;
}

pub trait CommitReviewer: Send + Sync + 'static {
    fn review_commit(&self, event: &CommitEvent) -> impl Future<Output = Result<CommitVerdict, WatchError>> + Send;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseCandidate {
    pub rev: String,
    pub branch: String,
}

pub trait MainHistory: Send + Sync + 'static {
    fn base_candidates<'a>(&'a self, repo: &'a Path) -> BoxFuture<'a, Vec<BaseCandidate>>;

    fn resolves<'a>(&'a self, repo: &'a Path, rev: &'a str) -> BoxFuture<'a, bool>;

    fn first_parent_log<'a>(
        &'a self,
        repo: &'a Path,
        base_ref: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MainCommit>, WatchError>>;

    fn unmerged_branches<'a>(
        &'a self,
        repo: &'a Path,
        base_ref: &'a str,
    ) -> BoxFuture<'a, Result<Vec<OpenBranch>, WatchError>>;

    fn merge_base<'a>(
        &'a self,
        repo: &'a Path,
        a: &'a str,
        b: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, WatchError>>;
}

pub trait Notifier: Send + Sync + 'static {
    fn notify(&self, title: &str, body: &str) -> impl Future<Output = ()> + Send;
}

pub trait RepoSource: Send + Sync + 'static {
    fn list(&self) -> impl Future<Output = Result<Vec<WatchedRepo>, WatchError>> + Send;
}

pub trait RepoRegistry: RepoSource {
    fn add(&self, path: &Path) -> impl Future<Output = Result<WatchedRepo, WatchError>> + Send;

    fn remove(&self, path: &Path) -> impl Future<Output = Result<bool, WatchError>> + Send;
}

use futures::future::BoxFuture;

use crate::changeover::domain::{Job, JobKind, JobStatus};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChangeError {
    #[error("{0}")]
    Busy(String),
    #[error("a restart ran moments ago; try again in {remaining_secs}s")]
    Cooldown { remaining_secs: u64 },
    #[error("{0}")]
    NotCancellable(String),
    #[error("{0}")]
    Storage(String),
}

pub trait JobStore: Send + Sync {
    fn insert(&self, job: &Job) -> Result<i64, ChangeError>;
    fn transition(&self, job: &Job, expected: JobStatus) -> Result<bool, ChangeError>;
    fn active(&self) -> Result<Option<Job>, ChangeError>;
    fn latest(&self) -> Result<Option<Job>, ChangeError>;
    fn last_finished(&self, kind: JobKind) -> Result<Option<Job>, ChangeError>;
    fn recent(&self, limit: u32) -> Result<Vec<Job>, ChangeError>;
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppliedChange {
    pub version: Option<i64>,
}

pub trait ChangeApplier: Send + Sync {
    fn apply<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, Result<AppliedChange, String>>;
}

pub trait ChangeNotifier: Send + Sync {
    fn notify<'a>(&'a self, title: &'a str, body: &'a str) -> BoxFuture<'a, ()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangeLimits {
    pub drain_timeout_secs: u64,
    pub restart_cooldown_secs: u64,
}

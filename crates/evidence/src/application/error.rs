use super::ports::StorageStatus;
use crate::domain::environment::EnvironmentError;
use crate::domain::run::RunError;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EvidenceError {
    #[error("invalid environment: {0}")]
    Invalid(#[from] EnvironmentError),
    #[error("environment not found")]
    NotFound,
    #[error("an environment with this name already exists")]
    NameTaken,
    #[error("invalid run: {0}")]
    InvalidRun(#[from] RunError),
    #[error("evidence run not found")]
    RunNotFound,
    #[error("{}", .0.describe())]
    StorageUnavailable(StorageStatus),
    #[error("evidence storage failed: {0}")]
    Storage(String),
}

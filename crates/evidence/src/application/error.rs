use crate::domain::environment::EnvironmentError;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EvidenceError {
    #[error("invalid environment: {0}")]
    Invalid(#[from] EnvironmentError),
    #[error("environment not found")]
    NotFound,
    #[error("an environment with this name already exists")]
    NameTaken,
    #[error("evidence storage failed: {0}")]
    Storage(String),
}

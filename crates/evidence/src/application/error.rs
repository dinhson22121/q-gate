use super::ports::StorageStatus;
use crate::domain::environment::{EnvironmentError, PermissionDenied};
use crate::domain::flow_plan::FlowPlanError;
use crate::domain::run::RunError;
use qgate_tickets::application::TicketError;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EvidenceError {
    #[error("invalid environment: {0}")]
    Invalid(#[from] EnvironmentError),
    #[error("invalid flow: {0}")]
    InvalidFlow(String),
    #[error("{0}")]
    PermissionDenied(#[from] PermissionDenied),
    #[error("environment not found")]
    NotFound,
    #[error("an environment with this name already exists")]
    NameTaken,
    #[error("invalid account: {0}")]
    InvalidAccount(String),
    #[error("invalid retention: {0}")]
    InvalidRetention(String),
    #[error("another evidence run is already in progress")]
    RunInProgress,
    #[error("invalid run: {0}")]
    InvalidRun(#[from] RunError),
    #[error("evidence run not found")]
    RunNotFound,
    #[error("the run has no such part")]
    PartNotFound,
    #[error("evidence file not found")]
    FileNotFound,
    #[error("evidence file is not served: {0}")]
    InvalidFile(String),
    #[error("no flow for this part: generate the flows first")]
    FlowNotFound,
    #[error(
        "this flow was changed elsewhere since you opened it: copy your JSON if you want to keep it, then load the ticket again"
    )]
    FlowChanged,
    #[error("{0}")]
    FlowPlan(#[from] FlowPlanError),
    #[error("flow generation failed: {0}")]
    Generation(String),
    #[error("ticket lookup failed: {0}")]
    Tickets(TicketError),
    #[error("{}", .0.describe())]
    StorageUnavailable(StorageStatus),
    #[error("evidence component is not installed: {0}")]
    ComponentUnavailable(String),
    #[error("evidence component installation failed: {0}")]
    ComponentInstall(String),
    #[error("evidence execution failed: {0}")]
    Execution(String),
    #[error("evidence storage failed: {0}")]
    Storage(String),
}

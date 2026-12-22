use futures::future::BoxFuture;

use super::error::EvidenceError;
use crate::domain::flow::Flow;
use crate::domain::run::{PartLabel, TicketKey};

#[derive(Debug, Clone, PartialEq)]
pub struct PlannedPart {
    pub label: PartLabel,
    pub flow: Option<Flow>,
}

pub trait FlowSource: Send + Sync {
    fn approved_flows<'a>(&'a self, ticket: &'a TicketKey) -> BoxFuture<'a, Result<Vec<PlannedPart>, EvidenceError>>;
}

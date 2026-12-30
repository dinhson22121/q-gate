use std::sync::Arc;

use futures::future::BoxFuture;
use qgate_tickets::application::{PickTestable, TicketError, TicketKey as JiraKey};
use qgate_tickets::domain::PlannedSubtask;

use crate::application::{AcPart, EvidenceError, TicketAcSource};
use crate::domain::run::{PartLabel, TicketKey};

type PickFactory = Arc<dyn Fn() -> Result<PickTestable, TicketError> + Send + Sync>;

pub struct TicketsAcSource {
    pick: PickFactory,
}

impl TicketsAcSource {
    pub fn new(pick: impl Fn() -> Result<PickTestable, TicketError> + Send + Sync + 'static) -> Self {
        Self { pick: Arc::new(pick) }
    }
}

impl TicketAcSource for TicketsAcSource {
    fn parts<'a>(&'a self, ticket: &'a TicketKey) -> BoxFuture<'a, Result<Vec<AcPart>, EvidenceError>> {
        Box::pin(async move {
            let key = JiraKey::parse(ticket.as_str())
                .map_err(|err| EvidenceError::Tickets(TicketError::Invalid(err.to_string())))?;
            let pick = (self.pick)().map_err(EvidenceError::Tickets)?;
            let plan = pick.plan(&key).await.map_err(EvidenceError::Tickets)?;
            let mut parts = plan
                .subtasks
                .into_iter()
                .map(|sub| sub_task_part(sub, &plan.target.description))
                .collect::<Result<Vec<_>, _>>()?;
            parts.push(AcPart {
                label: PartLabel::E2e,
                title: plan.target.title,
                description: plan.target.description,
                criteria: plan.target.criteria,
                problem: None,
            });
            Ok(parts)
        })
    }
}

fn sub_task_part(sub: PlannedSubtask, story: &str) -> Result<AcPart, EvidenceError> {
    Ok(AcPart {
        label: PartLabel::parse(&sub.key.to_string())?,
        title: sub.title,
        description: format!("{}\n\n{story}", sub.description),
        criteria: sub.criteria,
        problem: sub.error,
    })
}

#[cfg(test)]
#[path = "tickets_ac_tests.rs"]
mod tests;

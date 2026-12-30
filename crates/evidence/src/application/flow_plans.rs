use std::sync::Arc;

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use serde::Serialize;

use super::error::EvidenceError;
use super::flow_source::{FlowSource, PlannedPart};
use crate::domain::flow::Flow;
use crate::domain::flow_plan::{FlowPlan, PlanState, ac_hash};
use crate::domain::flow_validation::{FlowProblem, validate};
use crate::domain::run::{PartLabel, TicketKey};

const NO_CRITERIA: &str = "no acceptance criteria to test";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcPart {
    pub label: PartLabel,
    pub title: String,
    pub description: String,
    pub criteria: Vec<String>,
    pub problem: Option<String>,
}

impl AcPart {
    fn untestable(&self) -> Option<String> {
        self.problem.clone().or_else(|| self.criteria.is_empty().then(|| NO_CRITERIA.to_string()))
    }

    fn hash(&self) -> String {
        ac_hash(&self.criteria.join("\n"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowRequest {
    pub part: PartLabel,
    pub title: String,
    pub description: String,
    pub criteria: Vec<String>,
}

pub trait TicketAcSource: Send + Sync {
    fn parts<'a>(&'a self, ticket: &'a TicketKey) -> BoxFuture<'a, Result<Vec<AcPart>, EvidenceError>>;
}

pub trait FlowGenerator: Send + Sync {
    fn generate<'a>(&'a self, request: &'a FlowRequest) -> BoxFuture<'a, Result<Flow, EvidenceError>>;
}

pub trait FlowPlanStore: Send + Sync {
    fn list(&self, ticket: &TicketKey) -> Result<Vec<FlowPlan>, EvidenceError>;
    fn get(&self, ticket: &TicketKey, part: &PartLabel) -> Result<Option<FlowPlan>, EvidenceError>;
    fn save(&self, plan: &FlowPlan) -> Result<(), EvidenceError>;
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PartView {
    pub part: PartLabel,
    pub title: String,
    pub criteria: Vec<String>,
    pub problem: Option<String>,
    pub state: PlanState,
    pub plan: Option<FlowPlan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PartFailure {
    pub part: PartLabel,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GenerationReport {
    pub parts: Vec<PartView>,
    pub failures: Vec<PartFailure>,
}

type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub struct FlowPlans {
    tickets: Arc<dyn TicketAcSource>,
    generator: Arc<dyn FlowGenerator>,
    store: Arc<dyn FlowPlanStore>,
    clock: Clock,
}

impl FlowPlans {
    pub fn new(
        tickets: Arc<dyn TicketAcSource>,
        generator: Arc<dyn FlowGenerator>,
        store: Arc<dyn FlowPlanStore>,
    ) -> Self {
        Self { tickets, generator, store, clock: Arc::new(Utc::now) }
    }

    #[cfg(test)]
    fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub async fn generate(&self, ticket: &TicketKey) -> Result<GenerationReport, EvidenceError> {
        let parts = self.tickets.parts(ticket).await?;
        let mut failures = Vec::new();
        for part in &parts {
            if let Some(message) = self.generate_part(ticket, part).await? {
                failures.push(PartFailure { part: part.label.clone(), message });
            }
        }
        Ok(GenerationReport { parts: self.views(ticket, &parts)?, failures })
    }

    async fn generate_part(&self, ticket: &TicketKey, part: &AcPart) -> Result<Option<String>, EvidenceError> {
        if let Some(problem) = part.untestable() {
            return Ok(Some(problem));
        }
        let request = FlowRequest {
            part: part.label.clone(),
            title: part.title.clone(),
            description: part.description.clone(),
            criteria: part.criteria.clone(),
        };
        let flow = match self.generator.generate(&request).await {
            Ok(flow) => flow,
            Err(error) => return Ok(Some(error.to_string())),
        };
        if let Err(problems) = validate(&flow) {
            return Ok(Some(describe(&problems)));
        }
        let plan = FlowPlan::draft(ticket.clone(), part.label.clone(), flow, part.hash(), (self.clock)());
        self.store.save(&plan)?;
        Ok(None)
    }

    pub async fn list(&self, ticket: &TicketKey) -> Result<Vec<PartView>, EvidenceError> {
        let parts = self.tickets.parts(ticket).await?;
        self.views(ticket, &parts)
    }

    pub fn update_draft(
        &self,
        ticket: &TicketKey,
        part: &PartLabel,
        seen: &Flow,
        flow: Flow,
    ) -> Result<FlowPlan, EvidenceError> {
        validate(&flow).map_err(|problems| EvidenceError::InvalidFlow(describe(&problems)))?;
        let plan = self.stored_as_seen(ticket, part, seen)?;
        let edited = plan.edited(flow);
        self.store.save(&edited)?;
        Ok(edited)
    }

    pub async fn approve(&self, ticket: &TicketKey, part: &PartLabel, seen: &Flow) -> Result<FlowPlan, EvidenceError> {
        let current = self.current_part(ticket, part).await?;
        let plan = self.stored_as_seen(ticket, part, seen)?;
        let approved = plan.approve(&current.hash(), (self.clock)())?;
        self.store.save(&approved)?;
        Ok(approved)
    }

    fn stored_as_seen(&self, ticket: &TicketKey, part: &PartLabel, seen: &Flow) -> Result<FlowPlan, EvidenceError> {
        let plan = self.store.get(ticket, part)?.ok_or(EvidenceError::FlowNotFound)?;
        if &plan.flow == seen { Ok(plan) } else { Err(EvidenceError::FlowChanged) }
    }

    async fn current_part(&self, ticket: &TicketKey, part: &PartLabel) -> Result<AcPart, EvidenceError> {
        let parts = self.tickets.parts(ticket).await?;
        parts.into_iter().find(|candidate| &candidate.label == part).ok_or(EvidenceError::FlowNotFound)
    }

    fn views(&self, ticket: &TicketKey, parts: &[AcPart]) -> Result<Vec<PartView>, EvidenceError> {
        let plans = self.store.list(ticket)?;
        Ok(parts
            .iter()
            .map(|part| {
                let plan = plans.iter().find(|plan| plan.part == part.label).cloned();
                let state = plan.as_ref().map_or(PlanState::Missing, |plan| plan.state(&part.hash()));
                PartView {
                    part: part.label.clone(),
                    title: part.title.clone(),
                    criteria: part.criteria.clone(),
                    problem: part.untestable(),
                    state,
                    plan,
                }
            })
            .collect())
    }

    fn usable_flow(&self, ticket: &TicketKey, part: &AcPart) -> Result<Option<Flow>, EvidenceError> {
        if part.untestable().is_some() {
            return Ok(None);
        }
        let Some(plan) = self.store.get(ticket, &part.label)? else { return Ok(None) };
        Ok(plan.usable_flow(&part.hash()).cloned())
    }
}

impl FlowSource for FlowPlans {
    fn approved_flows<'a>(&'a self, ticket: &'a TicketKey) -> BoxFuture<'a, Result<Vec<PlannedPart>, EvidenceError>> {
        Box::pin(async move {
            let parts = self.tickets.parts(ticket).await?;
            parts
                .into_iter()
                .map(|part| {
                    let flow = self.usable_flow(ticket, &part)?;
                    Ok(PlannedPart { label: part.label, flow })
                })
                .collect()
        })
    }
}

fn describe(problems: &[FlowProblem]) -> String {
    problems
        .iter()
        .map(|problem| match &problem.step {
            Some(step) => format!("step {step}: {}", problem.message),
            None => problem.message.clone(),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
#[path = "flow_plans_tests.rs"]
mod tests;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::flow::Flow;
use super::run::{PartLabel, TicketKey};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FlowPlanError {
    #[error("the acceptance criteria changed since this flow was generated: generate the flows again")]
    AcChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Draft,
    Approved,
}

impl PlanStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Approved => "approved",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Self::Draft, Self::Approved].into_iter().find(|status| status.as_str() == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanState {
    Missing,
    Draft,
    Approved,
    Stale,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowPlan {
    pub ticket: TicketKey,
    pub part: PartLabel,
    pub flow: Flow,
    pub ac_hash: String,
    pub status: PlanStatus,
    pub generated_at: DateTime<Utc>,
    pub approved_at: Option<DateTime<Utc>>,
}

impl FlowPlan {
    pub fn draft(ticket: TicketKey, part: PartLabel, flow: Flow, ac_hash: String, now: DateTime<Utc>) -> Self {
        Self { ticket, part, flow, ac_hash, status: PlanStatus::Draft, generated_at: now, approved_at: None }
    }

    pub fn edited(self, flow: Flow) -> Self {
        Self { flow, status: PlanStatus::Draft, approved_at: None, ..self }
    }

    pub fn approve(self, current_ac_hash: &str, now: DateTime<Utc>) -> Result<Self, FlowPlanError> {
        if self.ac_hash != current_ac_hash {
            return Err(FlowPlanError::AcChanged);
        }
        Ok(Self { status: PlanStatus::Approved, approved_at: Some(now), ..self })
    }

    pub fn state(&self, current_ac_hash: &str) -> PlanState {
        match self.status {
            PlanStatus::Draft => PlanState::Draft,
            PlanStatus::Approved if self.ac_hash == current_ac_hash => PlanState::Approved,
            PlanStatus::Approved => PlanState::Stale,
        }
    }

    pub fn usable_flow(&self, current_ac_hash: &str) -> Option<&Flow> {
        (self.state(current_ac_hash) == PlanState::Approved).then_some(&self.flow)
    }
}

pub fn ac_hash(text: &str) -> String {
    let normalised = text.lines().map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n");
    Sha256::digest(normalised.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
#[path = "flow_plan_tests.rs"]
mod tests;

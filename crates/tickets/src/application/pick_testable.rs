use std::sync::Arc;

use futures::{StreamExt, TryStreamExt, stream};

use super::ports::{TicketError, TicketSearch};
use crate::domain::{
    PlannedSubtask, TestPlan, TestTarget, TestableKind, Ticket, TicketKey, TicketSummary, subtasks_query,
    testable_query,
};

const MAX_LIST_RESULTS: u32 = 50;
const MAX_SUBTASKS: u32 = 50;
const SUBTASK_LOAD_CONCURRENCY: usize = 4;

pub struct PickTestable {
    search: Arc<dyn TicketSearch>,
    projects: Vec<String>,
}

impl PickTestable {
    pub fn new(search: Arc<dyn TicketSearch>, projects: Vec<String>) -> Self {
        Self { search, projects }
    }

    pub async fn list(&self, text: &str) -> Result<Vec<TicketSummary>, TicketError> {
        let jql = testable_query(&self.projects, text).ok_or_else(no_valid_project)?;
        let found = self.search.search(&jql, MAX_LIST_RESULTS).await?;
        Ok(found.into_iter().filter(|ticket| TestableKind::from_issue_type(&ticket.issue_type).is_some()).collect())
    }

    pub async fn plan(&self, key: &TicketKey) -> Result<TestPlan, TicketError> {
        self.ensure_configured_project(key)?;
        let ticket = self.search.load(key).await?;
        let kind = testable_kind(key, ticket.issue_type.as_deref())?;
        let subtasks = self.plan_subtasks(key).await?;
        Ok(TestPlan { target: target_from(ticket, kind), subtasks })
    }

    fn ensure_configured_project(&self, key: &TicketKey) -> Result<(), TicketError> {
        let allowed = self.projects.is_empty()
            || self.projects.iter().any(|project| project.trim().eq_ignore_ascii_case(key.project()));
        if allowed { Ok(()) } else { Err(TicketError::NotFound(key.to_string())) }
    }

    async fn plan_subtasks(&self, parent: &TicketKey) -> Result<Vec<PlannedSubtask>, TicketError> {
        let children = self.search.search(&subtasks_query(parent), MAX_SUBTASKS).await?;
        stream::iter(children)
            .map(|child| self.plan_subtask(child))
            .buffered(SUBTASK_LOAD_CONCURRENCY)
            .try_collect::<Vec<PlannedSubtask>>()
            .await
    }

    async fn plan_subtask(&self, child: TicketSummary) -> Result<PlannedSubtask, TicketError> {
        let loaded = self.search.load(&child.key).await;
        match loaded {
            Ok(ticket) => Ok(PlannedSubtask {
                key: child.key,
                title: child.title,
                status: child.status,
                description: ticket.description,
                criteria: ticket.criteria,
                error: None,
            }),
            Err(error @ TicketError::Unauthorized(_)) => Err(error),
            Err(error) => Ok(PlannedSubtask {
                key: child.key,
                title: child.title,
                status: child.status,
                description: String::new(),
                criteria: Vec::new(),
                error: Some(error.to_string()),
            }),
        }
    }
}

fn no_valid_project() -> TicketError {
    TicketError::Config("none of the Jira projects in Settings is a valid project key".into())
}

fn testable_kind(key: &TicketKey, issue_type: Option<&str>) -> Result<TestableKind, TicketError> {
    match issue_type.map(str::trim).filter(|t| !t.is_empty()) {
        None => Err(TicketError::NotTestable(format!("{key} has no issue type; pick a Story or a Bug"))),
        Some(found) => TestableKind::from_issue_type(found)
            .ok_or_else(|| TicketError::NotTestable(format!("{key} is a {found}; pick a Story or a Bug"))),
    }
}

fn target_from(ticket: Ticket, kind: TestableKind) -> TestTarget {
    TestTarget {
        key: ticket.key,
        title: ticket.title,
        kind,
        url: ticket.url,
        status: ticket.status,
        description: ticket.description,
        criteria: ticket.criteria,
    }
}

#[cfg(test)]
#[path = "pick_testable_tests.rs"]
mod tests;

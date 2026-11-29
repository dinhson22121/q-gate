use std::path::Path;
use std::sync::Arc;

use futures::future::BoxFuture;

use crate::tickets::application::extract_ticket_key;
use crate::watch::application::ports::{BaseCandidate, MainHistory, WatchError};
use crate::watch::domain::main_tickets::{LandedTicket, LandingStyle, MAIN_HISTORY_DEPTH, find_ticket, landed_tickets};

#[derive(Debug, thiserror::Error)]
pub enum PickError {
    #[error("no main branch found (tried {0})")]
    NoBaseBranch(String),
    #[error("{key} is not on {base_ref}")]
    NotOnMain { key: String, base_ref: String },
    #[error("{key} brought no new changes into {base_ref}")]
    EmptyRange { key: String, base_ref: String },
    #[error("no merge-base for merge commit {0}")]
    NoMergeBase(String),
    #[error("{0}")]
    Git(String),
}

impl From<WatchError> for PickError {
    fn from(error: WatchError) -> Self {
        Self::Git(error.to_string())
    }
}

pub trait ManualScanner: Send + Sync + 'static {
    fn tickets<'a>(&'a self, repo: &'a Path, query: &'a str) -> BoxFuture<'a, Result<MainTicketList, PickError>>;

    fn scan<'a>(&'a self, repo: &'a Path, key: &'a str) -> BoxFuture<'a, Result<TicketScan, PickError>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainTicketList {
    pub base_ref: String,
    pub tickets: Vec<LandedTicket>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketScan {
    pub key: String,
    pub branch: Option<String>,
    pub base: String,
    pub head: String,
    pub base_ref: String,
}

fn ticket_key_of(allowed_projects: &[String]) -> impl Fn(Option<&str>, &str) -> Option<String> + '_ {
    move |branch, message| extract_ticket_key(branch, Some(message), allowed_projects).map(|key| key.to_string())
}

async fn resolve_base(history: &dyn MainHistory, repo: &Path) -> Result<BaseCandidate, PickError> {
    let candidates = history.base_candidates(repo).await;
    for candidate in &candidates {
        if history.resolves(repo, &candidate.rev).await {
            return Ok(candidate.clone());
        }
    }
    let tried: Vec<&str> = candidates.iter().map(|candidate| candidate.rev.as_str()).collect();
    Err(PickError::NoBaseBranch(tried.join(", ")))
}

pub struct ListMainTickets {
    history: Arc<dyn MainHistory>,
    allowed_projects: Vec<String>,
}

impl ListMainTickets {
    pub fn new(history: Arc<dyn MainHistory>, allowed_projects: Vec<String>) -> Self {
        Self { history, allowed_projects }
    }

    pub async fn execute(&self, repo: &Path, query: &str) -> Result<MainTicketList, PickError> {
        let base = resolve_base(self.history.as_ref(), repo).await?;
        let commits = self.history.first_parent_log(repo, &base.rev, MAIN_HISTORY_DEPTH).await?;
        let tickets = landed_tickets(&commits, ticket_key_of(&self.allowed_projects), &base.branch, query);
        Ok(MainTicketList { base_ref: base.rev, tickets })
    }
}

pub struct ResolveTicketScan {
    history: Arc<dyn MainHistory>,
    allowed_projects: Vec<String>,
}

impl ResolveTicketScan {
    pub fn new(history: Arc<dyn MainHistory>, allowed_projects: Vec<String>) -> Self {
        Self { history, allowed_projects }
    }

    pub async fn execute(&self, repo: &Path, key: &str) -> Result<TicketScan, PickError> {
        let base = resolve_base(self.history.as_ref(), repo).await?;
        let commits = self.history.first_parent_log(repo, &base.rev, MAIN_HISTORY_DEPTH).await?;
        let ticket = find_ticket(&commits, ticket_key_of(&self.allowed_projects), &base.branch, key)
            .ok_or_else(|| PickError::NotOnMain { key: key.to_owned(), base_ref: base.rev.clone() })?;
        let (range_base, head) = self.range(repo, &ticket).await?;
        if range_base == head {
            return Err(PickError::EmptyRange { key: ticket.key, base_ref: base.rev });
        }
        Ok(TicketScan { key: ticket.key, branch: ticket.branch, base: range_base, head, base_ref: base.rev })
    }

    async fn range(&self, repo: &Path, ticket: &LandedTicket) -> Result<(String, String), PickError> {
        match (ticket.style, ticket.parents.as_slice()) {
            (LandingStyle::Merge, [first, second, ..]) => {
                let base = self
                    .history
                    .merge_base(repo, first, second)
                    .await?
                    .ok_or_else(|| PickError::NoMergeBase(ticket.sha.clone()))?;
                Ok((base, second.clone()))
            }
            (LandingStyle::Direct, [parent, ..]) => Ok((parent.clone(), ticket.sha.clone())),
            _ => Err(PickError::NoMergeBase(ticket.sha.clone())),
        }
    }
}

use std::path::Path;
use std::sync::Arc;

use futures::future::BoxFuture;

use crate::application::ports::{BaseCandidate, MainHistory, WatchError};
use crate::domain::main_tickets::{
    InterveningCommit, LandedTicket, LandingStyle, MAIN_HISTORY_DEPTH, find_all_ticket_landings, landed_tickets,
    pr_number,
};
use crate::domain::open_tickets::{OpenTicket, find_open_ticket, open_tickets};
use qgate_tickets::application::extract_ticket_key;

#[derive(Debug, thiserror::Error)]
pub enum PickError {
    #[error("no main branch found (tried {0})")]
    NoBaseBranch(String),
    #[error("{key} is not on {base_ref}")]
    NotOnMain { key: String, base_ref: String },
    #[error("{key} has no open branch {branch}")]
    NotOpen { key: String, branch: String },
    #[error("{key} brought no new changes into {base_ref}")]
    EmptyRange { key: String, base_ref: String },
    #[error("no merge-base for commit {0}")]
    NoMergeBase(String),
    #[error("a scan of this repository is already running")]
    AlreadyRunning,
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

    fn scan<'a>(
        &'a self,
        repo: &'a Path,
        key: &'a str,
        open_branch: Option<&'a str>,
    ) -> BoxFuture<'a, Result<TicketScan, PickError>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainTicketList {
    pub base_ref: String,
    pub open: Vec<OpenTicket>,
    pub tickets: Vec<LandedTicket>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedCommit {
    pub sha: String,
    pub subject: String,
    pub pr_number: Option<u32>,
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketScan {
    pub key: String,
    pub branch: Option<String>,
    pub base: String,
    pub head: String,
    pub base_ref: String,
    pub included_commits: Vec<ScannedCommit>,
    pub excluded_commits: Vec<InterveningCommit>,
}

fn ticket_key_of(allowed_projects: &[String]) -> impl Fn(Option<&str>, &str) -> Option<String> + '_ {
    move |branch, message| extract_ticket_key(branch, Some(message), allowed_projects).map(|key| key.to_string())
}

fn branch_key_of(allowed_projects: &[String]) -> impl Fn(&str) -> Option<String> + '_ {
    move |branch| extract_ticket_key(Some(branch), None, allowed_projects).map(|key| key.to_string())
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
        let branches = self.history.unmerged_branches(repo, &base.rev).await?;
        let open = open_tickets(branches, branch_key_of(&self.allowed_projects), &base.branch, query);
        Ok(MainTicketList { base_ref: base.rev, open, tickets })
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
        let found = find_all_ticket_landings(&commits, ticket_key_of(&self.allowed_projects), &base.branch, key)
            .ok_or_else(|| PickError::NotOnMain { key: key.to_owned(), base_ref: base.rev.clone() })?;
        let newest = found.landings.last().expect("landings is non-empty");
        let (range_base, head) = if found.landings.len() == 1 {
            self.range(repo, newest).await?
        } else {
            let earliest = &found.landings[0];
            let first_parent =
                earliest.parents.first().ok_or_else(|| PickError::NoMergeBase(earliest.sha.clone()))?.clone();
            (first_parent, newest.sha.clone())
        };
        if range_base == head {
            return Err(PickError::EmptyRange { key: newest.key.clone(), base_ref: base.rev });
        }
        let included_commits = found
            .landings
            .iter()
            .map(|t| ScannedCommit {
                sha: t.sha.clone(),
                subject: t.subject.clone(),
                pr_number: pr_number(&t.subject),
                branch: t.branch.clone(),
            })
            .collect();
        Ok(TicketScan {
            key: newest.key.clone(),
            branch: newest.branch.clone(),
            base: range_base,
            head,
            base_ref: base.rev,
            included_commits,
            excluded_commits: found.intervening,
        })
    }

    pub async fn execute_open(&self, repo: &Path, key: &str, branch: &str) -> Result<TicketScan, PickError> {
        let base = resolve_base(self.history.as_ref(), repo).await?;
        let branches = self.history.unmerged_branches(repo, &base.rev).await?;
        let ticket = find_open_ticket(branches, branch_key_of(&self.allowed_projects), &base.branch, key, branch)
            .ok_or_else(|| PickError::NotOpen { key: key.to_owned(), branch: branch.to_owned() })?;
        let head = ticket.tip.sha;
        let fork = self
            .history
            .merge_base(repo, &base.rev, &head)
            .await?
            .ok_or_else(|| PickError::NoMergeBase(head.clone()))?;
        Ok(TicketScan {
            key: ticket.key,
            branch: Some(ticket.tip.branch),
            base: fork,
            head,
            base_ref: base.rev,
            included_commits: Vec::new(),
            excluded_commits: Vec::new(),
        })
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

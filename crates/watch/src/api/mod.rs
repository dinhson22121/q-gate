mod handlers;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post};

use crate::application::manage_repos::{ManageRepos, RepoBrowser};
use crate::application::pick_ticket::{MainTicketList, ManualScanner, PickError, TicketScan};
use crate::application::ports::RepoRegistry;
use crate::infrastructure::fs_browser::FsRepoBrowser;
use qgate_web::{ApiToken, MutationGuard};

pub const REQUEST_HEADER_VALUE: &str = "repos";

pub const MAX_BODY_BYTES: usize = 8 * 1024;

struct NoopScanner;
impl ManualScanner for NoopScanner {
    fn tickets<'a>(&'a self, _repo: &'a Path, _query: &'a str) -> BoxFuture<'a, Result<MainTicketList, PickError>> {
        Box::pin(async { Err(PickError::NoBaseBranch(String::new())) })
    }

    fn scan<'a>(
        &'a self,
        _repo: &'a Path,
        _key: &'a str,
        _open_branch: Option<&'a str>,
    ) -> BoxFuture<'a, Result<TicketScan, PickError>> {
        Box::pin(async { Err(PickError::NoBaseBranch(String::new())) })
    }
}

pub struct ReposApiState<R, B = FsRepoBrowser> {
    service: Arc<ManageRepos<R, B>>,
    guard: Arc<MutationGuard>,
    scanner: Arc<dyn ManualScanner>,
}

impl<R, B> Clone for ReposApiState<R, B> {
    fn clone(&self) -> Self {
        Self { service: self.service.clone(), guard: self.guard.clone(), scanner: self.scanner.clone() }
    }
}

impl<R: RepoRegistry> ReposApiState<R> {
    pub fn new(registry: R, base: PathBuf, allowed_hosts: Vec<String>, token: ApiToken) -> Self {
        Self::with_browser(registry, FsRepoBrowser::new(base), allowed_hosts, token)
    }
}

impl<R: RepoRegistry, B: RepoBrowser> ReposApiState<R, B> {
    pub fn with_browser(registry: R, browser: B, allowed_hosts: Vec<String>, token: ApiToken) -> Self {
        let guard = Arc::new(MutationGuard::new(REQUEST_HEADER_VALUE, &allowed_hosts, token));
        Self { service: Arc::new(ManageRepos::new(registry, browser)), guard, scanner: Arc::new(NoopScanner) }
    }

    pub fn with_scanner(mut self, scanner: Arc<dyn ManualScanner>) -> Self {
        self.scanner = scanner;
        self
    }
}

pub fn router<R, B>(state: ReposApiState<R, B>) -> Router
where
    R: RepoRegistry,
    B: RepoBrowser,
{
    Router::new()
        .route("/repos", get(handlers::page::<R, B>))
        .route("/api/repos", get(handlers::list::<R, B>).delete(handlers::remove::<R, B>))
        .route("/api/repos/discover", get(handlers::discover::<R, B>))
        .route("/api/repos/tickets", get(handlers::tickets::<R, B>))
        .route("/api/repos/import", post(handlers::import::<R, B>))
        .route("/api/repos/scan", post(handlers::scan::<R, B>))
        .route_layer(middleware::from_fn_with_state(state.clone(), handlers::protect_mutations::<R, B>))
        .route_layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;

use super::pipeline::AppContext;
use super::runtime::{LiveRepoSource, WatchRuntime};
use crate::eval::application::{
    AddLocalCase, AutoImportConfig, AutoImportMerged, AutoImportSettings, MergeWatchedRepo, MergeWatchedRepos,
    WatchMerges,
};
use crate::eval::infrastructure::SqliteEvalStore;
use crate::eval::infrastructure::merge_candidates::HistoryMergeCandidates;
use crate::eval::infrastructure::merge_detector::GitMergeDetector;
use crate::feedback::application::FeedbackService;
use crate::history::application::RunRepository;
use crate::watch::application::ports::RepoSource;
use crate::watch::infrastructure::base_branch::watched_base_refs;

const MERGE_POLL_INTERVAL: Duration = Duration::from_secs(15);

pub struct MergeWatchDeps {
    pub history: Arc<dyn RunRepository>,
    pub feedback: Arc<FeedbackService>,
    pub eval_store: Arc<SqliteEvalStore>,
}

pub fn merge_watcher(context: Arc<AppContext>, runtime: Arc<WatchRuntime>, deps: MergeWatchDeps) -> WatchMerges {
    let clock = Arc::new(chrono::Utc::now);
    let importer = AutoImportMerged::new(
        Arc::new(HistoryMergeCandidates::new(deps.history, deps.feedback)),
        Arc::new(GitMergeDetector),
        deps.eval_store.clone(),
        AddLocalCase::new(deps.eval_store, clock.clone()),
        clock,
    );
    WatchMerges::new(
        importer,
        Arc::new(RegisteredMergeRepos { repos: LiveRepoSource(runtime.clone()), runtime }),
        Arc::new(ServerAutoImportConfig { context }),
        MERGE_POLL_INTERVAL,
    )
}

struct RegisteredMergeRepos {
    repos: LiveRepoSource,
    runtime: Arc<WatchRuntime>,
}

impl MergeWatchedRepos for RegisteredMergeRepos {
    fn list<'a>(&'a self) -> BoxFuture<'a, Vec<MergeWatchedRepo>> {
        Box::pin(async move {
            let Ok(repos) = self.repos.list().await else { return Vec::new() };
            let watch = self.runtime.watch();
            let mut watched = Vec::new();
            for repo in repos {
                for base_ref in watched_base_refs(&watch.remote, &watch.base_branch) {
                    watched.push(MergeWatchedRepo { path: repo.path.clone(), remote: watch.remote.clone(), base_ref });
                }
            }
            watched.dedup();
            watched
        })
    }
}

struct ServerAutoImportConfig {
    context: Arc<AppContext>,
}

impl AutoImportConfig for ServerAutoImportConfig {
    fn current(&self) -> AutoImportSettings {
        let eval = self.context.server().eval;
        AutoImportSettings { enabled: eval.auto_import, retention_cap: eval.local_case_cap }
    }
}

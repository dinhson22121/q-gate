use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;

use super::pipeline::AppContext;
use crate::eval::application::{
    AddLocalCase, AutoImportConfig, AutoImportMerged, AutoImportSettings, MergeWatchedRepo, MergeWatchedRepos,
    WatchMerges,
};
use crate::eval::infrastructure::SqliteEvalStore;
use crate::eval::infrastructure::merge_candidates::HistoryMergeCandidates;
use crate::eval::infrastructure::merge_detector::GitMergeDetector;
use crate::feedback::application::FeedbackService;
use crate::history::application::RunRepository;
use crate::watch::application::ports::{RepoInspector, RepoSource};
use crate::watch::infrastructure::git_inspector::GitRepoInspector;

const MERGE_POLL_INTERVAL: Duration = Duration::from_secs(15);
const FALLBACK_BASE_BRANCHES: [&str; 2] = ["main", "master"];

pub struct MergeWatchDeps {
    pub history: Arc<dyn RunRepository>,
    pub feedback: Arc<FeedbackService>,
    pub eval_store: Arc<SqliteEvalStore>,
}

pub fn merge_watcher<S: RepoSource>(context: Arc<AppContext>, repos: S, deps: MergeWatchDeps) -> WatchMerges {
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
        Arc::new(RegisteredMergeRepos { repos, context: context.clone() }),
        Arc::new(ServerAutoImportConfig { context }),
        MERGE_POLL_INTERVAL,
    )
}

struct RegisteredMergeRepos<S> {
    repos: S,
    context: Arc<AppContext>,
}

impl<S: RepoSource> MergeWatchedRepos for RegisteredMergeRepos<S> {
    fn list<'a>(&'a self) -> BoxFuture<'a, Vec<MergeWatchedRepo>> {
        Box::pin(async move {
            let Ok(repos) = self.repos.list().await else { return Vec::new() };
            let watch = self.context.server().watch;
            let defaults = base_refs(&watch.remote, &watch.base_branch);
            let inspector = GitRepoInspector::new();
            let mut watched = Vec::new();
            for repo in repos {
                for default in &defaults {
                    let own = inspector.repo_base_branch(&repo.path, default).await;
                    let base_ref = own.map_or_else(|| default.clone(), |branch| format!("{}/{branch}", watch.remote));
                    watched.push(MergeWatchedRepo { path: repo.path.clone(), remote: watch.remote.clone(), base_ref });
                }
            }
            watched.dedup();
            watched
        })
    }
}

fn base_refs(remote: &str, configured: &str) -> Vec<String> {
    if configured.is_empty() {
        FALLBACK_BASE_BRANCHES.iter().map(|branch| format!("{remote}/{branch}")).collect()
    } else {
        vec![format!("{remote}/{configured}")]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configured_base_branch_is_the_only_ref_watched() {
        assert_eq!(base_refs("origin", "develop"), vec!["origin/develop".to_string()]);
    }

    #[test]
    fn without_a_configured_base_main_and_master_are_watched() {
        assert_eq!(base_refs("upstream", ""), vec!["upstream/main".to_string(), "upstream/master".to_string()]);
    }
}

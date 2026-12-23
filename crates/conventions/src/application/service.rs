use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex as StdMutex, MutexGuard, PoisonError};

use chrono::Utc;
use tokio::sync::Mutex as AsyncMutex;

use super::build::{BuildRulebook, LearnedRules, blocking, repo_key};
use super::ports::{ConventionsError, RuleDecision, RuleModel, RulebookStore};
use crate::domain::rulebook::{RuleStatus, Rulebook, TeamRule, normalize_title};
use crate::domain::sources::SourceFile;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildState {
    pub building: bool,
    pub last_error: Option<String>,
}

#[derive(Default)]
struct Registry {
    locks: HashMap<String, Arc<AsyncMutex<()>>>,
    states: HashMap<String, BuildState>,
}

static RULEBOOK_WRITES: StdMutex<()> = StdMutex::new(());

pub(super) fn rulebook_writes() -> MutexGuard<'static, ()> {
    RULEBOOK_WRITES.lock().unwrap_or_else(PoisonError::into_inner)
}

static REGISTRY: LazyLock<StdMutex<Registry>> = LazyLock::new(StdMutex::default);

fn with_registry<T>(f: impl FnOnce(&mut Registry) -> T) -> T {
    let mut registry = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
    f(&mut registry)
}

pub(super) fn build_lock(repo: &str) -> Arc<AsyncMutex<()>> {
    with_registry(|r| r.locks.entry(repo.to_string()).or_default().clone())
}

fn set_state(repo: &str, state: BuildState) {
    with_registry(|r| r.states.insert(repo.to_string(), state));
}

const BUILD_INTERRUPTED: &str = "the build was interrupted; start it again";

struct Building<'a> {
    repo: &'a str,
}

impl<'a> Building<'a> {
    fn start(repo: &'a str) -> Self {
        set_state(repo, BuildState { building: true, last_error: None });
        Self { repo }
    }

    fn finish(self, last_error: Option<String>) {
        set_state(self.repo, BuildState { building: false, last_error });
    }
}

impl Drop for Building<'_> {
    fn drop(&mut self) {
        with_registry(|r| {
            if let Some(state) = r.states.get_mut(self.repo).filter(|state| state.building) {
                *state = BuildState { building: false, last_error: Some(BUILD_INTERRUPTED.into()) };
            }
        });
    }
}

pub struct RulebookService {
    build: BuildRulebook,
    model: Arc<dyn RuleModel>,
    pub(super) store: Arc<dyn RulebookStore>,
}

impl RulebookService {
    pub fn new(
        model: Arc<dyn RuleModel>,
        reader: Arc<dyn super::ports::RepoReader>,
        store: Arc<dyn RulebookStore>,
    ) -> Self {
        Self { build: BuildRulebook::new(model.clone(), reader, store.clone()), model, store }
    }

    pub(crate) fn model(&self) -> &dyn RuleModel {
        self.model.as_ref()
    }

    pub async fn current(&self, root: &Path, refresh_days: u32) -> Result<Rulebook, ConventionsError> {
        let repo = repo_key(root);
        let lock = build_lock(&repo);
        let _guard = lock.lock().await;
        if let Some(existing) = self.load(&repo).await? {
            let fingerprint = self.build.current_fingerprint(root).await?;
            if !existing.is_stale(&fingerprint, Utc::now(), refresh_days) {
                return Ok(existing);
            }
        }
        self.build_locked(&repo, root).await.map(|learned| learned.rulebook)
    }

    pub async fn learn(&self, root: &Path) -> Result<LearnedRules, ConventionsError> {
        let repo = repo_key(root);
        let lock = build_lock(&repo);
        let _guard = lock.lock().await;
        self.build_locked(&repo, root).await
    }

    pub async fn material(&self, root: &Path) -> Result<Vec<SourceFile>, ConventionsError> {
        self.build.material(root).await
    }

    async fn build_locked(&self, repo: &str, root: &Path) -> Result<LearnedRules, ConventionsError> {
        let building = Building::start(repo);
        let result = self.build.execute(root).await;
        let last_error = result.as_ref().err().map(ToString::to_string);
        if let Some(error) = &last_error {
            eprintln!("qgate conventions: rulebook build for {repo} failed: {error}");
        }
        building.finish(last_error);
        result
    }

    pub fn build_state(&self, repo: &str) -> BuildState {
        with_registry(|r| r.states.get(repo).cloned().unwrap_or_default())
    }

    pub async fn load(&self, repo: &str) -> Result<Option<Rulebook>, ConventionsError> {
        let store = self.store.clone();
        let repo = repo.to_string();
        blocking(move || store.load(&repo)).await
    }

    pub async fn repos(&self) -> Result<Vec<String>, ConventionsError> {
        let store = self.store.clone();
        blocking(move || store.repos()).await
    }

    pub async fn decide(&self, repo: &str, rule_id: &str, status: RuleStatus) -> Result<Rulebook, ConventionsError> {
        let store = self.store.clone();
        let (repo, rule_id) = (repo.to_string(), rule_id.to_string());
        blocking(move || {
            let _writing = rulebook_writes();
            let not_found = || ConventionsError::NotFound(format!("no rule {rule_id} in the rulebook of {repo}"));
            let rulebook = store.load(&repo)?.ok_or_else(not_found)?;
            let rule = rulebook.rule(&rule_id).ok_or_else(not_found)?;
            let decision =
                RuleDecision { normalized_title: normalize_title(&rule.title), status, decided_at: Utc::now() };
            let updated = rulebook.with_status(&rule_id, status).ok_or_else(not_found)?;
            store.save_with_decision(&updated, &decision)?;
            Ok(updated)
        })
        .await
    }

    pub async fn add_team_rules(&self, repo: &str, writes: Vec<TeamRule>) -> Result<Rulebook, ConventionsError> {
        let lock = build_lock(repo);
        let _guard = lock.lock().await;
        let store = self.store.clone();
        let repo = repo.to_string();
        blocking(move || {
            let _writing = rulebook_writes();
            let current = store.load(&repo)?.unwrap_or_else(|| Rulebook::empty(repo.clone(), Utc::now()));
            let (updated, decisions) =
                current.with_team_rules(&writes).map_err(|e| ConventionsError::Conflict(e.to_string()))?;
            let decided_at = Utc::now();
            let decisions: Vec<RuleDecision> = decisions
                .into_iter()
                .map(|(normalized_title, status)| RuleDecision { normalized_title, status, decided_at })
                .collect();
            store.save_with_decisions(&updated, &decisions)?;
            Ok(updated)
        })
        .await
    }
}

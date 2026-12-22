use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

use chrono::Utc;
use tokio::sync::Mutex as AsyncMutex;

use super::build::blocking;
use super::ports::{ConventionsError, RuleDecision, RulebookStore, SharedRule};
use super::service::{RulebookService, build_lock, rulebook_writes};
use crate::domain::global::GlobalRules;
use crate::domain::rulebook::{Rule, RuleRef, RuleStatus, Rulebook, TeamRule, TeamRuleError, normalize_title};

static GLOBAL_WRITES: LazyLock<AsyncMutex<()>> = LazyLock::new(AsyncMutex::default);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryRules {
    pub rulebook: Option<Rulebook>,
    pub global: GlobalRules,
    pub turned_off: HashSet<String>,
}

pub fn effective_rulebook(store: &dyn RulebookStore, repo: &str) -> Result<Option<Rulebook>, ConventionsError> {
    let book = store.load(repo)?;
    let global = store.global_rules()?;
    if book.is_none() && global.rules.is_empty() {
        return Ok(None);
    }
    let book = book.unwrap_or_else(|| Rulebook::empty(repo.to_string(), Utc::now()));
    Ok(Some(global.applied_to(book, &store.turned_off(repo)?)))
}

fn unknown_rule(id: &str) -> ConventionsError {
    ConventionsError::NotFound(format!("no global rule {id}"))
}

impl RulebookService {
    pub async fn effective(&self, root: &Path, refresh_days: u32) -> Result<Rulebook, ConventionsError> {
        let book = self.current(root, refresh_days).await?;
        let store = self.store.clone();
        blocking(move || {
            let turned_off = store.turned_off(&book.repo)?;
            Ok(store.global_rules()?.applied_to(book, &turned_off))
        })
        .await
    }

    pub async fn known_rules(&self, repo: &str) -> Result<Option<Rulebook>, ConventionsError> {
        let store = self.store.clone();
        let repo = repo.to_string();
        blocking(move || effective_rulebook(store.as_ref(), &repo)).await
    }

    pub async fn find_rule(&self, repo: Option<&str>, title: &str) -> Result<Option<Rule>, ConventionsError> {
        let rules = match repo {
            Some(repo) => self.load(repo).await?.map(|book| book.rules).unwrap_or_default(),
            None => self.global_rules().await?.rules,
        };
        let wanted = normalize_title(title);
        Ok(rules.into_iter().find(|rule| normalize_title(&rule.title) == wanted))
    }

    pub async fn global_rules(&self) -> Result<GlobalRules, ConventionsError> {
        let store = self.store.clone();
        blocking(move || store.global_rules()).await
    }

    pub async fn save_global_rules(&self, writes: Vec<TeamRule>) -> Result<GlobalRules, ConventionsError> {
        self.update_global_rules(move |current| current.with_rules(&writes)).await
    }

    pub async fn replace_global_rules(&self, writes: Vec<TeamRule>) -> Result<GlobalRules, ConventionsError> {
        self.update_global_rules(move |current| current.replaced_by(&writes)).await
    }

    async fn update_global_rules<F>(&self, change: F) -> Result<GlobalRules, ConventionsError>
    where
        F: FnOnce(GlobalRules) -> Result<GlobalRules, TeamRuleError> + Send + 'static,
    {
        let _guard = GLOBAL_WRITES.lock().await;
        let store = self.store.clone();
        blocking(move || {
            let updated = change(store.global_rules()?).map_err(|e| ConventionsError::Conflict(e.to_string()))?;
            store.save_global_rules(&updated)?;
            Ok(updated)
        })
        .await
    }

    pub async fn make_rule_global(&self, repo: &str, target: RuleRef) -> Result<RepositoryRules, ConventionsError> {
        let lock = build_lock(repo);
        let _building = lock.lock().await;
        let _guard = GLOBAL_WRITES.lock().await;
        let store = self.store.clone();
        let repo = repo.to_string();
        blocking(move || {
            let _writing = rulebook_writes();
            let conflict = |e: TeamRuleError| ConventionsError::Conflict(e.to_string());
            let book = store
                .load(&repo)?
                .ok_or_else(|| ConventionsError::NotFound(format!("no rulebook for repository {repo}")))?;
            let (rule, remaining) = book.without_rule(&target).map_err(conflict)?;
            let normalized_title = normalize_title(&rule.title);
            let global = store.global_rules()?.with_shared(&rule).map_err(conflict)?;
            let shared_id = global.rules.iter().find(|r| normalize_title(&r.title) == normalized_title).map(|r| &r.id);
            let replaced = RuleDecision { normalized_title, status: RuleStatus::Rejected, decided_at: Utc::now() };
            store.save_shared_rule(SharedRule {
                global: &global,
                shared_id: shared_id.map(String::as_str),
                remaining: &remaining,
                replaced: &replaced,
            })?;
            Ok(RepositoryRules { rulebook: Some(remaining), global, turned_off: store.turned_off(&repo)? })
        })
        .await
    }

    pub async fn remove_global_rule(&self, id: &str) -> Result<GlobalRules, ConventionsError> {
        let _guard = GLOBAL_WRITES.lock().await;
        let store = self.store.clone();
        let id = id.to_string();
        blocking(move || {
            let updated = store.global_rules()?.without_rule(&id).ok_or_else(|| unknown_rule(&id))?;
            store.save_global_rules(&updated)?;
            Ok(updated)
        })
        .await
    }

    pub async fn repository_rules(&self, repo: &str) -> Result<RepositoryRules, ConventionsError> {
        let store = self.store.clone();
        let repo = repo.to_string();
        blocking(move || {
            Ok(RepositoryRules {
                rulebook: store.load(&repo)?,
                global: store.global_rules()?,
                turned_off: store.turned_off(&repo)?,
            })
        })
        .await
    }

    pub async fn set_global_rule_enabled(&self, repo: &str, id: &str, enabled: bool) -> Result<(), ConventionsError> {
        let _guard = GLOBAL_WRITES.lock().await;
        let store = self.store.clone();
        let (repo, id) = (repo.to_string(), id.to_string());
        blocking(move || {
            store.global_rules()?.rule(&id).ok_or_else(|| unknown_rule(&id))?;
            store.set_turned_off(&repo, &id, !enabled)
        })
        .await
    }
}

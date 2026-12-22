use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use futures::future::BoxFuture;
use tokio::time::{MissedTickBehavior, interval};

use super::base_service::BaseRepo;
use super::build_base::Costed;
use super::ports::{BaseFile, Clock, EvalError, NewCase};
use crate::domain::case::GoldenCase;
use crate::domain::eval_base::{CodeFile, MAX_CONTEXT_BYTES, patch_adding, split_at_budget};
use crate::domain::rule_case::{
    CasePlan, LearnedCase, LearnedCases, LearnedRule, RuleCaseDraft, plan_cases, rule_case, rule_case_id,
};

const RULES_PER_REQUEST: usize = 8;
const RETRY_AFTER: TimeDelta = TimeDelta::hours(6);

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Learned {
    pub rules: Vec<LearnedRule>,
    pub files: Vec<CodeFile>,
    pub cost_usd: f64,
}

pub trait RuleLearner: Send + Sync {
    fn learn<'a>(&'a self, repo: &'a Path) -> BoxFuture<'a, Result<Learned, EvalError>>;
    fn current<'a>(&'a self, repo: &'a Path) -> BoxFuture<'a, Result<Learned, EvalError>>;
    fn built_at<'a>(&'a self, repo: &'a Path) -> BoxFuture<'a, Result<Option<DateTime<Utc>>, EvalError>>;
}

pub trait RuleCaseModel: Send + Sync {
    fn write_cases<'a>(
        &'a self,
        rules: &'a [LearnedRule],
        files: &'a [CodeFile],
    ) -> BoxFuture<'a, Result<Costed<Vec<RuleCaseDraft>>, EvalError>>;
}

pub trait LearnedCaseStore: Send + Sync {
    fn lock(&self) -> Result<Box<dyn Send + Sync>, EvalError>;
    fn load(&self) -> Result<Option<LearnedCases>, EvalError>;
    fn save(&self, learned: &LearnedCases) -> Result<(), EvalError>;
    fn put_case(&self, case: &NewCase) -> Result<(), EvalError>;
    fn remove_case(&self, case_id: &str) -> Result<(), EvalError>;
}

pub trait LearnEnvironment: Send + Sync {
    fn repos(&self) -> BoxFuture<'_, Result<Vec<BaseRepo>, EvalError>>;
    fn model(&self) -> Result<Arc<dyn RuleCaseModel>, EvalError>;
    fn store(&self, repo_name: &str) -> Arc<dyn LearnedCaseStore>;
    fn is_automatic(&self) -> bool;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LearnScope {
    RulesAndCases,
    CasesOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LearnStep {
    Rules,
    Cases,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LearnState {
    pub step: Option<LearnStep>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LearnView {
    pub state: LearnState,
    pub learned: Option<LearnedCases>,
}

pub type FailedLearns = HashMap<String, DateTime<Utc>>;

pub struct LearnFromRepo {
    learner: Arc<dyn RuleLearner>,
    environment: Arc<dyn LearnEnvironment>,
    clock: Clock,
    states: Mutex<HashMap<String, LearnState>>,
}

struct Started {
    repo: BaseRepo,
    store: Arc<dyn LearnedCaseStore>,
    lock: Box<dyn Send + Sync>,
}

fn key(repo: &BaseRepo) -> String {
    repo.path.display().to_string()
}

impl LearnFromRepo {
    pub fn new(learner: Arc<dyn RuleLearner>, environment: Arc<dyn LearnEnvironment>, clock: Clock) -> Self {
        Self { learner, environment, clock, states: Mutex::default() }
    }

    pub async fn view(&self, repo_path: &str) -> Result<LearnView, EvalError> {
        let repo = self.repo(repo_path).await?;
        Ok(LearnView { state: self.state(repo_path), learned: self.environment.store(&repo.name).load()? })
    }

    pub async fn start(self: &Arc<Self>, repo_path: &str, scope: LearnScope) -> Result<(), EvalError> {
        let started = self.begin(repo_path, scope).await?;
        let service = self.clone();
        tokio::spawn(async move {
            let _ = service.finish(started, scope).await;
        });
        Ok(())
    }

    pub async fn run(&self, repo_path: &str, scope: LearnScope) -> Result<LearnedCases, EvalError> {
        let started = self.begin(repo_path, scope).await?;
        self.finish(started, scope).await
    }

    pub async fn poll(&self, failed: &mut FailedLearns) -> Vec<String> {
        let mut learned = Vec::new();
        if !self.environment.is_automatic() {
            return learned;
        }
        let repos = match self.environment.repos().await {
            Ok(repos) => repos,
            Err(error) => {
                eprintln!("qgate learn: cannot list the repositories: {error}");
                return learned;
            }
        };
        for repo in repos {
            let (path, now) = (key(&repo), (self.clock)());
            if !self.environment.is_automatic() {
                return learned;
            }
            if failed.get(&path).is_some_and(|at| now - *at < RETRY_AFTER) {
                continue;
            }
            match self.refresh(&repo).await {
                Ok(true) => {
                    failed.remove(&path);
                    learned.push(path);
                }
                Ok(false) | Err(EvalError::Busy(_)) => {}
                Err(_) => {
                    failed.insert(path, now);
                }
            }
        }
        learned
    }

    pub async fn run_automatically(&self, every: Duration, shutdown: impl Future<Output = ()>) {
        let mut failed = FailedLearns::new();
        let mut ticker = interval(every);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => return,
                _ = ticker.tick() => {}
            }
            tokio::select! {
                biased;
                () = &mut shutdown => return,
                _ = self.poll(&mut failed) => {}
            }
        }
    }

    async fn refresh(&self, repo: &BaseRepo) -> Result<bool, EvalError> {
        let scope = match self.learner.built_at(&repo.path).await? {
            None => LearnScope::RulesAndCases,
            Some(built_at) => {
                let learned = self.environment.store(&repo.name).load()?;
                if learned.is_some_and(|cases| !cases.is_outdated(built_at)) {
                    return Ok(false);
                }
                LearnScope::CasesOnly
            }
        };
        self.run(&key(repo), scope).await.map(|_| true)
    }

    async fn repo(&self, repo_path: &str) -> Result<BaseRepo, EvalError> {
        let repos = self.environment.repos().await?;
        repos
            .into_iter()
            .find(|repo| key(repo) == repo_path)
            .ok_or_else(|| EvalError::NotFound(format!("no repository {repo_path}")))
    }

    async fn begin(&self, repo_path: &str, scope: LearnScope) -> Result<Started, EvalError> {
        let repo = self.repo(repo_path).await?;
        let store = self.environment.store(&repo.name);
        let lock = store.lock()?;
        if let Some(other) = store.load()?.filter(|learned| learned.repo_path != repo_path) {
            return Err(EvalError::InvalidInput(format!("'{}' already belongs to {}", repo.name, other.repo_path)));
        }
        let step = match scope {
            LearnScope::RulesAndCases => LearnStep::Rules,
            LearnScope::CasesOnly => LearnStep::Cases,
        };
        self.set_state(repo_path, LearnState { step: Some(step), last_error: None });
        Ok(Started { repo, store, lock })
    }

    async fn finish(&self, started: Started, scope: LearnScope) -> Result<LearnedCases, EvalError> {
        let Started { repo, store, lock } = started;
        let result = self.execute(&repo, store.as_ref(), scope).await;
        drop(lock);
        let last_error = result.as_ref().err().map(ToString::to_string);
        if let Some(error) = &last_error {
            eprintln!("qgate learn: {}: {error}", repo.name);
        }
        self.set_state(&key(&repo), LearnState { step: None, last_error });
        result
    }

    async fn execute(
        &self,
        repo: &BaseRepo,
        store: &dyn LearnedCaseStore,
        scope: LearnScope,
    ) -> Result<LearnedCases, EvalError> {
        let started_at = (self.clock)();
        let learned = match scope {
            LearnScope::RulesAndCases => self.learner.learn(&repo.path).await?,
            LearnScope::CasesOnly => self.learner.current(&repo.path).await?,
        };
        self.set_state(&key(repo), LearnState { step: Some(LearnStep::Cases), last_error: None });
        let previous = store.load()?.unwrap_or_default();
        let CasePlan { kept, outdated, missing } = plan_cases(previous.cases, &learned.rules);
        for case in &outdated {
            store.remove_case(&case.case_id)?;
        }
        let rules_cost_usd = match scope {
            LearnScope::RulesAndCases => learned.cost_usd,
            LearnScope::CasesOnly => previous.rules_cost_usd,
        };
        let mut result = LearnedCases {
            repo_path: key(repo),
            learned_at: None,
            rules_cost_usd,
            cases_cost_usd: 0.0,
            cases: kept,
            without_case: missing.iter().map(|rule| rule.title.clone()).collect(),
        };
        store.save(&result)?;
        if !missing.is_empty() {
            let model = self.environment.model()?;
            for rules in missing.chunks(RULES_PER_REQUEST) {
                self.write_cases(repo, store, model.as_ref(), rules, &learned.files, &mut result).await?;
                store.save(&result)?;
            }
        }
        result.learned_at = Some(started_at);
        store.save(&result)?;
        Ok(result)
    }

    async fn write_cases(
        &self,
        repo: &BaseRepo,
        store: &dyn LearnedCaseStore,
        model: &dyn RuleCaseModel,
        rules: &[LearnedRule],
        files: &[CodeFile],
        result: &mut LearnedCases,
    ) -> Result<(), EvalError> {
        let shown = files_for(rules, files);
        let answer = model.write_cases(rules, &shown).await?;
        result.cases_cost_usd += answer.cost_usd;
        for (number, rule) in (1..).zip(rules) {
            let Some(draft) = answer.value.iter().find(|draft| draft.rule_number == number) else { continue };
            let taken: BTreeSet<String> = result.cases.iter().map(|case| case.case_id.clone()).collect();
            let id = rule_case_id(&repo.name, &rule.title, &taken);
            let Some(case) = rule_case(id.clone(), &result.repo_path, rule, draft) else { continue };
            store.put_case(&new_case(case, draft, &shown))?;
            result.cases.push(LearnedCase::new(id, rule));
            result.without_case.retain(|title| *title != rule.title);
        }
        Ok(())
    }

    fn state(&self, repo_path: &str) -> LearnState {
        self.states.lock().unwrap_or_else(PoisonError::into_inner).get(repo_path).cloned().unwrap_or_default()
    }

    fn set_state(&self, repo_path: &str, state: LearnState) {
        self.states.lock().unwrap_or_else(PoisonError::into_inner).insert(repo_path.to_string(), state);
    }
}

fn files_for(rules: &[LearnedRule], files: &[CodeFile]) -> Vec<CodeFile> {
    let is_example = |file: &CodeFile| rules.iter().any(|rule| rule.example_files.contains(&file.path));
    let (examples, others): (Vec<_>, Vec<_>) = files.iter().cloned().partition(is_example);
    split_at_budget(examples.into_iter().chain(others).collect(), MAX_CONTEXT_BYTES).0
}

fn new_case(case: GoldenCase, draft: &RuleCaseDraft, shown: &[CodeFile]) -> NewCase {
    let added = [draft.breaking.clone(), draft.following.clone()];
    let base_files = shown
        .iter()
        .filter(|file| !added.iter().any(|new| new.path == file.path))
        .map(|file| BaseFile { path: file.path.clone(), bytes: file.content.clone().into_bytes() })
        .collect();
    NewCase { case, base_files, patch: patch_adding(&added) }
}

#[cfg(test)]
#[path = "learn_cases_tests.rs"]
mod tests;

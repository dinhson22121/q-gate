use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;

use super::build_base::{
    BaseModel, BaseStore, BuildEvalBase, BuildOptions, BuildPlan, BuildProgress, BuildSummary, Codebase,
};
use super::ports::{Clock, EvalError};
use crate::domain::eval_base::EvalBase;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseRepo {
    pub name: String,
    pub path: PathBuf,
}

/// What a build needs from the running qgate, read again for every build so that settings changes apply.
pub trait BaseEnvironment: Send + Sync {
    fn repos(&self) -> BoxFuture<'_, Result<Vec<BaseRepo>, EvalError>>;
    fn base_branch(&self) -> String;
    fn model(&self) -> Result<Arc<dyn BaseModel>, EvalError>;
    fn store(&self, repo_name: &str) -> Arc<dyn BaseStore>;
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BaseBuildState {
    pub building: bool,
    pub message: Option<String>,
    pub last_error: Option<String>,
    pub last_summary: Option<BuildSummary>,
}

pub struct BaseView {
    pub base: Option<EvalBase>,
    pub plan: Option<BuildPlan>,
    pub state: BaseBuildState,
}

pub struct EvalBaseService {
    codebase: Arc<dyn Codebase>,
    environment: Arc<dyn BaseEnvironment>,
    clock: Clock,
    states: Mutex<HashMap<String, BaseBuildState>>,
}

struct Started {
    options: BuildOptions,
    use_case: BuildEvalBase,
    lock: Box<dyn Send + Sync>,
}

struct StateProgress<'a> {
    service: &'a EvalBaseService,
    repo_name: &'a str,
}

impl BuildProgress for StateProgress<'_> {
    fn note(&self, message: &str) {
        self.service.update(self.repo_name, |state| state.message = Some(message.to_string()));
    }
}

impl EvalBaseService {
    pub fn new(codebase: Arc<dyn Codebase>, environment: Arc<dyn BaseEnvironment>, clock: Clock) -> Self {
        Self { codebase, environment, clock, states: Mutex::default() }
    }

    pub async fn repos(&self) -> Result<Vec<BaseRepo>, EvalError> {
        self.environment.repos().await
    }

    pub async fn view(&self, repo_name: &str, max_sections: usize) -> Result<BaseView, EvalError> {
        let options = self.options(repo_name, max_sections, false).await?;
        let state = self.state(repo_name);
        let store = self.environment.store(repo_name);
        let plan = if state.building { None } else { Some(self.use_case(store.clone())?.plan(&options).await?) };
        Ok(BaseView { base: store.load()?, plan, state })
    }

    pub async fn plan(&self, repo_name: &str, max_sections: usize, rebuild: bool) -> Result<BuildPlan, EvalError> {
        let options = self.options(repo_name, max_sections, rebuild).await?;
        self.use_case(self.environment.store(repo_name))?.plan(&options).await
    }

    pub async fn build(
        &self,
        repo_name: &str,
        max_sections: usize,
        rebuild: bool,
        progress: &dyn BuildProgress,
    ) -> Result<BuildSummary, EvalError> {
        let options = self.options(repo_name, max_sections, rebuild).await?;
        let store = self.environment.store(repo_name);
        let _lock = store.lock()?;
        self.use_case(store)?.execute(&options, progress).await
    }

    /// Starts a build in the background; `view` reports how it goes.
    pub async fn start(self: &Arc<Self>, repo_name: &str, max_sections: usize, rebuild: bool) -> Result<(), EvalError> {
        let started = self.begin(repo_name, max_sections, rebuild).await?;
        let service = self.clone();
        tokio::spawn(async move {
            let name = started.options.repo_name.clone();
            if let Err(error) = service.finish(started).await {
                eprintln!("qgate eval: building the eval base of {name} failed: {error}");
            }
        });
        Ok(())
    }

    /// Builds and waits for the end; `view` reports how it goes meanwhile.
    pub async fn build_tracked(
        &self,
        repo_name: &str,
        max_sections: usize,
        rebuild: bool,
    ) -> Result<BuildSummary, EvalError> {
        let started = self.begin(repo_name, max_sections, rebuild).await?;
        self.finish(started).await
    }

    async fn begin(&self, repo_name: &str, max_sections: usize, rebuild: bool) -> Result<Started, EvalError> {
        let options = self.options(repo_name, max_sections, rebuild).await?;
        let store = self.environment.store(repo_name);
        let lock = store.lock()?;
        let use_case = self.use_case(store)?;
        self.update(repo_name, |state| *state = BaseBuildState { building: true, ..BaseBuildState::default() });
        Ok(Started { options, use_case, lock })
    }

    async fn finish(&self, started: Started) -> Result<BuildSummary, EvalError> {
        let Started { options, use_case, lock } = started;
        let progress = StateProgress { service: self, repo_name: &options.repo_name };
        let result = use_case.execute(&options, &progress).await;
        drop(lock);
        self.update(&options.repo_name, |state| {
            *state = BaseBuildState {
                building: false,
                message: None,
                last_error: result.as_ref().err().map(ToString::to_string),
                last_summary: result.as_ref().ok().cloned(),
            };
        });
        result
    }

    fn use_case(&self, store: Arc<dyn BaseStore>) -> Result<BuildEvalBase, EvalError> {
        Ok(BuildEvalBase::new(self.codebase.clone(), self.environment.model()?, store))
    }

    async fn options(&self, repo_name: &str, max_sections: usize, rebuild: bool) -> Result<BuildOptions, EvalError> {
        let repos = self.environment.repos().await?;
        let repo = repos.iter().find(|repo| repo.name == repo_name).ok_or_else(|| {
            let names: Vec<&str> = repos.iter().map(|repo| repo.name.as_str()).collect();
            EvalError::NotFound(format!("no project '{repo_name}' (available: {})", names.join(", ")))
        })?;
        Ok(BuildOptions {
            repo_name: repo.name.clone(),
            repo_path: repo.path.clone(),
            base_branch: self.environment.base_branch(),
            max_sections,
            rebuild,
            now: (self.clock)(),
        })
    }

    fn state(&self, repo_name: &str) -> BaseBuildState {
        self.states.lock().unwrap_or_else(PoisonError::into_inner).get(repo_name).cloned().unwrap_or_default()
    }

    fn update(&self, repo_name: &str, change: impl FnOnce(&mut BaseBuildState)) {
        let mut states = self.states.lock().unwrap_or_else(PoisonError::into_inner);
        change(states.entry(repo_name.to_string()).or_default());
    }
}

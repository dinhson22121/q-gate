use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;

use super::build_base::{
    BaseModel, BaseStore, BuildEvalBase, BuildOptions, BuildPlan, BuildProgress, BuildSummary, Codebase,
};
use super::ports::{Clock, EvalError};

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

pub struct EvalBaseService {
    codebase: Arc<dyn Codebase>,
    environment: Arc<dyn BaseEnvironment>,
    clock: Clock,
}

impl EvalBaseService {
    pub fn new(codebase: Arc<dyn Codebase>, environment: Arc<dyn BaseEnvironment>, clock: Clock) -> Self {
        Self { codebase, environment, clock }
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
}

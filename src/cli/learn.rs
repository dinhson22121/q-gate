use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;

use super::agents::metered_rulebook_service;
use super::eval::bases::BASES_DIR;
use super::pipeline::AppContext;
use super::serve::repo_source;
use qgate_conventions::application::{
    ConventionsError, GlobalRules, Rule, RuleStatus, RulebookService, SourceFile, repo_key,
};
use qgate_eval::application::{
    BaseRepo, EvalError, LearnEnvironment, LearnFromRepo, Learned, LearnedCaseStore, RuleCaseModel, RuleLearner,
};
use qgate_eval::domain::case::CaseRuleScope;
use qgate_eval::domain::eval_base::CodeFile;
use qgate_eval::domain::rule_case::LearnedRule;
use qgate_eval::infrastructure::{ClaudeRuleCaseModel, FsRuleCaseStore};
use qgate_llm::UsageMeter;
use qgate_watch::application::ports::RepoSource;

pub const LEARN_POLL_INTERVAL: Duration = Duration::from_secs(600);

struct RulebookLearner {
    context: Arc<AppContext>,
}

fn failed(error: ConventionsError) -> EvalError {
    EvalError::Runner(error.to_string())
}

fn learned_rule(rule: Rule, global: &GlobalRules) -> LearnedRule {
    let is_global = global.rule(&rule.id).is_some();
    LearnedRule {
        scope: if is_global { CaseRuleScope::Global } else { CaseRuleScope::Repository },
        title: rule.title,
        description: rule.description,
        scope_globs: rule.scope_globs,
        example_files: rule.examples.into_iter().map(|example| example.file).collect(),
    }
}

impl RulebookLearner {
    fn service(&self, meter: &UsageMeter) -> Result<Arc<RulebookService>, EvalError> {
        metered_rulebook_service(self.context.clone(), meter.clone()).map_err(|e| EvalError::Storage(e.to_string()))
    }
}

async fn learned(
    service: &RulebookService,
    repo: &Path,
    material: Vec<SourceFile>,
    cost_usd: f64,
) -> Result<Learned, EvalError> {
    let global = service.global_rules().await.map_err(failed)?;
    let known = service.known_rules(&repo_key(repo)).await.map_err(failed)?;
    let rules = known.map(|book| book.rules).unwrap_or_default();
    Ok(Learned {
        rules: rules
            .into_iter()
            .filter(|rule| rule.status != RuleStatus::Rejected)
            .map(|rule| learned_rule(rule, &global))
            .collect(),
        files: material.into_iter().map(|file| CodeFile { path: file.path, content: file.content }).collect(),
        cost_usd,
    })
}

impl RuleLearner for RulebookLearner {
    fn learn<'a>(&'a self, repo: &'a Path) -> BoxFuture<'a, Result<Learned, EvalError>> {
        Box::pin(async move {
            let meter = UsageMeter::default();
            let service = self.service(&meter)?;
            let built = service.learn(repo).await.map_err(failed)?;
            learned(&service, repo, built.material, meter.cost_usd()).await
        })
    }

    fn current<'a>(&'a self, repo: &'a Path) -> BoxFuture<'a, Result<Learned, EvalError>> {
        Box::pin(async move {
            let service = self.service(&UsageMeter::default())?;
            let material = service.material(repo).await.map_err(failed)?;
            learned(&service, repo, material, 0.0).await
        })
    }

    fn built_at<'a>(&'a self, repo: &'a Path) -> BoxFuture<'a, Result<Option<DateTime<Utc>>, EvalError>> {
        Box::pin(async move {
            let service = self.service(&UsageMeter::default())?;
            let book = service.load(&repo_key(repo)).await.map_err(failed)?;
            Ok(book.filter(|book| !book.fingerprint.is_empty()).map(|book| book.created_at))
        })
    }
}

struct ServerLearnEnvironment {
    context: Arc<AppContext>,
}

impl LearnEnvironment for ServerLearnEnvironment {
    fn repos(&self) -> BoxFuture<'_, Result<Vec<BaseRepo>, EvalError>> {
        Box::pin(async move {
            let repos = repo_source(&self.context).list().await.map_err(|e| EvalError::Storage(e.to_string()))?;
            Ok(repos.into_iter().map(|repo| BaseRepo { name: repo.name, path: repo.path }).collect())
        })
    }

    fn model(&self) -> Result<Arc<dyn RuleCaseModel>, EvalError> {
        let llm = self.context.server().llm;
        let model = self
            .context
            .structured_model(&llm.model, llm.effort.as_str())
            .map_err(|e| EvalError::Runner(e.to_string()))?;
        Ok(Arc::new(ClaudeRuleCaseModel::new(model)))
    }

    fn store(&self, repo_name: &str) -> Arc<dyn LearnedCaseStore> {
        Arc::new(FsRuleCaseStore::new(&self.context.paths.data_dir.join(BASES_DIR), repo_name))
    }

    fn is_automatic(&self) -> bool {
        self.context.server().learn.auto_cases
    }
}

pub fn learn_service(context: Arc<AppContext>) -> Arc<LearnFromRepo> {
    Arc::new(LearnFromRepo::new(
        Arc::new(RulebookLearner { context: context.clone() }),
        Arc::new(ServerLearnEnvironment { context }),
        Arc::new(Utc::now),
    ))
}

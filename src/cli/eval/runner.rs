use std::sync::Arc;

use anyhow::{Context, Result};
use futures::future::BoxFuture;

use crate::adapters::GitScenarioSnapshots;
use crate::cli::agents::{apply_agent_policy, build_agents, effort_name};
use crate::cli::pipeline::{AppContext, HISTORY_DB_FILE};
use qgate_eval::application::{CurrentProvenance, EvalError, RepoModel, RepoModels, ReviewJob, ReviewRunner};
use qgate_history::application::RunProvenance;
use qgate_review::application::{AgentRun, NoProgress, ReviewChanges, ReviewReport, ReviewSettings};
use qgate_review::infrastructure::callers::CallgraphCallers;
use qgate_review::infrastructure::check_runner::ProcessCheckRunner;
use qgate_review::infrastructure::claude::{ClaudeAuditor, ClaudeReviewer};
use qgate_review::infrastructure::local_git::{DiffTarget, LocalGit};
use qgate_review::infrastructure::snapshot::export_commit;
use qgate_settings::application::Config;
use qgate_watch::application::ports::RepoSource;

pub struct CliReviewRunner {
    context: Arc<AppContext>,
    config: Config,
}

impl CliReviewRunner {
    pub fn new(context: Arc<AppContext>, config: Config) -> Self {
        Self { context, config }
    }
}

impl ReviewRunner for CliReviewRunner {
    fn run<'a>(&'a self, job: &'a ReviewJob) -> BoxFuture<'a, Result<ReviewReport, EvalError>> {
        Box::pin(async move {
            review(&self.context, &self.config, job).await.map_err(|e| EvalError::Runner(format!("{e:#}")))
        })
    }
}

pub struct ContextProvenance {
    context: Arc<AppContext>,
}

impl ContextProvenance {
    pub fn new(context: Arc<AppContext>) -> Self {
        Self { context }
    }
}

impl CurrentProvenance for ContextProvenance {
    fn current<'a>(&'a self) -> BoxFuture<'a, RunProvenance> {
        Box::pin(async move { self.context.provenance(&self.context.server().llm.model).await })
    }
}

pub struct RegisteredRepoModels<S> {
    repos: Arc<S>,
    context: Arc<AppContext>,
}

impl<S> RegisteredRepoModels<S> {
    pub fn new(repos: Arc<S>, context: Arc<AppContext>) -> Self {
        Self { repos, context }
    }
}

impl<S: RepoSource> RepoModels for RegisteredRepoModels<S> {
    fn list<'a>(&'a self) -> BoxFuture<'a, Vec<RepoModel>> {
        Box::pin(async move {
            let Ok(repos) = self.repos.list().await else { return Vec::new() };
            let Ok(effective) = self.context.effective() else { return Vec::new() };
            repos
                .into_iter()
                .map(|repo| RepoModel { repo: repo.name, model: effective.review.llm.model.clone() })
                .collect()
        })
    }
}

async fn review(context: &Arc<AppContext>, config: &Config, job: &ReviewJob) -> Result<ReviewReport> {
    let target = DiffTarget::Range { base: job.base.clone(), head: job.head.clone() };
    let server = context.server();
    let (exec, work_dir) = (context.exec_backend(), context.work_dir());
    let (model, effort) = (&config.llm.model, config.llm.effort.as_str());
    let settings = ReviewSettings {
        ignore_patterns: config.ignore_patterns(),
        max_file_bytes: config.max_file_bytes(),
        concurrency: config.llm.concurrency,
        gate: apply_agent_policy(config.gate_policy(), &server),
        ..ReviewSettings::default()
    };
    let source = LocalGit::new(job.repo.clone(), target)?;
    let reviewer = ClaudeReviewer::new(context.structured_model(model, effort)?);
    let mut use_case =
        ReviewChanges::new(source, reviewer, ProcessCheckRunner::new(job.repo.clone(), exec.clone()), settings)?
            .with_callers(Arc::new(CallgraphCallers::new(job.repo.clone())));
    if config.llm.audit_findings {
        let (audit_model, audit_effort) = config.llm.auditor();
        let auditor = ClaudeAuditor::new(context.structured_model(audit_model, audit_effort.as_str())?);
        use_case = use_case.with_auditor(Arc::new(auditor));
    }
    if !job.with_tests {
        return Ok(use_case
            .execute_with_agents(job.requirements.clone(), job.ticket.clone(), None, &NoProgress)
            .await?);
    }

    let mut tests_only = server.clone();
    tests_only.agents.enabled = true;
    tests_only.agents.tests.enabled = true;
    tests_only.agents.ticket_analyst.enabled = true;
    tests_only.agents.ticket_analyst.use_description = false;
    tests_only.agents.architecture.enabled = false;
    tests_only.figma.enabled = false;
    let agent_model = context.structured_model(&server.agents.model, effort_name(&server))?;
    let claude_cli = if context.model_override.is_some() {
        Some(context.cli_config(&server.agents.model, effort_name(&server)))
    } else {
        context
            .cli_provider
            .resolve(qgate_clis::CliKind::Claude)
            .ok()
            .map(|p| context.cli_config_with_pin(&server.agents.model, effort_name(&server), Some(&p)))
    };
    let agents = build_agents(
        &tests_only,
        agent_model,
        claude_cli.as_ref(),
        &context.paths.data_dir.join(HISTORY_DB_FILE),
        context.store.as_ref(),
        exec,
        Arc::new(GitScenarioSnapshots::new(work_dir.clone())),
    )?
    .context("the test agent could not be built")?;
    let snapshot = export_commit(&job.repo, &job.head, &work_dir).await?;
    let run = AgentRun {
        suite: &agents.suite,
        ticket: job.ticket.as_ref(),
        commit: &job.head,
        repo_root: &job.repo,
        snapshot_root: Some(snapshot.path()),
    };
    let mut report =
        use_case.execute_with_agents(job.requirements.clone(), job.ticket.clone(), Some(run), &NoProgress).await?;
    let spent = agents.meter.cost_usd();
    if let Some(agent_report) = report.agents.as_mut() {
        agent_report.cost_usd = Some(spent);
        agent_report.notes.extend(agents.notes.iter().cloned());
    }
    report.estimated_cost_usd = Some(report.estimated_cost_usd.unwrap_or(0.0) + spent);
    Ok(report)
}

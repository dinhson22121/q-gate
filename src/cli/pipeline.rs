use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::Utc;

use super::agents::{apply_agent_policy, build_agents, effort_name};
use super::caching::{ReviewCache, cache_tags, wrap_test_agent};
use super::clis_wiring::{NO_PROVIDER_READY_REASON, build_cli_manager, cli_kind_for};
use super::evidence_runner::{EvidenceRunner, evidence_runner};
use super::fingerprint::{current_provenance, prompt_hash, provenance_for};
use super::tickets::{TicketLoad, load_ticket_context};
use crate::adapters::{
    GitScenarioSnapshots, StoredFeedback, StoredHumanVerifications, StoredModelEvals, languages_from_settings,
    rulebook_boundaries,
};
use qgate_cache::application::NoCacheTrailer;
use qgate_changeover::application::RunActivity;
use qgate_clis::{CliError, CliKind, CliManager, CliPathProvider, PinnedCli};
use qgate_conventions::application::{effective_rulebook, repo_key};
use qgate_conventions::infrastructure::SqliteRulebookStore;
use qgate_egress::application::{BlockedHostsSource, ListBlockedHosts};
use qgate_egress::infrastructure::{ExchangeDir, exchange_dir};
use qgate_eval::application::EvalStore;
use qgate_eval::infrastructure::SqliteEvalStore;
use qgate_feedback::application::{CriterionVerifications, FeedbackService};
use qgate_feedback::infrastructure::SqliteFeedbackStore;
use qgate_handoff::application::{RunMeta as HandoffRunMeta, render_review_markdown};
use qgate_handoff::domain::{BlockingRules, HandoffInput, RunMeta as HandoffMeta};
use qgate_handoff::{ExportReview, FsReviewFileSink};
use qgate_history::application::{RecordRun, ReviewRun, RunProvenance, RunRepository, RunStatus, Trigger};
use qgate_history::infrastructure::SqliteRunRepository;
use qgate_llm::{AgyCliModel, AgyConfig, CliClient, CliConfig, LlmError, StructuredModel};
use qgate_review::application::redaction::redact_report;
use qgate_review::application::work_in_progress::subject_marks_in_progress;
use qgate_review::application::{
    AgentPlan, AgentRun, CachingCodeReviewer, GateStamp, IncludedCommit, ProbeMemo, Requirements, ReviewChanges,
    ReviewPreflight, ReviewProgress, ReviewReport, ReviewSettings, RunSupplementaryChecks, SettingsStamp,
    SupplementarySettings, TicketContext,
};
use qgate_review::infrastructure::callers::CallgraphCallers;
use qgate_review::infrastructure::check_runner::ProcessCheckRunner;
use qgate_review::infrastructure::claude::{ClaudeAuditor, ClaudeReviewer, prompt_fingerprint};
use qgate_review::infrastructure::claude_preflight::ClaudePreflight;
use qgate_review::infrastructure::commit_snapshots::GitCommitSnapshots;
use qgate_review::infrastructure::guidelines::load_guidelines;
use qgate_review::infrastructure::local_git::{DiffTarget, LocalGit};
use qgate_review::infrastructure::snapshot::{commit_messages, export_commit};
use qgate_review::infrastructure::tool_checks::{GitCommitChanges, QualityTools, RegressionTools};
use qgate_review::infrastructure::working_tree_snapshot::export_working_tree;
use qgate_sandbox::application::ExecBackend;
use qgate_sandbox::infrastructure::{backend_from_env, work_dir};
use qgate_settings::application::{
    Config, CredentialName, CredentialStore, EffectiveConfig, EnvLookup, LlmProvider, LoadEffectiveSettings,
    ResolveEffectiveConfig, Secret, ServerConfig, ServerConfigStore, SettingsDeps, SharedServerConfig,
};
use qgate_settings::infrastructure::{
    AppPaths, SqliteServerConfigStore, TomlSeedSource, default_store, process_env, resolve_credential,
};
use qgate_tickets::application::{InferCriteria, LoadOptions, LoadedTickets, TicketCache};
use qgate_tickets::domain::extract_implemented_keys;
use qgate_tickets::infrastructure::SqliteTicketCache;

pub(super) const HISTORY_DB_FILE: &str = "qgate.db";
const MAX_GUIDELINE_BYTES: usize = 20 * 1024;
const DEFAULT_DASHBOARD_PORT: u16 = 3690;
const ENV_CLAUDE_OAUTH_TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";
const ENV_ANTHROPIC_API_KEY: &str = "ANTHROPIC_API_KEY";

pub struct AppContext {
    pub paths: AppPaths,
    pub server: SharedServerConfig,
    pub store: Arc<dyn CredentialStore>,
    pub settings_store: Arc<dyn ServerConfigStore>,
    pub env: EnvLookup,
    pub model_override: Option<Arc<dyn StructuredModel>>,
    pub activity: Arc<RunActivity>,
    pub clis: Arc<CliManager>,
    pub cli_provider: Arc<dyn CliPathProvider>,
    pub probe_memo: Arc<ProbeMemo>,
    pub runner_gate: Arc<tokio::sync::RwLock<()>>,
    settings: OnceLock<Arc<SettingsDeps>>,
}

impl AppContext {
    pub fn new(
        paths: AppPaths,
        server: SharedServerConfig,
        store: Arc<dyn CredentialStore>,
        settings_store: Arc<dyn ServerConfigStore>,
        env: EnvLookup,
    ) -> Self {
        let activity = RunActivity::new();
        let clis = build_cli_manager(&paths.data_dir, server.clone(), activity.clone());
        let cli_provider: Arc<dyn CliPathProvider> = clis.clone();
        Self {
            paths,
            server,
            store,
            settings_store,
            env,
            model_override: None,
            activity,
            clis,
            cli_provider,
            probe_memo: Arc::default(),
            runner_gate: Arc::new(tokio::sync::RwLock::new(())),
            settings: OnceLock::new(),
        }
    }

    pub fn load() -> Result<Self> {
        let paths = AppPaths::discover()?;
        let env = process_env();
        let db = paths.data_dir.join(HISTORY_DB_FILE);
        let settings_store: Arc<dyn ServerConfigStore> = Arc::new(
            SqliteServerConfigStore::open(&db).with_context(|| format!("cannot open settings in {}", db.display()))?,
        );
        let seed = Arc::new(TomlSeedSource::from_paths(&paths));
        let server = LoadEffectiveSettings::new(settings_store.clone(), seed, env.clone()).execute()?;
        let store: Arc<dyn CredentialStore> = Arc::from(default_store(&paths));
        Ok(Self::new(paths, Arc::new(RwLock::new(server)), store, settings_store, env))
    }

    pub fn settings_deps(&self) -> Arc<SettingsDeps> {
        self.settings
            .get_or_init(|| {
                let db = self.paths.data_dir.join(HISTORY_DB_FILE);
                let open_evals = move || SqliteEvalStore::open(&db).map(|store| Arc::new(store) as Arc<dyn EvalStore>);
                let deps = SettingsDeps::new(
                    self.settings_store.clone(),
                    self.store.clone(),
                    self.server.clone(),
                    self.env.clone(),
                );
                Arc::new(deps.with_model_evidence(Arc::new(StoredModelEvals::new(open_evals, prompt_hash))))
            })
            .clone()
    }

    pub fn effective(&self) -> Result<EffectiveConfig> {
        Ok(ResolveEffectiveConfig::new(&self.settings_deps()).execute()?)
    }

    pub fn server(&self) -> ServerConfig {
        match self.server.read() {
            Ok(config) => config.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    pub fn resolve_active_cli(&self) -> Result<PinnedCli, CliError> {
        let kind = cli_kind_for(self.server().llm.provider);
        self.cli_provider.resolve(kind)
    }

    pub fn structured_model(&self, model: &str, effort: &str) -> Result<Arc<dyn StructuredModel>, LlmError> {
        self.structured_model_with_pin(model, effort, None)
    }

    pub fn structured_model_with_pin(
        &self,
        model: &str,
        effort: &str,
        pinned: Option<&PinnedCli>,
    ) -> Result<Arc<dyn StructuredModel>, LlmError> {
        if let Some(model) = &self.model_override {
            return Ok(model.clone());
        }
        let llm = self.server().llm;
        let resolved;
        let active = match pinned {
            Some(p) => p,
            None => {
                resolved = self.resolve_active_cli().map_err(|err| match err {
                    CliError::NotReady(_) => LlmError::Unavailable(NO_PROVIDER_READY_REASON.into()),
                    other => LlmError::Unavailable(other.to_string()),
                })?;
                &resolved
            }
        };
        match llm.provider {
            LlmProvider::Claude => Ok(Arc::new(CliClient::new(self.cli_config_with_pin(model, effort, Some(active)))?)),
            LlmProvider::Agy => Ok(Arc::new(AgyCliModel::new(self.agy_config_with_pin(&llm.agy_model, Some(active)))?)),
        }
    }

    pub fn agy_config(&self, model: &str) -> AgyConfig {
        self.agy_config_with_pin(model, None)
    }

    pub fn agy_config_with_pin(&self, model: &str, pinned: Option<&PinnedCli>) -> AgyConfig {
        let llm = self.server().llm;
        let agy_bin = pinned
            .filter(|p| p.cli == CliKind::Agy)
            .map(|p| p.binary_path.clone())
            .or_else(|| self.cli_provider.resolve(CliKind::Agy).ok().map(|p| p.binary_path))
            .unwrap_or_else(|| {
                if llm.agy_bin.trim().is_empty() { PathBuf::from("agy") } else { PathBuf::from(llm.agy_bin) }
            });
        AgyConfig {
            agy_bin,
            model: model.into(),
            timeout: Duration::from_secs(llm.timeout_secs),
            work_dir: Some(self.paths.data_dir.join("agy-work")),
        }
    }

    pub async fn provenance(&self, model: &str) -> RunProvenance {
        if let Ok(pinned) = self.resolve_active_cli() {
            return provenance_for(model, pinned.cli.as_str(), &pinned.version);
        }
        let llm = self.server().llm;
        let cli = cli_kind_for(llm.provider);
        let bin = match cli {
            CliKind::Claude => self.cli_config(model, "").claude_bin,
            CliKind::Agy => self.agy_config(model).agy_bin,
        };
        current_provenance(model, cli.as_str(), &bin).await
    }

    pub fn cli_config(&self, model: &str, effort: &str) -> CliConfig {
        self.cli_config_with_pin(model, effort, None)
    }

    pub fn cli_config_with_pin(&self, model: &str, effort: &str, pinned: Option<&PinnedCli>) -> CliConfig {
        let llm = self.server().llm;
        let claude_bin = pinned
            .filter(|p| p.cli == CliKind::Claude)
            .map(|p| p.binary_path.clone())
            .or_else(|| self.cli_provider.resolve(CliKind::Claude).ok().map(|p| p.binary_path))
            .unwrap_or_else(|| {
                if llm.claude_bin.trim().is_empty() { PathBuf::from("claude") } else { PathBuf::from(llm.claude_bin) }
            });
        CliConfig {
            claude_bin,
            model: model.into(),
            effort: effort.into(),
            timeout: Duration::from_secs(llm.timeout_secs),
        }
    }

    pub fn exec_backend(&self) -> Arc<dyn ExecBackend> {
        Arc::new(GatedExecBackend { inner: self.raw_exec_backend(), gate: self.runner_gate.clone() })
    }

    fn raw_exec_backend(&self) -> Arc<dyn ExecBackend> {
        backend_from_env(|name| (self.env)(name))
    }

    pub fn evidence_runner(&self) -> EvidenceRunner {
        evidence_runner(|name| (self.env)(name), self.work_dir())
    }

    pub fn egress_dir(&self) -> Option<ExchangeDir> {
        exchange_dir(|name| (self.env)(name))
    }

    pub fn blocked_hosts(&self) -> ListBlockedHosts {
        ListBlockedHosts::new(self.egress_dir().map(|dir| Arc::new(dir) as Arc<dyn BlockedHostsSource>))
    }

    pub fn work_dir(&self) -> PathBuf {
        work_dir(|name| (self.env)(name), &self.paths.data_dir)
    }

    pub fn open_history(&self) -> Result<Arc<dyn RunRepository>> {
        let path = self.paths.data_dir.join(HISTORY_DB_FILE);
        let repository = SqliteRunRepository::open(&path)
            .with_context(|| format!("cannot open history database {}", path.display()))?;
        Ok(Arc::new(repository))
    }
}

pub struct ReviewRequest {
    pub repo_root: PathBuf,
    pub target: DiffTarget,
    pub trigger: Trigger,
    pub explicit_ticket: Option<String>,
    pub branch: Option<String>,
    pub ticket_in_progress: bool,
    pub included_commits: Vec<IncludedCommit>,
}

pub struct ReviewOutcome {
    pub report: ReviewReport,
    pub config: Config,
    pub ticket_note: Option<String>,
    pub run_id: Option<i64>,
}

struct RunMeta {
    repo_name: String,
    commit: Option<String>,
    branch: Option<String>,
    commit_messages: Vec<String>,
    detected_ticket: Option<String>,
}

pub struct ReviewPipeline {
    context: Arc<AppContext>,
    history: Option<Arc<dyn RunRepository>>,
}

impl ReviewPipeline {
    pub fn new(context: Arc<AppContext>, history: Option<Arc<dyn RunRepository>>) -> Self {
        Self { context, history }
    }

    pub async fn run(&self, request: &ReviewRequest, progress: &dyn ReviewProgress) -> Result<ReviewOutcome> {
        let _admitted = self.context.activity.begin().await;
        let meta = collect_meta(request).await;
        let effective = self.context.effective();
        let pinned = if self.context.model_override.is_some() {
            Ok(None)
        } else {
            match self.context.resolve_active_cli() {
                Ok(p) => Ok(Some(p)),
                Err(CliError::NotReady(_)) => Err(anyhow::anyhow!("{NO_PROVIDER_READY_REASON}")),
                Err(e) => Err(anyhow::anyhow!("{e}")),
            }
        };
        let claude_pin = if self.context.model_override.is_some() {
            None
        } else if let Ok(Some(ref p)) = pinned
            && p.cli == CliKind::Claude
        {
            Some(p.clone())
        } else if pinned.is_ok() {
            self.context.cli_provider.resolve(CliKind::Claude).ok()
        } else {
            None
        };
        let result = match (&effective, &pinned) {
            (Ok(effective), Ok(pinned)) => {
                self.review(request, &meta, effective, pinned.as_ref(), claude_pin.as_ref(), progress).await
            }
            (Err(e), _) => Err(anyhow::anyhow!("cannot resolve the settings: {e:#}")),
            (_, Err(e)) => Err(anyhow::anyhow!("{e:#}")),
        };
        let provenance = match &pinned {
            Ok(p) => self.provenance(&effective, &result, p.as_ref()).await,
            Err(_) => None,
        };
        let run_id = self.record(request, &meta, &result, provenance).await;
        if let (Ok(outcome), Ok(effective)) = (&result, &effective) {
            self.export(&meta, outcome, &effective.server, run_id);
        }
        result.map(|outcome| ReviewOutcome { run_id, ..outcome })
    }

    fn export(&self, meta: &RunMeta, outcome: &ReviewOutcome, server: &ServerConfig, run_id: Option<i64>) {
        let Some(commit) = meta.commit.clone() else { return };
        let sink = match FsReviewFileSink::new(&server.output.dir) {
            Ok(sink) => sink,
            Err(e) => {
                eprintln!("qgate: warning: cannot write review files: {e}");
                return;
            }
        };
        let export = match ExportReview::new(Arc::new(sink), &server.output) {
            Ok(export) => export,
            Err(e) => {
                eprintln!("qgate: warning: invalid output.path_template: {e}");
                return;
            }
        };
        let policy = apply_agent_policy(outcome.config.gate_policy(), server);
        let port = server.dashboard.bind_addr().map(|a| a.port()).unwrap_or(DEFAULT_DASHBOARD_PORT);
        let input = HandoffInput {
            meta: HandoffMeta {
                repo: meta.repo_name.clone(),
                branch: meta.branch.clone(),
                commit,
                ticket_keys: outcome.report.ticket.as_ref().map(|t| t.keys.clone()).unwrap_or_default(),
                reviewed_at: Utc::now(),
                run_id,
                dashboard_url: Some(format!("http://localhost:{port}")),
            },
            report: &outcome.report,
            rules: BlockingRules::from(&policy),
        };
        let result = export.execute(&input);
        for error in &result.errors {
            eprintln!("qgate: warning: review file: {error}");
        }
    }

    async fn review(
        &self,
        request: &ReviewRequest,
        meta: &RunMeta,
        effective: &EffectiveConfig,
        pinned: Option<&PinnedCli>,
        claude_pin: Option<&PinnedCli>,
        progress: &dyn ReviewProgress,
    ) -> Result<ReviewOutcome> {
        let started_at = Utc::now().timestamp();
        let root = &request.repo_root;
        let config = effective.review.clone();
        let server = effective.server.clone();
        let review_model = config.llm.active_model().to_owned();
        let agent_model = self.context.structured_model_with_pin(&server.agents.model, effort_name(&server), pinned)?;
        let preflight = ReviewPreflight::new(Arc::new(ClaudePreflight::new(
            self.context.structured_model_with_pin(&review_model, config.llm.effort.as_str(), pinned)?,
            &review_model,
        )))
        .with_probe_memo(self.context.probe_memo.clone());
        preflight.ensure_available().await?;
        let db = self.context.paths.data_dir.join(HISTORY_DB_FILE);
        let (exec, work_dir) = (self.context.exec_backend(), self.context.work_dir());
        let includes_working_tree = matches!(request.target, DiffTarget::Base(_) | DiffTarget::WorkingTree);
        let snapshots = GitScenarioSnapshots::new(work_dir.clone());
        let snapshots = Arc::new(if includes_working_tree { snapshots.including_working_tree() } else { snapshots });
        let cache = ReviewCache::open(&db, NoCacheTrailer::is_in(&meta.commit_messages));
        let ids = Arc::new(LocalGit::new(root.clone(), request.target.clone())?);
        let test_agent_cli = if self.context.model_override.is_some() {
            Some(self.context.cli_config(&server.agents.model, effort_name(&server)))
        } else {
            claude_pin.map(|p| self.context.cli_config_with_pin(&server.agents.model, effort_name(&server), Some(p)))
        };
        let mut agents = build_agents(
            &server,
            agent_model,
            test_agent_cli.as_ref(),
            &db,
            self.context.store.as_ref(),
            exec.clone(),
            snapshots,
        )?;
        if let Some(agents) = agents.as_mut() {
            let agent_tags = cache_tags(
                &server.agents.model,
                effort_name(&server),
                qgate_testing::application::prompt_fingerprint(),
                claude_pin.or(pinned),
            );
            wrap_test_agent(&mut agents.suite, &cache, ids.clone(), agent_tags, includes_working_tree);
        }
        let inferrer = agents.as_ref().and_then(|a| a.criteria.clone());
        let (requirements, ticket, ticket_notes) =
            self.tickets(&config, &server, request, meta, &db, inferrer.as_deref()).await;
        let ticket_note = (!ticket_notes.is_empty()).then(|| ticket_notes.join("; "));
        let guidelines =
            load_guidelines(root, &config.review.guideline_files, &config.review.guidelines, MAX_GUIDELINE_BYTES).await;
        let checks = if server.watch.run_repo_checks { config.check_specs() } else { Vec::new() };
        let plan = AgentPlan {
            agents_enabled: agents.is_some(),
            scenarios: server.agents.tests.max_scenarios as usize,
            tests_enabled: server.agents.tests.enabled,
            architecture_enabled: server.agents.architecture.enabled,
        };
        let ignore_patterns = config.ignore_patterns();
        preflight.log_estimate(ids.as_ref(), plan, requirements.as_ref(), &guidelines, &ignore_patterns).await;

        let snapshot = match &request.target {
            DiffTarget::Commit(sha)
            | DiffTarget::Range { head: sha, .. }
            | DiffTarget::TicketRange { head: sha, .. } => Some(export_commit(root, sha, &work_dir).await?),
            DiffTarget::Base(_) | DiffTarget::WorkingTree => match export_working_tree(root, &work_dir).await {
                Ok(snapshot) => Some(snapshot),
                Err(e) => {
                    eprintln!(
                        "qgate: warning: cannot snapshot the working tree; generated tests and regression checks are skipped: {e:#}"
                    );
                    None
                }
            },
        };
        let checks_root = snapshot.as_ref().map_or_else(|| root.clone(), |s| s.path().to_path_buf());

        let review_effort = config.llm.effort.as_str();
        let reviewer_tags = cache_tags(&review_model, review_effort, prompt_fingerprint(), pinned);
        let reviewer = CachingCodeReviewer::new(
            ClaudeReviewer::new(self.context.structured_model_with_pin(&review_model, review_effort, pinned)?),
            cache.cache.clone(),
            reviewer_tags,
            cache.no_cache,
        );
        let in_progress = request.ticket_in_progress || ticket_in_progress_from_range(&request.target, meta);
        let policy = apply_agent_policy(config.gate_policy(), &server);
        let settings = ReviewSettings {
            ignore_patterns,
            max_file_bytes: config.max_file_bytes(),
            concurrency: config.llm.concurrency,
            guidelines,
            gate: policy.clone(),
            checks,
            block_acceptance: !in_progress,
            ..ReviewSettings::default()
        };
        let mut use_case = ReviewChanges::new(
            ids.as_ref().clone(),
            reviewer,
            ProcessCheckRunner::new(checks_root.clone(), exec.clone()),
            settings,
        )?;
        if config.llm.audit_findings {
            let (audit_model, audit_effort) = config.llm.auditor();
            let auditor = ClaudeAuditor::new(self.context.structured_model_with_pin(
                audit_model,
                audit_effort.as_str(),
                pinned,
            )?);
            use_case = use_case.with_auditor(Arc::new(auditor));
        }
        use_case = use_case.with_callers(Arc::new(CallgraphCallers::new(checks_root)));
        match SqliteFeedbackStore::open(&db) {
            Ok(store) => {
                let store = Arc::new(store);
                let service = Arc::new(FeedbackService::new(store.clone()));
                let criteria = Arc::new(CriterionVerifications::new(store));
                use_case = use_case
                    .with_feedback(Arc::new(StoredFeedback::new(service, repo_key(root))))
                    .with_human_verifications(Arc::new(StoredHumanVerifications::new(criteria, repo_key(root))));
            }
            Err(e) => eprintln!("qgate: warning: feedback not applied: {e}"),
        }
        let commit = meta.commit.clone().unwrap_or_default();
        let agent_run = agents.as_ref().map(|a| AgentRun {
            suite: &a.suite,
            ticket: ticket.as_ref(),
            commit: &commit,
            repo_root: root,
            snapshot_root: snapshot.as_ref().map(|s| s.path()),
        });
        let mut report = use_case.execute_with_agents(requirements, ticket.clone(), agent_run, progress).await?;
        report.included_commits = request.included_commits.clone();
        report.settings = Some(SettingsStamp { version: effective.settings_version, gate: GateStamp::from(&policy) });
        if let Some(agents) = &agents {
            preflight.settle_agent_spend(&mut report, agents.meter.cost_usd(), &agents.notes)?;
        }
        if let Some(snapshot) = snapshot.as_ref() {
            let supplementary = self.supplementary_checks(request, &server, &db, &work_dir, &exec, &cache)?;
            supplementary.execute(snapshot.path(), &mut report, policy, in_progress).await;
        }
        report.notes.extend(self.context.blocked_hosts().note_since(started_at));
        self.redact(&mut report);
        Ok(ReviewOutcome { report, config, ticket_note, run_id: None })
    }

    fn supplementary_checks(
        &self,
        request: &ReviewRequest,
        server: &ServerConfig,
        db: &Path,
        work_dir: &Path,
        exec: &Arc<dyn ExecBackend>,
        cache: &ReviewCache,
    ) -> Result<RunSupplementaryChecks> {
        let languages = languages_from_settings(&server.agents.tests.languages);
        let rulebook =
            SqliteRulebookStore::open(db).and_then(|store| effective_rulebook(&store, &repo_key(&request.repo_root)));
        let boundaries = rulebook_boundaries(rulebook, server.agents.architecture.use_inferred_rules);
        let quality = QualityTools::new(exec.clone(), &languages, boundaries, QualityTools::discover_toolchains());
        Ok(RunSupplementaryChecks::new(
            Arc::new(GitCommitChanges::new(request.repo_root.clone(), request.target.clone())?),
            Arc::new(GitCommitSnapshots::new(request.repo_root.clone(), work_dir.to_path_buf())),
            Arc::new(quality),
            Arc::new(RegressionTools::new(exec.clone(), cache.base_runs())),
            SupplementarySettings {
                quality_enabled: server.quality.enabled,
                regression_enabled: server.regression.enabled,
            },
        ))
    }

    fn redact(&self, report: &mut ReviewReport) {
        let stored: Vec<Secret> = CredentialName::ALL
            .into_iter()
            .filter_map(|name| resolve_credential(name, self.context.store.as_ref()).ok().flatten())
            .collect();
        let mut secrets: Vec<&str> = stored.iter().map(Secret::expose).collect();
        let webhook = self.context.server().notify.webhook_url;
        if !webhook.is_empty() {
            secrets.push(&webhook);
        }
        let claude_token = (self.context.env)(ENV_CLAUDE_OAUTH_TOKEN).unwrap_or_default();
        if !claude_token.is_empty() {
            secrets.push(&claude_token);
        }
        let api_key = (self.context.env)(ENV_ANTHROPIC_API_KEY).unwrap_or_default();
        if !api_key.is_empty() {
            secrets.push(&api_key);
        }
        redact_report(report, &secrets);
    }

    async fn tickets(
        &self,
        config: &Config,
        server: &ServerConfig,
        request: &ReviewRequest,
        meta: &RunMeta,
        db: &Path,
        inferrer: Option<&InferCriteria>,
    ) -> (Option<Requirements>, Option<TicketContext>, Vec<String>) {
        let jira = config.jira(&server.jira);
        let analyst = &server.agents.ticket_analyst;
        let options = LoadOptions {
            include_parent_story: analyst.include_parent_story,
            include_description: analyst.use_description,
            cache_ttl: chrono::Duration::minutes(i64::from(analyst.cache_ttl_minutes)),
            qa_link_type: Some(analyst.qa_link_type.trim().to_string()).filter(|t| !t.is_empty()),
        };
        let cache = SqliteTicketCache::open(db).ok().map(|c| Arc::new(c) as Arc<dyn TicketCache>);
        let load = load_ticket_context(
            &jira,
            &self.context.store,
            request.explicit_ticket.as_deref(),
            meta.branch.as_deref(),
            &meta.commit_messages,
            options,
            cache,
        )
        .await;
        match load {
            Ok(TicketLoad { loaded: Some(loaded), notes }) => with_criteria(loaded, notes, inferrer).await,
            Ok(TicketLoad { loaded: None, notes }) => (None, None, notes),
            Err(e) => (None, None, vec![format!("Jira: {e}")]),
        }
    }

    async fn provenance(
        &self,
        effective: &Result<EffectiveConfig>,
        result: &Result<ReviewOutcome>,
        pinned: Option<&PinnedCli>,
    ) -> Option<RunProvenance> {
        let model = match (result, effective) {
            (Ok(outcome), _) => outcome.config.llm.active_model().to_owned(),
            (Err(_), Ok(effective)) => effective.review.llm.active_model().to_owned(),
            (Err(_), Err(_)) => return None,
        };
        if let Some(p) = pinned {
            return Some(provenance_for(&model, p.cli.as_str(), &p.version));
        }
        Some(self.context.provenance(&model).await)
    }

    async fn record(
        &self,
        request: &ReviewRequest,
        meta: &RunMeta,
        result: &Result<ReviewOutcome>,
        provenance: Option<RunProvenance>,
    ) -> Option<i64> {
        let history = self.history.clone()?;
        let run = ReviewRun { provenance, ..build_run(request, meta, result) };
        let recorded = tokio::task::spawn_blocking(move || RecordRun::new(history).execute(&run))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()));
        recorded.map_err(|e| eprintln!("qgate: warning: could not save the run to history: {e}")).ok()
    }
}

async fn with_criteria(
    mut loaded: LoadedTickets,
    mut notes: Vec<String>,
    inferrer: Option<&InferCriteria>,
) -> (Option<Requirements>, Option<TicketContext>, Vec<String>) {
    for ticket in std::mem::take(&mut loaded.uncovered) {
        let inferred = match inferrer {
            Some(inferrer) => inferrer.execute(&ticket.key, &ticket.title, &ticket.description).await,
            None => Default::default(),
        };
        notes.extend(inferred.note);
        if inferred.criteria.is_empty() {
            notes.push(format!("{} has no acceptance criteria to check", ticket.key));
        }
        loaded.requirements.criteria.extend(inferred.criteria);
    }
    if loaded.requirements.criteria.is_empty() {
        return (None, Some(loaded.context), notes);
    }
    (Some(loaded.requirements), Some(loaded.context), notes)
}

fn build_run(request: &ReviewRequest, meta: &RunMeta, result: &Result<ReviewOutcome>) -> ReviewRun {
    let (status, error, report) = match result {
        Ok(outcome) => (RunStatus::of_report(&outcome.report), None, Some(outcome.report.clone())),
        Err(e) => (RunStatus::Error, Some(format!("{e:#}")), None),
    };
    let ticket_key = report
        .as_ref()
        .and_then(|r| r.requirements.as_ref())
        .map(|r| r.requirements.key.clone())
        .or_else(|| request.explicit_ticket.clone())
        .or_else(|| meta.detected_ticket.clone());
    let report_md = report.as_ref().map(|r| {
        let handoff_meta = HandoffRunMeta {
            repo: meta.repo_name.clone(),
            branch: meta.branch.clone(),
            commit: meta.commit.clone().unwrap_or_default(),
            ticket_keys: ticket_key.clone().into_iter().collect(),
            reviewed_at: Utc::now(),
            run_id: None,
            dashboard_url: None,
        };
        render_review_markdown(handoff_meta, r)
    });
    ReviewRun {
        id: 0,
        repo_path: request.repo_root.display().to_string(),
        repo_name: meta.repo_name.clone(),
        commit: meta.commit.clone(),
        base_commit: match &request.target {
            DiffTarget::Range { base, .. } | DiffTarget::TicketRange { base, .. } => Some(base.clone()),
            _ => None,
        },
        branch: meta.branch.clone(),
        ticket_key,
        trigger: request.trigger,
        created_at: Utc::now(),
        status,
        error,
        report,
        report_md,
        provenance: None,
    }
}

async fn collect_meta(request: &ReviewRequest) -> RunMeta {
    let repo_name = repo_name(&request.repo_root);
    let Ok(git) = LocalGit::new(request.repo_root.clone(), DiffTarget::WorkingTree) else {
        return RunMeta { repo_name, commit: None, branch: None, commit_messages: Vec::new(), detected_ticket: None };
    };
    let commit = match &request.target {
        DiffTarget::Commit(sha) | DiffTarget::Range { head: sha, .. } | DiffTarget::TicketRange { head: sha, .. } => {
            Some(sha.clone())
        }
        _ => git.head_commit().await.ok().flatten(),
    };
    let commit_messages = match &request.target {
        DiffTarget::Range { base, head } | DiffTarget::TicketRange { base, head, .. } => {
            commit_messages(&request.repo_root, Some(base), head).await
        }
        DiffTarget::Base(base) => commit_messages(&request.repo_root, Some(base), "HEAD").await,
        DiffTarget::Commit(sha) => commit_messages(&request.repo_root, None, sha).await,
        DiffTarget::WorkingTree => commit_messages(&request.repo_root, None, "HEAD").await,
    }
    .unwrap_or_default();
    let branch = match &request.branch {
        Some(branch) => Some(branch.clone()),
        None => git.current_branch().await.ok().flatten(),
    };
    let detected_ticket =
        extract_implemented_keys(branch.as_deref(), &commit_messages, &[]).implements.first().map(ToString::to_string);
    RunMeta { repo_name, commit, branch, commit_messages, detected_ticket }
}

fn ticket_in_progress_from_range(target: &DiffTarget, meta: &RunMeta) -> bool {
    matches!(target, DiffTarget::Range { .. } | DiffTarget::TicketRange { .. } | DiffTarget::Commit(_))
        && meta.commit_messages.first().is_some_and(|m| subject_marks_in_progress(m))
}

fn repo_name(root: &Path) -> String {
    root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned())
}

struct GatedExecBackend {
    inner: Arc<dyn ExecBackend>,
    gate: Arc<tokio::sync::RwLock<()>>,
}

impl ExecBackend for GatedExecBackend {
    fn execute(
        &self,
        request: qgate_sandbox::application::ExecRequest,
    ) -> futures::future::BoxFuture<'_, qgate_sandbox::application::ExecResult> {
        Box::pin(async move {
            let _read = self.gate.read().await;
            self.inner.execute(request).await
        })
    }
}

#[cfg(test)]
#[path = "pipeline_tests.rs"]
mod pipeline_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use qgate_review::application::{AcceptanceCriterion, ReviewError};
    use qgate_tickets::application::UncoveredTicket;

    fn loaded(criteria: Vec<AcceptanceCriterion>, description: &str) -> LoadedTickets {
        let uncovered = criteria
            .is_empty()
            .then(|| UncoveredTicket { key: "KAN-9".into(), title: "Login".into(), description: description.into() })
            .into_iter()
            .collect();
        LoadedTickets {
            requirements: Requirements { key: "KAN-9".into(), title: "Login".into(), url: None, criteria },
            context: TicketContext {
                keys: vec!["KAN-9".into()],
                description: description.into(),
                design_links: Vec::new(),
                notes: Vec::new(),
            },
            notes: Vec::new(),
            uncovered,
        }
    }

    fn inferrer(answer: serde_json::Value, dir: &tempfile::TempDir) -> (InferCriteria, Arc<qgate_llm::FakeModel>) {
        let model = Arc::new(qgate_llm::FakeModel::answering(answer));
        let cache = Arc::new(SqliteTicketCache::open(dir.path().join("q.db")).unwrap());
        let inferrer = qgate_tickets::infrastructure::ClaudeCriteriaInferrer::new(model.clone());
        (InferCriteria::new(Arc::new(inferrer), cache), model)
    }

    #[tokio::test]
    async fn a_ticket_without_written_criteria_gets_inferred_advisory_ones() {
        let dir = tempfile::tempdir().unwrap();
        let (inferrer, _) = inferrer(serde_json::json!({"criteria": ["wrong password -> Invalid credential"]}), &dir);

        let (requirements, context, notes) = with_criteria(
            loaded(vec![], "User logs in; wrong password shows Invalid credential"),
            vec![],
            Some(&inferrer),
        )
        .await;

        let criteria = requirements.unwrap().criteria;
        assert_eq!((criteria[0].id.as_str(), criteria[0].inferred), ("KAN-9/AC-I1", true));
        assert!(context.is_some());
        assert!(notes[0].contains("inferred from its description"), "{notes:?}");
    }

    #[tokio::test]
    async fn written_criteria_are_never_replaced_by_inferred_ones() {
        let dir = tempfile::tempdir().unwrap();
        let (inferrer, model) = inferrer(serde_json::json!({"criteria": ["x"]}), &dir);
        let written = vec![AcceptanceCriterion::new("KAN-9/AC-1", "login works")];

        let (requirements, _, notes) = with_criteria(loaded(written.clone(), "desc"), vec![], Some(&inferrer)).await;

        assert_eq!(requirements.unwrap().criteria, written);
        assert!(notes.is_empty());
        assert_eq!(model.call_count(), 0);
    }

    #[tokio::test]
    async fn a_ticket_without_criteria_among_tickets_with_criteria_still_gets_inferred_ones() {
        let dir = tempfile::tempdir().unwrap();
        let (inferrer, model) = inferrer(serde_json::json!({"criteria": ["valid item -> 201"]}), &dir);
        let written = vec![AcceptanceCriterion::new("KAN-6/AC-1", "traversal is rejected")];
        let mut tickets = loaded(written.clone(), "all tickets");
        tickets.uncovered = vec![
            UncoveredTicket { key: "KAN-7".into(), title: "Add item".into(), description: "POST /items saves".into() },
            UncoveredTicket { key: "KAN-8".into(), title: "Empty".into(), description: String::new() },
        ];

        let (requirements, _, notes) = with_criteria(tickets, vec![], Some(&inferrer)).await;

        let criteria = requirements.unwrap().criteria;
        assert_eq!(criteria[0], written[0]);
        assert_eq!((criteria[1].id.as_str(), criteria[1].inferred), ("KAN-7/AC-I1", true));
        assert_eq!(criteria.len(), 2);
        assert!(notes[0].starts_with("KAN-7 has no written acceptance criteria"), "{notes:?}");
        assert_eq!(notes[1], "KAN-8 has no acceptance criteria to check");
        assert_eq!(model.call_count(), 1);
    }

    #[tokio::test]
    async fn without_an_inferrer_or_anything_inferred_the_ticket_has_no_criteria_to_check() {
        let dir = tempfile::tempdir().unwrap();
        let (inferrer, _) = inferrer(serde_json::json!({"criteria": []}), &dir);

        for inferrer in [None, Some(&inferrer)] {
            let (requirements, context, notes) = with_criteria(loaded(vec![], "just context"), vec![], inferrer).await;

            assert!(requirements.is_none());
            assert!(context.is_some());
            assert_eq!(notes, vec!["KAN-9 has no acceptance criteria to check"]);
        }
    }

    fn request() -> ReviewRequest {
        ReviewRequest {
            repo_root: PathBuf::from("/repos/shop-api"),
            target: DiffTarget::Commit("abc1234".into()),
            trigger: Trigger::Commit,
            explicit_ticket: Some("SHOP-7".into()),
            branch: None,
            ticket_in_progress: false,
            included_commits: Vec::new(),
        }
    }

    fn meta() -> RunMeta {
        RunMeta {
            repo_name: "shop-api".into(),
            commit: Some("abc1234".into()),
            branch: Some("feature/SHOP-7".into()),
            commit_messages: Vec::new(),
            detected_ticket: None,
        }
    }

    #[test]
    fn failed_review_is_recorded_as_error_with_message() {
        let result: Result<ReviewOutcome> = Err(anyhow::Error::new(ReviewError::InvalidIgnorePattern {
            pattern: "a[".into(),
            reason: "unclosed".into(),
        }));
        let run = build_run(&request(), &meta(), &result);
        assert_eq!(run.status, RunStatus::Error);
        assert!(run.error.unwrap().contains("a["));
        assert!(run.report.is_none());
        assert_eq!(run.ticket_key.as_deref(), Some("SHOP-7"));
        assert_eq!(run.repo_name, "shop-api");
    }

    #[test]
    fn build_run_records_the_range_base_only_for_range_targets() {
        let base_of = |target: DiffTarget| {
            let request = ReviewRequest { target, ..request() };
            build_run(&request, &meta(), &Err(anyhow::anyhow!("boom"))).base_commit
        };
        assert_eq!(
            base_of(DiffTarget::Range { base: "main111".into(), head: "feat222".into() }).as_deref(),
            Some("main111")
        );
        assert_eq!(base_of(DiffTarget::Commit("abc1234".into())), None);
        assert_eq!(base_of(DiffTarget::Base("main".into())), None);
        assert_eq!(base_of(DiffTarget::WorkingTree), None);
    }

    #[test]
    fn repo_name_is_the_last_path_component() {
        assert_eq!(repo_name(Path::new("/repos/shop-api")), "shop-api");
    }

    #[test]
    fn in_progress_from_range_only_for_commit_and_range_targets() {
        let meta = |subject: &str| RunMeta {
            repo_name: "r".into(),
            commit: None,
            branch: None,
            commit_messages: vec![subject.into()],
            detected_ticket: None,
        };
        let range = DiffTarget::Range { base: "b".into(), head: "h".into() };
        assert!(ticket_in_progress_from_range(&range, &meta("[WIP] x")));
        assert!(ticket_in_progress_from_range(&DiffTarget::Commit("abc1234".into()), &meta("[WIP] x")));
        assert!(!ticket_in_progress_from_range(&range, &meta("done")));
        assert!(!ticket_in_progress_from_range(&DiffTarget::WorkingTree, &meta("[WIP] x")));
        assert!(!ticket_in_progress_from_range(&DiffTarget::Base("main".into()), &meta("[WIP] x")));
    }

    #[tokio::test]
    async fn gated_exec_backend_waits_while_evidence_holds_write_lock() {
        use qgate_sandbox::application::{ExecRequest, ExecResult};
        use std::sync::atomic::{AtomicBool, Ordering};

        struct RecordingBackend(Arc<AtomicBool>);
        impl ExecBackend for RecordingBackend {
            fn execute(&self, _request: ExecRequest) -> futures::future::BoxFuture<'_, ExecResult> {
                self.0.store(true, Ordering::SeqCst);
                Box::pin(async { ExecResult { exit_code: Some(0), ..ExecResult::default() } })
            }
        }

        let gate = Arc::new(tokio::sync::RwLock::new(()));
        let ran = Arc::new(AtomicBool::new(false));
        let backend = GatedExecBackend { inner: Arc::new(RecordingBackend(ran.clone())), gate: gate.clone() };

        let write_guard = gate.write().await;
        let review_task = tokio::spawn(async move {
            backend
                .execute(ExecRequest {
                    argv: vec!["true".into()],
                    cwd: PathBuf::from("/tmp"),
                    timeout_ms: 1000,
                    max_output_bytes: 1024,
                    ..ExecRequest::default()
                })
                .await
        });

        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!ran.load(Ordering::SeqCst), "review exec must block while evidence holds runner_gate");

        drop(write_guard);
        let result = review_task.await.unwrap();
        assert!(result.success());
        assert!(ran.load(Ordering::SeqCst));
    }
}

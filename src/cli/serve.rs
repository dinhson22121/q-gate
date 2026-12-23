use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result};
use futures::future::BoxFuture;
use tokio::net::TcpListener;
use tokio::sync::watch;

use super::agents::{redteam_service, rulebook_service};
use super::dashboard_url::{dashboard_url, exposure_warning};
use super::eval::ServerEvalExecutor;
use super::eval::runner::{ContextProvenance, RegisteredRepoModels};
use super::evidence_flows;
use super::learn::{LEARN_POLL_INTERVAL, learn_service};
use super::merge_watch::{MergeWatchDeps, merge_watcher};
use super::pipeline::{AppContext, ReviewPipeline, ReviewRequest};
use super::policy::policy_service;
use super::proxy::AllowlistPublisher;
use super::runtime::{
    ChangeDispatcher, LiveNotifier, LiveRepoSource, WatchRuntime, WebhookChangeNotifier, change_limits, watch_config,
};
use super::tickets::pick_testable;
use crate::adapters::{CredentialEvidenceAuthStore, RulebookGlobalRules};
use crate::cli::pipeline::HISTORY_DB_FILE;
use qgate_changeover::api::{ChangeoverApiState, router as changeover_router};
use qgate_changeover::application::ChangeoverService;
use qgate_changeover::infrastructure::SqliteJobStore;
use qgate_clis::{ClisApiState, router as clis_router};
use qgate_conventions::{RulebookApiState, router as rulebook_router};
use qgate_egress::application::GrantSink;
use qgate_egress::{EgressApiState, router as egress_router};
use qgate_eval::application::BackgroundEvalRunner;
use qgate_eval::infrastructure::SqliteEvalStore;
use qgate_eval::{EvalApiState, LearnApiState, learn_router, router as eval_router};
use qgate_evidence::application::{
    EvidenceComponentManager, EvidenceError, ManageEnvironments, RecordRuns, RetentionService, RunFlow,
    RunTicketEvidence,
};
use qgate_evidence::infrastructure::component_installer::{DEFAULT_FLOW_RUNNER_DIR, DEFAULT_INSTALLER_SCRIPT};
use qgate_evidence::infrastructure::{
    FsEvidenceFolder, SandboxFlowExecutor, ScriptComponentInstaller, SqliteEnvironmentStore, SqliteRetentionStore,
    SqliteRunStore,
};
use qgate_evidence::{EvidenceApiState, RunsApiState, router as evidence_router, runs_router as evidence_runs_router};
use qgate_feedback::application::{CriterionVerifications, FeedbackService};
use qgate_feedback::infrastructure::SqliteFeedbackStore;
use qgate_feedback::{FeedbackApiState, router as feedback_router};
use qgate_history::api::{DashboardState, serve_on_with};
use qgate_history::application::{RunRepository, Trigger};
use qgate_policy::{PolicyApiState, router as policy_router};
use qgate_redteam::api::{RedteamApiState, redteam_router};
use qgate_review::application::{IncludedCommit, NoProgress};
use qgate_review::infrastructure::local_git::{DiffTarget, ExcludedCommit, GIT_HARDENING_ARGS, GIT_HARDENING_ENV};
use qgate_review::infrastructure::snapshot::sweep_stale_snapshots;
use qgate_settings::api::{SettingsApiState, router as settings_router};
use qgate_settings::application::transfer::KeyRing;
use qgate_settings::domain::ReposConfig;
use qgate_settings::infrastructure::SqliteKeyRing;
use qgate_tickets::api::{JiraOauthApiState, TestableApiState, router as jira_oauth_router, testable_router};
use qgate_tickets::infrastructure::JiraOauthClient;
use qgate_watch::api::{ReposApiState, router as repos_router};
use qgate_watch::application::pick_ticket::{
    ListMainTickets, MainTicketList, ManualScanner, PickError, ResolveTicketScan, TicketScan,
};
use qgate_watch::application::ports::{CommitEvent, CommitReviewer, CommitVerdict, WatchError};
use qgate_watch::application::watch_commits::WatchCommits;
use qgate_watch::infrastructure::composite_registry::CompositeRegistry;
use qgate_watch::infrastructure::fs_browser::repos_root_from_env;
use qgate_watch::infrastructure::git_inspector::GitRepoInspector;
use qgate_watch::infrastructure::instance_guard::InstanceGuard;
use qgate_watch::infrastructure::main_history::GitMainHistory;
use qgate_watch::infrastructure::scan_registry::ScanRepoRegistry;
use qgate_watch::infrastructure::toml_registry::TomlRepoRegistry;
use qgate_web::ApiToken;

const LOCK_FILE: &str = "watch.lock";
const GIT_LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
pub const REPOS_FILE: &str = "repos.toml";

pub async fn serve(context: Arc<AppContext>) -> Result<()> {
    harden_process();
    let _guard = InstanceGuard::acquire(&context.paths.data_dir.join(LOCK_FILE))
        .context("another qgate service is already running")?;
    let history = context.open_history()?;
    sweep_stale_snapshots(&context.work_dir());
    if let Some(egress_dir) = context.egress_dir() {
        let _ = egress_dir.clear_grant();
    }
    let server = context.server();
    let addr = server.dashboard.bind_addr()?;
    let dashboard_link = dashboard_url(&context)?;
    if let Some(warning) = exposure_warning(&context, addr) {
        eprintln!("qgate: {warning}");
    }
    let listener = TcpListener::bind(addr).await.with_context(|| format!("cannot listen on {addr}"))?;

    let stop_tx = Arc::new(watch::channel(false).0);
    let stop_rx = stop_tx.subscribe();
    let signal_tx = stop_tx.clone();
    tokio::spawn(async move {
        wait_for_termination().await;
        let _ = signal_tx.send(true);
    });

    let hosts = server.dashboard.allowed_hosts.clone();
    let settings_deps = context.settings_deps();
    let rulebooks = rulebook_service(context.clone())?;
    let policy = policy_service(context.clone(), settings_deps.clone(), rulebooks.clone(), history.clone())?;
    let redteam = redteam_service(context.clone())?;
    let scanner: Arc<dyn ManualScanner> = Arc::new(PipelineScanner {
        context: context.clone(),
        history: history.clone(),
        running: RunningScans::default(),
    });
    let token = ApiToken::generate().context("cannot generate the dashboard API token")?;
    let state = DashboardState::with_allowed_hosts(history.clone(), server.dashboard.allowed_hosts.clone())
        .with_token(token.clone());
    let feedback_store = Arc::new(SqliteFeedbackStore::open(context.paths.data_dir.join(HISTORY_DB_FILE))?);
    let eval_store = Arc::new(SqliteEvalStore::open(context.paths.data_dir.join(HISTORY_DB_FILE))?);
    let evidence_auth = Arc::new(CredentialEvidenceAuthStore::new(settings_deps.credential_store()));
    let environment_store = Arc::new(SqliteEnvironmentStore::open(context.paths.data_dir.join(HISTORY_DB_FILE))?);
    let environments = Arc::new(ManageEnvironments::new(environment_store).with_logins(evidence_auth.clone()));
    let evidence_run_store = Arc::new(SqliteRunStore::open(context.paths.data_dir.join(HISTORY_DB_FILE))?);
    let evidence_folder = Arc::new(FsEvidenceFolder::from_env());
    let evidence_runs = Arc::new(RecordRuns::new(evidence_run_store.clone(), evidence_folder.clone()));
    let evidence_retention = Arc::new(RetentionService::new(
        Arc::new(SqliteRetentionStore::open(context.paths.data_dir.join(HISTORY_DB_FILE))?),
        evidence_run_store,
        evidence_folder,
    ));
    let flow_plans = evidence_flows::flow_plans(
        context.clone(),
        settings_deps.credential_store(),
        &context.paths.data_dir.join(HISTORY_DB_FILE),
    )?;
    sweep_evidence(&evidence_retention);
    let toolchains_dir = std::env::var_os("QGATE_TOOLCHAINS_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("/toolchains"), PathBuf::from);
    let in_container = std::env::var_os("QGATE_RUNNER_SOCKET").is_some();
    let evidence_component = EvidenceComponentManager::new(Arc::new(ScriptComponentInstaller::new(
        toolchains_dir,
        PathBuf::from(DEFAULT_INSTALLER_SCRIPT),
        PathBuf::from(DEFAULT_FLOW_RUNNER_DIR),
        in_container,
    )));
    let evidence_runner = context.evidence_runner();
    let flow_executor = Arc::new(SandboxFlowExecutor::new(
        evidence_runner.backend,
        {
            let component = evidence_component.clone();
            Arc::new(move || {
                component
                    .runtime()
                    .ok_or_else(|| EvidenceError::ComponentUnavailable("enable Evidence in Evidence page first".into()))
            })
        },
        evidence_runner.work_dir.clone(),
    ));
    let evidence_flow_runner = Arc::new(RunFlow::new(
        flow_executor,
        context.egress_dir().map(|dir| Arc::new(dir) as Arc<dyn GrantSink>),
        context.runner_gate.clone(),
        in_container,
    ));
    let evidence_ticket_runner = RunTicketEvidence::new(
        evidence_runs.clone(),
        environments.clone(),
        flow_plans.clone(),
        evidence_flow_runner,
        Some(evidence_auth.clone()),
        evidence_runner.work_dir,
    );
    let feedback = Arc::new(FeedbackService::new(feedback_store.clone()));
    let criteria = Arc::new(CriterionVerifications::new(feedback_store));
    let runtime = WatchRuntime::new(&server, context.paths.config_dir.join(REPOS_FILE));
    let merges = merge_watcher(
        context.clone(),
        runtime.clone(),
        MergeWatchDeps { history: history.clone(), feedback: feedback.clone(), eval_store: eval_store.clone() },
    );
    let learning = learn_service(context.clone());
    let db = context.paths.data_dir.join(HISTORY_DB_FILE);
    let keys: Arc<dyn KeyRing> = Arc::new(SqliteKeyRing::open(&db)?);
    let global_rules = Arc::new(RulebookGlobalRules::new(rulebooks.clone()));
    let changes = Arc::new(ChangeoverService::new(
        Arc::new(SqliteJobStore::open(&db)?),
        Arc::new(ChangeDispatcher {
            context: context.clone(),
            deps: settings_deps.clone(),
            keys: keys.clone(),
            global_rules: global_rules.clone(),
            runtime: runtime.clone(),
        }),
        Arc::new(WebhookChangeNotifier { context: context.clone() }),
        context.activity.clone(),
        Arc::new(|| chrono::Utc::now().timestamp()),
        {
            let context = context.clone();
            Arc::new(move || change_limits(&context))
        },
    ));
    changes.recover()?;
    let jira_oauth = JiraOauthApiState::new(
        Arc::new(JiraOauthClient::atlassian()?),
        settings_deps.credential_store(),
        &hosts,
        token.clone(),
    );
    let testable_context = context.clone();
    let testable_store = settings_deps.credential_store();
    let testable = TestableApiState::new(move || pick_testable(&testable_context.server().jira, &testable_store));
    let settings_page = settings_router(
        SettingsApiState::new(settings_deps, hosts.clone(), token.clone(), keys, changes.clone())
            .with_global_rules(global_rules),
    )
    .merge(jira_oauth_router(jira_oauth))
    .merge(testable_router(testable))
    .merge(changeover_router(ChangeoverApiState::new(changes.clone(), hosts.clone(), token.clone())))
    .merge(rulebook_router(RulebookApiState::new(rulebooks, hosts.clone(), token.clone())))
    .merge(repos_router(
        ReposApiState::new(
            TomlRepoRegistry::new(context.paths.config_dir.join(REPOS_FILE)),
            repos_root_from_env(),
            hosts.clone(),
            token.clone(),
        )
        .with_scanner(scanner),
    ))
    .merge(redteam_router(RedteamApiState::new(redteam, hosts.clone(), token.clone())))
    .merge(feedback_router(FeedbackApiState::new(feedback, criteria, history.clone(), hosts.clone(), token.clone())))
    .merge(evidence_router(
        EvidenceApiState::new(environments, hosts.clone(), token.clone())
            .with_component(evidence_component)
            .with_flows(flow_plans)
            .with_auth(evidence_auth)
            .with_retention(evidence_retention.clone()),
    ))
    .merge(evidence_runs_router(
        RunsApiState::new(evidence_runs, &hosts, token.clone()).with_runner(evidence_ticket_runner),
    ))
    .merge(eval_router(
        EvalApiState::new(
            eval_store,
            Arc::new(ContextProvenance::new(context.clone())),
            Arc::new(RegisteredRepoModels::new(Arc::new(repo_source(&context)), context.clone())),
            &hosts,
            token.clone(),
        )
        .with_runner(Arc::new(BackgroundEvalRunner::new(Arc::new(ServerEvalExecutor::new(context.clone()))))),
    ))
    .merge(learn_router(LearnApiState::new(learning.clone(), &hosts, token.clone())))
    .merge(egress_router(EgressApiState::new(context.blocked_hosts())))
    .merge(clis_router(ClisApiState::new(context.clis.clone(), hosts.clone(), token.clone())))
    .merge(policy_router(PolicyApiState::new(policy, hosts, token)));
    let cli_updates =
        context.clis.clone().spawn_update_loop(std::time::Duration::from_secs(24 * 60 * 60), stop_rx.clone());
    let retention_sweep = {
        let retention = evidence_retention.clone();
        let mut stop = stop_rx.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(24 * 60 * 60));
            tick.tick().await;
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        let r = retention.clone();
                        let _ = tokio::task::spawn_blocking(move || sweep_evidence(&r)).await;
                    }
                    _ = stop.changed() => break,
                }
            }
        })
    };
    let allowlist = AllowlistPublisher::new(context.clone());
    let dashboard_stop = stop_tx.clone();
    let dashboard_shutdown = stopped(stop_rx.clone());
    let dashboard = async move {
        let result = serve_on_with(listener, state, settings_page, dashboard_shutdown).await;
        let _ = dashboard_stop.send(true);
        result
    };
    let watcher = WatchCommits::new(
        GitRepoInspector::new(),
        PipelineReviewer { context: context.clone(), pipeline: ReviewPipeline::new(context.clone(), Some(history)) },
        LiveNotifier(runtime.clone()),
        LiveRepoSource(runtime.clone()),
        watch_config(&server.watch),
    )
    .with_live(runtime.live());
    println!(
        "qgate: dashboard on http://{addr} · settings on http://{addr}/settings · watching {}",
        watched_description(&server.repos)
    );
    println!("Dashboard: {dashboard_link}");
    let (dashboard_result, report, (), (), (), ()) = tokio::join!(
        dashboard,
        watcher.run(stopped(stop_rx.clone())),
        merges.run(stopped(stop_rx.clone())),
        learning.run_automatically(LEARN_POLL_INTERVAL, stopped(stop_rx.clone())),
        allowlist.run(stop_rx.clone()),
        changes.run(stopped(stop_rx))
    );
    let _ = cli_updates.await;
    let _ = retention_sweep.await;
    println!("qgate: stopped after {} review(s), {} aborted", report.reviews_completed, report.reviews_aborted);
    dashboard_result.with_context(|| format!("dashboard failed on {addr}"))
}

pub fn repo_source(context: &AppContext) -> CompositeRegistry<TomlRepoRegistry, ScanRepoRegistry> {
    imported_repo_source(&context.paths.config_dir.join(REPOS_FILE), &context.server().repos)
}

fn imported_repo_source(
    imported_file: &Path,
    repos: &ReposConfig,
) -> CompositeRegistry<TomlRepoRegistry, ScanRepoRegistry> {
    let scanned_roots = repos.scanned_roots().iter().map(PathBuf::from).collect();
    CompositeRegistry::new(
        TomlRepoRegistry::new(imported_file.to_path_buf()),
        ScanRepoRegistry::new(scanned_roots).with_max_depth(repos.scan_depth as usize),
    )
}

fn watched_description(repos: &ReposConfig) -> String {
    if repos.auto_scan {
        format!("imported repositories and every repository under {}", repos.roots.join(", "))
    } else {
        "imported repositories only".into()
    }
}

struct PipelineReviewer {
    context: Arc<AppContext>,
    pipeline: ReviewPipeline,
}

impl CommitReviewer for PipelineReviewer {
    async fn review_commit(&self, event: &CommitEvent) -> Result<CommitVerdict, WatchError> {
        let watch = self.context.effective().map_err(|e| WatchError::Config(format!("{e:#}")))?.review.watch;
        if !(watch.enabled && watch.review_on_push) {
            return Ok(CommitVerdict {
                passed: true,
                blocking_issues: 0,
                summary: "push review disabled in the settings".into(),
                run_id: None,
            });
        }
        let request = ReviewRequest {
            repo_root: event.repo.path.clone(),
            target: review_target(event),
            trigger: Trigger::Push,
            explicit_ticket: None,
            branch: event.branch.clone(),
            ticket_in_progress: false,
            included_commits: Vec::new(),
        };
        let outcome =
            self.pipeline.run(&request, &NoProgress).await.map_err(|e| WatchError::Review(format!("{e:#}")))?;
        let gate = &outcome.report.gate;
        let blocking_issues = gate.blocking.len() + gate.unmet_criteria.len() + gate.failed_checks.len();
        Ok(CommitVerdict {
            passed: gate.passed,
            blocking_issues,
            summary: summarize(&outcome.report, event.note.as_deref()),
            run_id: outcome.run_id,
        })
    }
}

#[derive(Clone, Default)]
struct RunningScans(Arc<Mutex<HashSet<PathBuf>>>);

struct RunningScan {
    scans: RunningScans,
    repo: PathBuf,
}

impl RunningScans {
    fn repos(&self) -> MutexGuard<'_, HashSet<PathBuf>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn claim(&self, repo: &Path) -> Option<RunningScan> {
        let is_free = self.repos().insert(repo.to_path_buf());
        is_free.then(|| RunningScan { scans: self.clone(), repo: repo.to_path_buf() })
    }
}

impl Drop for RunningScan {
    fn drop(&mut self) {
        self.scans.repos().remove(&self.repo);
    }
}

struct PipelineScanner {
    context: Arc<AppContext>,
    history: Arc<dyn RunRepository>,
    running: RunningScans,
}

impl PipelineScanner {
    fn main_history(&self) -> (Arc<GitMainHistory>, Vec<String>) {
        let server = self.context.server();
        let history = GitMainHistory::new(server.watch.remote, server.watch.base_branch);
        (Arc::new(history), server.jira.key_pattern_projects)
    }
}

fn manual_scan_request(repo: &Path, resolved: &TicketScan) -> ReviewRequest {
    let target = if resolved.excluded_commits.is_empty() {
        DiffTarget::Range { base: resolved.base.clone(), head: resolved.head.clone() }
    } else {
        DiffTarget::TicketRange {
            base: resolved.base.clone(),
            head: resolved.head.clone(),
            exclude: resolved
                .excluded_commits
                .iter()
                .map(|c| ExcludedCommit { parent: c.parent.clone(), sha: c.sha.clone(), subject: c.subject.clone() })
                .collect(),
        }
    };
    let included_commits = resolved
        .included_commits
        .iter()
        .map(|c| IncludedCommit {
            sha: c.sha.clone(),
            subject: c.subject.clone(),
            pr_number: c.pr_number,
            branch: c.branch.clone(),
        })
        .collect();
    ReviewRequest {
        repo_root: repo.to_path_buf(),
        target,
        trigger: Trigger::Manual,
        explicit_ticket: Some(resolved.key.clone()),
        branch: resolved.branch.clone(),
        ticket_in_progress: false,
        included_commits,
    }
}

impl ManualScanner for PipelineScanner {
    fn tickets<'a>(&'a self, repo: &'a Path, query: &'a str) -> BoxFuture<'a, Result<MainTicketList, PickError>> {
        Box::pin(async move {
            let (history, projects) = self.main_history();
            ListMainTickets::new(history, projects).execute(repo, query).await
        })
    }

    fn scan<'a>(
        &'a self,
        repo: &'a Path,
        key: &'a str,
        open_branch: Option<&'a str>,
    ) -> BoxFuture<'a, Result<TicketScan, PickError>> {
        Box::pin(async move {
            let running = self.running.claim(repo).ok_or(PickError::AlreadyRunning)?;
            let (history, projects) = self.main_history();
            let resolver = ResolveTicketScan::new(history, projects);
            let resolved = match open_branch {
                Some(branch) => resolver.execute_open(repo, key, branch).await?,
                None => resolver.execute(repo, key).await?,
            };
            let request = manual_scan_request(repo, &resolved);
            let context = self.context.clone();
            let history = self.history.clone();
            let ticket = resolved.key.clone();
            tokio::spawn(async move {
                let _running = running;
                if let Err(e) = ReviewPipeline::new(context, Some(history)).run(&request, &NoProgress).await {
                    eprintln!("qgate: manual scan of {ticket} failed: {e:#}");
                }
            });
            Ok(resolved)
        })
    }
}

fn sweep_evidence(retention: &RetentionService) {
    if let Err(e) = retention.sweep(chrono::Utc::now()) {
        eprintln!("qgate: warning: some old Evidence runs could not be deleted: {e}");
    }
}

pub(super) async fn resolve_base_target(root: &Path, context: &AppContext) -> DiffTarget {
    let head = git_rev(root, "HEAD").await;
    let configured = context.server().watch.base_branch;
    for candidate in [configured.as_str(), "origin/main", "main", "origin/master", "master"] {
        if candidate.is_empty() {
            continue;
        }
        if let Some(base) = git_rev(root, candidate).await
            && head.as_deref() != Some(base.as_str())
        {
            return DiffTarget::Base(candidate.to_string());
        }
    }
    DiffTarget::Commit(head.unwrap_or_else(|| "HEAD".into()))
}

async fn git_rev(root: &Path, rev: &str) -> Option<String> {
    if rev.starts_with('-') {
        return None;
    }
    let lookup = tokio::process::Command::new("git")
        .args(GIT_HARDENING_ARGS)
        .envs(GIT_HARDENING_ENV.iter().copied())
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--verify", "--quiet", rev])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(GIT_LOOKUP_TIMEOUT, lookup).await.ok()?.ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

fn review_target(event: &CommitEvent) -> DiffTarget {
    match &event.base {
        Some(base) => DiffTarget::Range { base: base.clone(), head: event.sha.clone() },
        None => DiffTarget::Commit(event.sha.clone()),
    }
}

fn summarize(report: &qgate_review::application::ReviewReport, note: Option<&str>) -> String {
    let prefix = note.map(|n| format!("{n}; ")).unwrap_or_default();
    format!("{prefix}{}", summarize_report(report))
}

fn summarize_report(report: &qgate_review::application::ReviewReport) -> String {
    let criteria = report
        .requirements
        .as_ref()
        .map(|r| format!(", AC {}/{} met", r.met_count(), r.assessments.len()))
        .unwrap_or_default();
    format!("{} finding(s){criteria}, {} check(s)", report.findings.len(), report.checks.len())
}

async fn stopped(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|stopped| *stopped).await;
}

fn harden_process() {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: prctl(PR_SET_DUMPABLE, 0) only changes this process's dumpable flag.
        let result = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
        if result != 0 {
            eprintln!("qgate: warning: could not mark the process non-dumpable");
        }
    }
}

pub(super) async fn wait_for_termination() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use qgate_watch::application::ports::{RepoRegistry, RepoSource};

    #[tokio::test]
    async fn stopped_resolves_after_signal() {
        let (tx, rx) = watch::channel(false);
        let waiter = tokio::spawn(stopped(rx));
        tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(2), waiter).await.unwrap().unwrap();
    }

    #[test]
    fn a_repository_has_one_manual_scan_at_a_time() {
        let scans = RunningScans::default();
        let first = scans.claim(Path::new("/repos/a")).unwrap();
        assert!(scans.claim(Path::new("/repos/a")).is_none());
        assert!(scans.claim(Path::new("/repos/b")).is_some());
        drop(first);
        assert!(scans.claim(Path::new("/repos/a")).is_some());
    }

    #[test]
    fn review_target_covers_the_whole_pushed_branch() {
        use qgate_watch::application::ports::WatchedRepo;
        let mut event = CommitEvent {
            repo: WatchedRepo::from_path(PathBuf::from("/repos/a")),
            sha: "c4".into(),
            base: Some("c1".into()),
            branch: Some("feature".into()),
            note: None,
        };
        assert_eq!(review_target(&event), DiffTarget::Range { base: "c1".into(), head: "c4".into() });
        event.base = None;
        assert_eq!(review_target(&event), DiffTarget::Commit("c4".into()));
    }

    #[test]
    fn manual_scan_reviews_the_landed_range_for_the_ticket() {
        let resolved = TicketScan {
            key: "KAN-12".into(),
            branch: Some("KAN-12-login".into()),
            base: "fork".into(),
            head: "tip".into(),
            base_ref: "origin/main".into(),
            included_commits: Vec::new(),
            excluded_commits: Vec::new(),
        };

        let request = manual_scan_request(Path::new("/repos/shop"), &resolved);

        assert_eq!(request.repo_root, PathBuf::from("/repos/shop"));
        assert_eq!(request.target, DiffTarget::Range { base: "fork".into(), head: "tip".into() });
        assert!(matches!(request.trigger, Trigger::Manual));
        assert_eq!(request.explicit_ticket.as_deref(), Some("KAN-12"));
        assert_eq!(request.branch.as_deref(), Some("KAN-12-login"));
        assert!(!request.ticket_in_progress);
    }

    #[test]
    fn summarize_prefixes_a_note_when_present() {
        let report = qgate_review::application::ReviewReport::default();
        assert!(summarize(&report, Some("no merge-base; reviewing whole branch")).starts_with("no merge-base;"));
        assert!(!summarize(&report, None).starts_with(';'));
    }

    fn init_git_repo(path: &Path) {
        std::fs::create_dir_all(path).unwrap();
        let status = std::process::Command::new("git").args(["init", "-q"]).current_dir(path).status().unwrap();
        assert!(status.success());
    }

    struct Folder {
        _dir: tempfile::TempDir,
        root: PathBuf,
        imported_file: PathBuf,
    }

    fn folder_with_imported_and_sibling_repo() -> Folder {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap().join("repos");
        init_git_repo(&root.join("imported"));
        init_git_repo(&root.join("sibling"));
        let imported_file = dir.path().join("config").join(REPOS_FILE);
        Folder { _dir: dir, root, imported_file }
    }

    async fn watched_names(folder: &Folder, auto_scan: bool) -> Vec<String> {
        let registry = TomlRepoRegistry::new(folder.imported_file.clone());
        registry.add(&folder.root.join("imported")).await.unwrap();
        let repos = ReposConfig { roots: vec![folder.root.display().to_string()], auto_scan, ..ReposConfig::default() };
        let mut names: Vec<String> = imported_repo_source(&folder.imported_file, &repos)
            .list()
            .await
            .unwrap()
            .into_iter()
            .map(|repo| repo.name)
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn a_repository_that_was_not_imported_is_never_watched_by_default() {
        let folder = folder_with_imported_and_sibling_repo();

        assert_eq!(watched_names(&folder, false).await, vec!["imported".to_string()]);
    }

    #[tokio::test]
    async fn auto_scan_also_watches_every_repository_under_the_roots() {
        let folder = folder_with_imported_and_sibling_repo();

        assert_eq!(watched_names(&folder, true).await, vec!["imported".to_string(), "sibling".to_string()]);
    }

    #[test]
    fn watched_description_says_what_is_watched() {
        let imported_only = ReposConfig::default();
        let scanning = ReposConfig { auto_scan: true, ..ReposConfig::default() };

        assert_eq!(watched_description(&imported_only), "imported repositories only");
        assert!(watched_description(&scanning).contains("/repos"));
    }
}

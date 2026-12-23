use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use anyhow::{Context, Result};
use futures::future::BoxFuture;

use super::pipeline::AppContext;
use qgate_changeover::application::{AppliedChange, ChangeApplier, ChangeLimits, ChangeNotifier};
use qgate_changeover::domain::{Job, JobKind};
use qgate_settings::application::SettingsDeps;
use qgate_settings::application::server_settings::Confirmation;
use qgate_settings::application::transfer::{ApplyImport, GlobalRulesPort, KeyRing};
use qgate_settings::domain::{RESTART_REQUIRED_FIELDS, ReposConfig, ServerConfig, ServerWatchConfig};
use qgate_watch::application::ports::{Notifier, RepoSource, WatchError, WatchedRepo};
use qgate_watch::application::watch_commits::{LiveWatchConfig, WatchConfig};
use qgate_watch::infrastructure::composite_registry::CompositeRegistry;
use qgate_watch::infrastructure::log_notifier::{LogNotifier, TeeNotifier};
use qgate_watch::infrastructure::scan_registry::ScanRepoRegistry;
use qgate_watch::infrastructure::toml_registry::TomlRepoRegistry;
use qgate_watch::infrastructure::webhook_notifier::WebhookNotifier;

struct Applied {
    watch: ServerWatchConfig,
    repos: ReposConfig,
    webhook: String,
}

pub struct WatchRuntime {
    live: LiveWatchConfig,
    applied: RwLock<Applied>,
    imported_file: PathBuf,
}

pub fn watch_config(watch: &ServerWatchConfig) -> WatchConfig {
    WatchConfig {
        poll_interval: Duration::from_secs(watch.poll_interval_secs),
        max_concurrent_reviews: watch.max_concurrent_reviews,
        remote: watch.remote.clone(),
        base_branch: watch.base_branch.clone(),
        ..WatchConfig::default()
    }
}

fn applied_from(server: &ServerConfig) -> Applied {
    Applied { watch: server.watch.clone(), repos: server.repos.clone(), webhook: server.notify.webhook_url.clone() }
}

impl WatchRuntime {
    pub fn new(server: &ServerConfig, imported_file: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            live: LiveWatchConfig::new(watch_config(&server.watch)),
            applied: RwLock::new(applied_from(server)),
            imported_file,
        })
    }

    pub fn live(&self) -> LiveWatchConfig {
        self.live.clone()
    }

    pub fn reinit(&self, server: &ServerConfig) {
        *self.applied.write().unwrap_or_else(PoisonError::into_inner) = applied_from(server);
        self.live.reinit(watch_config(&server.watch));
    }

    pub fn watch(&self) -> ServerWatchConfig {
        self.applied.read().unwrap_or_else(PoisonError::into_inner).watch.clone()
    }

    fn repos(&self) -> ReposConfig {
        self.applied.read().unwrap_or_else(PoisonError::into_inner).repos.clone()
    }

    fn webhook(&self) -> String {
        self.applied.read().unwrap_or_else(PoisonError::into_inner).webhook.clone()
    }
}

pub struct LiveRepoSource(pub Arc<WatchRuntime>);

impl RepoSource for LiveRepoSource {
    async fn list(&self) -> Result<Vec<WatchedRepo>, WatchError> {
        let repos = self.0.repos();
        let scanned_roots = repos.scanned_roots().iter().map(PathBuf::from).collect();
        CompositeRegistry::new(
            TomlRepoRegistry::new(self.0.imported_file.clone()),
            ScanRepoRegistry::new(scanned_roots).with_max_depth(repos.scan_depth as usize),
        )
        .list()
        .await
    }
}

pub enum AnyNotifier {
    Log(LogNotifier),
    LogAndWebhook(TeeNotifier<LogNotifier, WebhookNotifier>),
}

impl Notifier for AnyNotifier {
    async fn notify(&self, title: &str, body: &str) {
        match self {
            Self::Log(n) => n.notify(title, body).await,
            Self::LogAndWebhook(n) => n.notify(title, body).await,
        }
    }
}

pub fn build_notifier(webhook_url: &str) -> Result<AnyNotifier> {
    if webhook_url.trim().is_empty() {
        return Ok(AnyNotifier::Log(LogNotifier::new()));
    }
    let webhook = WebhookNotifier::new(webhook_url).context("invalid notify.webhook_url")?;
    Ok(AnyNotifier::LogAndWebhook(TeeNotifier::new(LogNotifier::new(), webhook)))
}

pub struct LiveNotifier(pub Arc<WatchRuntime>);

impl Notifier for LiveNotifier {
    async fn notify(&self, title: &str, body: &str) {
        match build_notifier(&self.0.webhook()) {
            Ok(notifier) => notifier.notify(title, body).await,
            Err(_) => LogNotifier::new().notify(title, body).await,
        }
    }
}

pub struct WebhookChangeNotifier {
    pub context: Arc<AppContext>,
}

impl ChangeNotifier for WebhookChangeNotifier {
    fn notify<'a>(&'a self, title: &'a str, body: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let url = self.context.server().notify.webhook_url;
            match build_notifier(&url) {
                Ok(notifier) => notifier.notify(title, body).await,
                Err(_) => LogNotifier::new().notify(title, body).await,
            }
        })
    }
}

pub fn change_limits(context: &AppContext) -> ChangeLimits {
    let changeover = context.server().changeover;
    ChangeLimits {
        drain_timeout_secs: changeover.drain_timeout_secs,
        restart_cooldown_secs: changeover.restart_cooldown_secs,
    }
}

pub struct ChangeDispatcher {
    pub context: Arc<AppContext>,
    pub deps: Arc<SettingsDeps>,
    pub keys: Arc<dyn KeyRing>,
    pub global_rules: Arc<dyn GlobalRulesPort>,
    pub runtime: Arc<WatchRuntime>,
}

impl ChangeDispatcher {
    async fn import(&self, job: &Job) -> Result<AppliedChange, String> {
        let confirmation = Confirmation { loosening: job.confirm_loosening, checks: job.confirm_checks };
        let applied = ApplyImport::new(&self.deps, self.keys.as_ref(), self.global_rules.as_ref())
            .execute(job.payload.as_bytes(), Some(&job.label), confirmation)
            .await
            .map_err(|e| e.to_string())?;
        Ok(AppliedChange { version: applied.version })
    }

    fn restart(&self) -> Result<AppliedChange, String> {
        self.runtime.reinit(&self.context.server());
        self.deps.rebase_applied(&RESTART_REQUIRED_FIELDS).map_err(|e| e.to_string())?;
        Ok(AppliedChange::default())
    }
}

impl ChangeApplier for ChangeDispatcher {
    fn apply<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, Result<AppliedChange, String>> {
        Box::pin(async move {
            match job.kind {
                JobKind::Import => self.import(job).await,
                JobKind::Restart => self.restart(),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qgate_settings::application::SettingsError;
    use qgate_settings::application::server_settings::{GetSettings, UpdateSettings, WebhookChange};
    use qgate_settings::application::transfer::{ExportSettings, NoopGlobalRules};
    use qgate_settings::domain::transfer::{GlobalRuleStatus, GlobalRuleTransfer};
    use qgate_settings::infrastructure::{AppPaths, FileStore, SqliteKeyRing, SqliteServerConfigStore};

    struct FailingRules;

    impl GlobalRulesPort for FailingRules {
        fn list_global_rules(&self) -> BoxFuture<'_, Result<Vec<GlobalRuleTransfer>, SettingsError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn replace_global_rules(&self, _rules: Vec<GlobalRuleTransfer>) -> BoxFuture<'_, Result<(), SettingsError>> {
            Box::pin(async { Err(SettingsError::Storage("rulebook db locked".into())) })
        }
    }

    struct Fixture {
        context: Arc<AppContext>,
        dispatcher: ChangeDispatcher,
        keys: Arc<SqliteKeyRing>,
        _dir: tempfile::TempDir,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let context = Arc::new(AppContext::new(
            AppPaths::with_dirs(dir.path().join("config"), data.clone()),
            Arc::new(RwLock::new(ServerConfig::default())),
            Arc::new(FileStore::new(dir.path().join("config/credentials.toml"))),
            Arc::new(SqliteServerConfigStore::open(data.join("qgate.db")).unwrap()),
            Arc::new(|_: &str| None),
        ));
        let deps = context.settings_deps();
        let keys = Arc::new(SqliteKeyRing::open(data.join("qgate.db")).unwrap());
        let runtime = WatchRuntime::new(&context.server(), dir.path().join("repos.toml"));
        let dispatcher = ChangeDispatcher {
            context: context.clone(),
            deps,
            keys: keys.clone(),
            global_rules: Arc::new(NoopGlobalRules),
            runtime,
        };
        Fixture { context, dispatcher, keys, _dir: dir }
    }

    fn job(kind: JobKind, payload: &str) -> Job {
        Job::pending(kind, "tester", "team.json", payload.into(), 0, 600)
    }

    #[test]
    fn notifier_uses_webhook_only_when_configured() {
        assert!(matches!(build_notifier("").unwrap(), AnyNotifier::Log(_)));
        assert!(matches!(build_notifier("https://hooks.example.com/x").unwrap(), AnyNotifier::LogAndWebhook(_)));
        assert!(build_notifier("ftp://nope").is_err());
    }

    #[test]
    fn reinit_swaps_the_live_watch_config_and_the_applied_values() {
        let mut server = ServerConfig::default();
        let runtime = WatchRuntime::new(&server, PathBuf::from("repos.toml"));
        let live = runtime.live();
        assert_eq!(live.snapshot().poll_interval, Duration::from_secs(server.watch.poll_interval_secs));

        server.watch.poll_interval_secs = 9;
        server.watch.max_concurrent_reviews = 5;
        server.watch.remote = "upstream".into();
        server.notify.webhook_url = "https://hooks.example.com/x".into();
        runtime.reinit(&server);

        let snapshot = live.snapshot();
        assert_eq!(snapshot.poll_interval, Duration::from_secs(9));
        assert_eq!((snapshot.max_concurrent_reviews, snapshot.remote.as_str()), (5, "upstream"));
        assert_eq!(runtime.watch().poll_interval_secs, 9);
        assert_eq!(runtime.webhook(), "https://hooks.example.com/x");
    }

    #[test]
    fn change_limits_follow_the_changeover_settings() {
        let f = fixture();
        f.context.server.write().unwrap().changeover.drain_timeout_secs = 120;
        f.context.server.write().unwrap().changeover.restart_cooldown_secs = 5;
        let limits = change_limits(&f.context);
        assert_eq!((limits.drain_timeout_secs, limits.restart_cooldown_secs), (120, 5));
    }

    #[tokio::test]
    async fn a_restart_reinitialises_the_runtime_in_process_and_clears_the_pending_restart_marker() {
        let f = fixture();
        let mut patch = GetSettings::new(&f.dispatcher.deps).execute().unwrap().config;
        patch.watch.poll_interval_secs = 11;
        UpdateSettings::new(&f.dispatcher.deps).execute(patch, WebhookChange::Keep, false).unwrap();
        let before = GetSettings::new(&f.dispatcher.deps).execute().unwrap();
        assert_eq!(before.pending_restart, vec!["watch.poll_interval_secs"]);

        f.dispatcher.apply(&job(JobKind::Restart, "")).await.unwrap();

        assert_eq!(f.dispatcher.runtime.live().snapshot().poll_interval, Duration::from_secs(11));
        assert!(GetSettings::new(&f.dispatcher.deps).execute().unwrap().pending_restart.is_empty());
    }

    #[tokio::test]
    async fn an_import_job_applies_a_verified_file_and_reports_the_new_version() {
        let f = fixture();
        let export =
            ExportSettings::new(&f.dispatcher.deps, f.keys.as_ref(), &NoopGlobalRules).execute().await.unwrap();
        let mut envelope = serde_json::to_value(export).unwrap();
        envelope["settings"]["report"]["min_severity"] = serde_json::json!("major");
        envelope.as_object_mut().unwrap().remove("signature");
        let message = qgate_settings::domain::transfer::signing_input(&envelope).unwrap();
        envelope["signature"] = serde_json::json!(f.keys.sign(message.as_bytes()).unwrap());

        let applied = f.dispatcher.apply(&job(JobKind::Import, &envelope.to_string())).await.unwrap();

        assert_eq!(applied.version, Some(1), "the first saved version of a fresh database");
        assert_eq!(f.context.server().report.min_severity.as_str(), "major");
    }

    #[tokio::test]
    async fn an_import_job_fails_when_replacing_global_rules_fails() {
        let mut f = fixture();
        f.dispatcher.global_rules = Arc::new(FailingRules);
        let export =
            ExportSettings::new(&f.dispatcher.deps, f.keys.as_ref(), &NoopGlobalRules).execute().await.unwrap();
        let mut envelope = serde_json::to_value(export).unwrap();
        envelope["global_rules"] = serde_json::json!([GlobalRuleTransfer {
            title: "No panics".into(),
            description: "Return Result instead of panicking.".into(),
            scope_globs: vec![],
            status: GlobalRuleStatus::Approved,
        }]);
        envelope.as_object_mut().unwrap().remove("signature");
        let message = qgate_settings::domain::transfer::signing_input(&envelope).unwrap();
        envelope["signature"] = serde_json::json!(f.keys.sign(message.as_bytes()).unwrap());

        let error = f.dispatcher.apply(&job(JobKind::Import, &envelope.to_string())).await.unwrap_err();
        assert!(error.contains("replacing global rules failed"), "{error}");
        assert!(error.contains("rulebook db locked"), "{error}");
    }

    #[tokio::test]
    async fn an_import_job_with_a_bad_file_fails_with_the_reason_and_keeps_the_settings() {
        let f = fixture();
        let error = f.dispatcher.apply(&job(JobKind::Import, "{not json")).await.unwrap_err();
        assert!(error.contains("not a valid settings export"), "{error}");
        assert_eq!(f.context.server(), ServerConfig::default());
    }
}

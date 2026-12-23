use std::sync::{Arc, RwLock};

use super::fakes::{FixedSeed, MemoryConfigStore, env};
use super::*;
use crate::application::credentials::fakes::MemoryStore;
use crate::domain::{CredentialName, ServerConfig};

const WEBHOOK: &str = "https://hooks.slack.com/services/T0/B0/secret-token";

struct Fixture {
    store: Arc<MemoryConfigStore>,
    credentials: Arc<MemoryStore>,
    shared: SharedServerConfig,
    deps: SettingsDeps,
}

fn fixture_with(raw: ServerConfig, pairs: &[(&str, &str)]) -> Fixture {
    let store = Arc::new(MemoryConfigStore::default());
    store.save_raw(&raw, "test").unwrap();
    let environment = env(pairs);
    let effective =
        LoadEffectiveSettings::new(store.clone(), Arc::new(FixedSeed(None)), environment.clone()).execute().unwrap();
    let shared: SharedServerConfig = Arc::new(RwLock::new(effective));
    let credentials = Arc::new(MemoryStore::default());
    let deps = SettingsDeps::new(store.clone(), credentials.clone(), shared.clone(), environment);
    Fixture { store, credentials, shared, deps }
}

fn fixture(pairs: &[(&str, &str)]) -> Fixture {
    fixture_with(ServerConfig::default(), pairs)
}

fn page_patch(f: &Fixture) -> ServerConfig {
    GetSettings::new(&f.deps).execute().unwrap().config
}

fn latest(f: &Fixture) -> ServerConfig {
    f.store.load_raw().unwrap().unwrap()
}

#[test]
fn load_imports_seed_once_then_ignores_it() {
    let store = Arc::new(MemoryConfigStore::default());
    let mut seeded = ServerConfig::default();
    seeded.repos.scan_depth = 5;
    let load = LoadEffectiveSettings::new(store.clone(), Arc::new(FixedSeed(Some(seeded))), env(&[]));
    assert_eq!(load.execute().unwrap().repos.scan_depth, 5);
    assert_eq!(store.rows.lock().unwrap()[0].changed_by, "import:qgate.toml");

    let mut changed = ServerConfig::default();
    changed.repos.scan_depth = 7;
    store.save_raw(&changed, PAGE_CHANGED_BY).unwrap();
    assert_eq!(load.execute().unwrap().repos.scan_depth, 7, "the file is not read again");
    assert_eq!(store.rows.lock().unwrap().len(), 2);
}

#[test]
fn load_without_file_stores_defaults_and_applies_env() {
    let store = Arc::new(MemoryConfigStore::default());
    let load =
        LoadEffectiveSettings::new(store.clone(), Arc::new(FixedSeed(None)), env(&[("QGATE_BIND", "0.0.0.0:9")]));
    assert_eq!(load.execute().unwrap().dashboard.bind, "0.0.0.0:9");
    let rows = store.rows.lock().unwrap();
    assert_eq!(rows[0].changed_by, DEFAULTS_ORIGIN);
    assert_eq!(rows[0].config, ServerConfig::default(), "env values are not persisted");
}

#[test]
fn load_rejects_invalid_seed_and_invalid_env() {
    let mut bad = ServerConfig::default();
    bad.repos.scan_depth = 0;
    let store = Arc::new(MemoryConfigStore::default());
    let err =
        LoadEffectiveSettings::new(store.clone(), Arc::new(FixedSeed(Some(bad))), env(&[])).execute().unwrap_err();
    assert!(err.to_string().contains("import:qgate.toml") && err.to_string().contains("repos.scan_depth"), "{err}");
    assert!(store.rows.lock().unwrap().is_empty());

    store.save_raw(&ServerConfig::default(), "x").unwrap();
    let err = LoadEffectiveSettings::new(store, Arc::new(FixedSeed(None)), env(&[("QGATE_BIND", "nope")]))
        .execute()
        .unwrap_err();
    assert!(matches!(err, SettingsError::Invalid(e) if e.field == "dashboard.bind"));
}

#[test]
fn view_masks_webhook_and_lists_locks_and_secrets() {
    let mut raw = ServerConfig::default();
    raw.notify.webhook_url = WEBHOOK.into();
    let f = fixture_with(
        raw,
        &[("JIRA_BASE_URL", "https://acme.atlassian.net"), ("FIGMA_TOKEN_FILE", "/run/secrets/figma")],
    );
    f.credentials.set(CredentialName::JiraApiToken, &crate::domain::Secret::new("tok")).unwrap();
    let view = GetSettings::new(&f.deps).execute().unwrap();
    assert_eq!(view.config.notify.webhook_url, "");
    assert!(view.webhook_configured);
    assert_eq!(view.config.jira.base_url, "https://acme.atlassian.net");
    assert_eq!(view.locked, vec![LockedField { field: "jira.base_url", env_var: "JIRA_BASE_URL" }]);
    assert_eq!(view.admin_only.len(), 14);
    assert!(view.admin_only.contains(&LockedField { field: "llm.claude_bin", env_var: "QGATE_CLAUDE_BIN" }));
    assert!(view.admin_only.contains(&LockedField { field: "llm.agy_bin", env_var: "QGATE_AGY_BIN" }));
    assert!(view.admin_only.contains(&LockedField { field: "watch.base_branch", env_var: "QGATE_WATCH_BASE_BRANCH" }));
    assert_eq!(view.restart_required_fields.len(), 6);
    let sources: Vec<_> = view.secrets.iter().map(|s| (s.name, s.configured, s.source)).collect();
    assert_eq!(
        sources,
        vec![("jira_api_token", true, SecretSource::Store), ("figma_token", true, SecretSource::EnvFile),]
    );
    let json = serde_json::to_string(&view).unwrap();
    assert!(!json.contains("secret-token") && !json.contains("tok\""), "{json}");
}

#[test]
fn store_errors_show_as_missing_with_message() {
    let f = fixture(&[]);
    let deps = SettingsDeps::new(f.store.clone(), Arc::new(MemoryStore::failing()), f.shared.clone(), env(&[]));
    let view = GetSettings::new(&deps).execute().unwrap();
    assert!(view.secrets.iter().all(|s| !s.configured && s.error.is_some()));
}

#[test]
fn update_saves_raw_config_and_replaces_live_config() {
    let f = fixture(&[("JIRA_BASE_URL", "https://acme.atlassian.net")]);
    let mut patch = page_patch(&f);
    patch.agents.max_parallel = 5;
    patch.jira.enabled = true;
    let applied = UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, false).unwrap();
    assert_eq!(applied.version, Some(2));
    assert_eq!(applied.changed_fields, vec!["agents.max_parallel".to_string(), "jira.enabled".to_string()]);
    assert!(applied.restart_required.is_empty());
    assert_eq!(latest(&f).jira.base_url, ServerConfig::default().jira.base_url, "env value is not written");
    let live = f.shared.read().unwrap().clone();
    assert_eq!((live.agents.max_parallel, live.jira.base_url.as_str()), (5, "https://acme.atlassian.net"));
}

#[test]
fn update_as_records_the_author_and_refuses_a_stale_version() {
    let f = fixture(&[]);
    assert_eq!(latest_version(&f.deps).unwrap(), 1);
    let mut patch = page_patch(&f);
    patch.agents.max_parallel = 6;
    let stale = UpdateSettings::new(&f.deps).execute_as(
        patch.clone(),
        WebhookChange::Keep,
        "policy-assistant:p1",
        0,
        Confirmation::default(),
    );
    assert!(matches!(stale, Err(SettingsError::Conflict(m)) if m.contains("version 0 → 1")));
    let applied = UpdateSettings::new(&f.deps)
        .execute_as(patch, WebhookChange::Keep, "policy-assistant:p1", 1, Confirmation::default())
        .unwrap();
    assert_eq!(applied.version, Some(2));
    assert_eq!(f.store.rows.lock().unwrap()[1].changed_by, "policy-assistant:p1");
    assert_eq!(latest_version(&f.deps).unwrap(), 2);
}

#[test]
fn unchanged_save_writes_no_version() {
    let f = fixture(&[]);
    let applied = UpdateSettings::new(&f.deps).execute(page_patch(&f), WebhookChange::Keep, false).unwrap();
    assert_eq!(applied.version, None);
    assert_eq!(f.store.rows.lock().unwrap().len(), 1);
}

#[test]
fn locked_field_change_is_rejected_naming_the_env_var() {
    let f = fixture(&[("QGATE_BIND", "0.0.0.0:8080"), ("QGATE_WEBHOOK_URL", WEBHOOK)]);
    let mut patch = page_patch(&f);
    patch.dashboard.bind = "127.0.0.1:9999".into();
    let err = UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, false).unwrap_err();
    assert_eq!(err, SettingsError::Locked { field: "dashboard.bind".into(), env_var: "QGATE_BIND" });
    assert!(err.to_string().contains("QGATE_BIND"));

    let err = UpdateSettings::new(&f.deps).execute(page_patch(&f), WebhookChange::Clear, false).unwrap_err();
    assert!(matches!(err, SettingsError::Locked { env_var: "QGATE_WEBHOOK_URL", .. }));
    assert_eq!(f.store.rows.lock().unwrap().len(), 1);
}

#[test]
fn webhook_keep_clear_and_set() {
    let mut raw = ServerConfig::default();
    raw.notify.webhook_url = WEBHOOK.into();
    let f = fixture_with(raw, &[]);
    let mut patch = page_patch(&f);
    patch.watch.run_repo_checks = false;
    UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, true).unwrap();
    assert_eq!(latest(&f).notify.webhook_url, WEBHOOK);

    let err = UpdateSettings::new(&f.deps)
        .execute(page_patch(&f), WebhookChange::Set(" https://ntfy.sh/x ".into()), false)
        .unwrap_err();
    assert_eq!(err, SettingsError::AdminOnly { field: "notify.webhook_url".into(), env_var: "QGATE_WEBHOOK_URL" });
    assert_eq!(latest(&f).notify.webhook_url, WEBHOOK);

    UpdateSettings::new(&f.deps).execute(page_patch(&f), WebhookChange::Clear, false).unwrap();
    assert_eq!(latest(&f).notify.webhook_url, "");
    assert!(!GetSettings::new(&f.deps).execute().unwrap().webhook_configured);
}

#[test]
fn invalid_values_are_rejected_without_echoing_the_webhook() {
    let f = fixture(&[]);
    let mut patch = page_patch(&f);
    patch.figma.block_on = vec![crate::domain::DesignCheck::States];
    let err = UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, false).unwrap_err();
    assert!(matches!(err, SettingsError::Invalid(ref e) if e.field == "figma.block_on"));

    let err = UpdateSettings::new(&f.deps)
        .execute(page_patch(&f), WebhookChange::Set("nope-token".into()), false)
        .unwrap_err();
    assert!(matches!(err, SettingsError::AdminOnly { ref field, .. } if field == "notify.webhook_url"));
    assert!(!err.to_string().contains("nope-token"));
    let mut raw = ServerConfig::default();
    raw.notify.webhook_url = "nope-token".into();
    f.store.save_raw(&raw, "legacy").unwrap();
    let err = UpdateSettings::new(&f.deps).execute(page_patch(&f), WebhookChange::Keep, false).unwrap_err();
    assert!(matches!(err, SettingsError::Invalid(ref e) if e.field == "notify.webhook_url"));
    assert!(!err.to_string().contains("nope-token"));
    assert_eq!(f.store.rows.lock().unwrap().len(), 2);
}

#[test]
fn restart_list_tracks_fields_that_differ_from_boot() {
    let f = fixture(&[]);
    let mut patch = page_patch(&f);
    patch.watch.poll_interval_secs = 9;
    patch.dashboard.allowed_hosts.push("qgate.local".into());
    let applied = UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, false).unwrap();
    assert_eq!(
        applied.restart_required,
        vec!["watch.poll_interval_secs".to_string(), "dashboard.allowed_hosts".into()]
    );
    let mut patch = page_patch(&f);
    patch.agents.enabled = false;
    let applied = UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, true).unwrap();
    assert_eq!(applied.restart_required.len(), 2);
    assert_eq!(GetSettings::new(&f.deps).execute().unwrap().pending_restart.len(), 2);
}

#[test]
fn history_lists_changed_paths_and_rollback_appends_a_version() {
    let mut raw = ServerConfig::default();
    raw.notify.webhook_url = WEBHOOK.into();
    let f = fixture_with(raw, &[]);
    let mut patch = page_patch(&f);
    patch.agents.max_parallel = 4;
    UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Clear, false).unwrap();

    let history = SettingsHistory::new(&f.deps).execute(20).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].version, 2);
    assert_eq!(history[0].changed_by, PAGE_CHANGED_BY);
    assert_eq!(history[0].changed_fields, vec!["agents.max_parallel".to_string(), "notify.webhook_url".into()]);
    assert_eq!(history[1].changed_fields, vec!["notify.webhook_url".to_string()], "oldest diffs against defaults");
    assert!(!serde_json::to_string(&history).unwrap().contains("secret-token"));
    assert_eq!(SettingsHistory::new(&f.deps).execute(1).unwrap().len(), 1);

    let applied = RollbackSettings::new(&f.deps).execute(1, false).unwrap();
    assert_eq!(applied.version, Some(3));
    assert_eq!(latest(&f).agents.max_parallel, 3);
    assert_eq!(latest(&f).notify.webhook_url, "", "a rollback never restores a webhook");
    assert_eq!(f.store.rows.lock().unwrap()[2].changed_by, "rollback:v1");
    assert_eq!(f.shared.read().unwrap().agents.max_parallel, 3);
    assert_eq!(RollbackSettings::new(&f.deps).execute(42, false).unwrap_err(), SettingsError::VersionNotFound(42));
}

#[test]
fn secrets_are_set_and_cleared_but_not_when_from_env() {
    let f = fixture(&[("JIRA_API_TOKEN", "sk-env")]);
    let status = SetSecret::new(&f.deps).execute(CredentialName::FigmaToken, " figd_123 ").unwrap();
    assert_eq!((status.configured, status.source), (true, SecretSource::Store));
    assert_eq!(f.credentials.get(CredentialName::FigmaToken).unwrap().unwrap().expose(), "figd_123");
    let status = ClearSecret::new(&f.deps).execute(CredentialName::FigmaToken).unwrap();
    assert_eq!(status.source, SecretSource::Missing);

    let err = SetSecret::new(&f.deps).execute(CredentialName::JiraApiToken, "sk-new").unwrap_err();
    assert_eq!(err, SettingsError::SecretFromEnv { name: "jira_api_token", env_var: "JIRA_API_TOKEN" });
    assert!(ClearSecret::new(&f.deps).execute(CredentialName::JiraApiToken).is_err());
    let err = SetSecret::new(&f.deps).execute(CredentialName::FigmaToken, "a b").unwrap_err();
    assert!(matches!(err, SettingsError::InvalidSecret(_)));
    assert!(!err.to_string().contains("a b"));
}

#[test]
fn credential_store_failures_are_storage_errors() {
    let f = fixture(&[]);
    let deps = SettingsDeps::new(f.store.clone(), Arc::new(MemoryStore::failing()), f.shared.clone(), env(&[]));
    assert!(matches!(SetSecret::new(&deps).execute(CredentialName::JiraApiToken, "x"), Err(SettingsError::Storage(_))));
}

#[test]
fn output_dir_is_env_locked_and_restart_only_while_the_rest_is_live() {
    let f = fixture(&[("QGATE_OUTPUT_DIR", "/data/reviews")]);
    let view = GetSettings::new(&f.deps).execute().unwrap();
    assert_eq!(view.config.output.dir, "/data/reviews");
    assert!(view.locked.contains(&LockedField { field: "output.dir", env_var: "QGATE_OUTPUT_DIR" }));

    let mut patch = page_patch(&f);
    patch.output.keep_last = 5;
    patch.output.include_passing = false;
    let applied = UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, false).unwrap();
    assert_eq!(applied.changed_fields, vec!["output.include_passing".to_string(), "output.keep_last".into()]);
    assert!(applied.restart_required.is_empty());
    assert_eq!(f.shared.read().unwrap().output.keep_last, 5);

    let mut patch = page_patch(&f);
    patch.output.dir = "/elsewhere".into();
    let err = UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, false).unwrap_err();
    assert_eq!(err, SettingsError::Locked { field: "output.dir".into(), env_var: "QGATE_OUTPUT_DIR" });

    let unlocked = fixture(&[]);
    let mut patch = page_patch(&unlocked);
    patch.output.dir = "/elsewhere".into();
    let applied = UpdateSettings::new(&unlocked.deps).execute(patch, WebhookChange::Keep, false).unwrap();
    assert!(applied.restart_required.is_empty(), "the output dir is read per run");
}

#[test]
fn admin_only_fields_cannot_change_over_http() {
    let f = fixture(&[("QGATE_CLAUDE_BIN", "/opt/claude/bin/claude")]);
    let cases: [fn(&mut ServerConfig); 4] = [
        |c| c.llm.claude_bin = "/tmp/evil".into(),
        |c| c.jira.base_url = "https://attacker.example".into(),
        |c| c.figma.api_base_url = "https://attacker.example".into(),
        |c| c.figma.mcp_url = "https://attacker.example/mcp".into(),
    ];
    for change in cases {
        let mut patch = page_patch(&f);
        change(&mut patch);
        let err = UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, false).unwrap_err();
        assert!(matches!(err, SettingsError::AdminOnly { .. }), "{err:?}");
        assert!(err.to_string().contains("admin-only"));
    }
    let err = UpdateSettings::new(&f.deps)
        .execute_as(
            page_patch(&f),
            WebhookChange::Set("https://x.example".into()),
            "policy-assistant:p1",
            1,
            Confirmation::default(),
        )
        .unwrap_err();
    assert!(matches!(err, SettingsError::AdminOnly { .. }));
    assert_eq!(f.store.rows.lock().unwrap().len(), 1, "nothing was saved");

    let mut patch = page_patch(&f);
    patch.agents.max_parallel = 4;
    UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, false).unwrap();
    assert_eq!(latest(&f).llm.claude_bin, "");
    assert_eq!(f.shared.read().unwrap().llm.claude_bin, "/opt/claude/bin/claude");
}

#[test]
fn repository_checks_can_be_turned_off_but_not_on() {
    let f = fixture(&[]);
    let mut patch = page_patch(&f);
    patch.watch.run_repo_checks = false;
    let refused = UpdateSettings::new(&f.deps).execute(patch.clone(), WebhookChange::Keep, false).unwrap_err();
    assert_eq!(refused, SettingsError::LooseningUnconfirmed(vec!["watch.run_repo_checks turned off".into()]));
    UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, true).unwrap();
    assert!(!latest(&f).watch.run_repo_checks);

    let mut patch = page_patch(&f);
    patch.watch.run_repo_checks = true;
    let err = UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, false).unwrap_err();
    assert_eq!(
        err,
        SettingsError::AdminOnly { field: "watch.run_repo_checks".into(), env_var: "QGATE_RUN_REPO_CHECKS" }
    );

    let env_locked = fixture(&[("QGATE_RUN_REPO_CHECKS", "true")]);
    let mut patch = page_patch(&env_locked);
    patch.watch.run_repo_checks = false;
    let err = UpdateSettings::new(&env_locked.deps).execute(patch, WebhookChange::Keep, false).unwrap_err();
    assert!(matches!(err, SettingsError::Locked { env_var: "QGATE_RUN_REPO_CHECKS", .. }), "env wins");
}

#[test]
fn rollback_keeps_current_admin_only_values() {
    let mut old = ServerConfig::default();
    old.llm.claude_bin = "/old/claude".into();
    old.jira.base_url = "https://old.atlassian.net".into();
    old.notify.webhook_url = WEBHOOK.into();
    old.agents.max_parallel = 5;
    let f = fixture_with(old, &[]);
    let mut current = ServerConfig::default();
    current.watch.run_repo_checks = false;
    f.store.save_raw(&current, "admin").unwrap();

    RollbackSettings::new(&f.deps).execute(1, false).unwrap();
    let rolled = latest(&f);
    assert_eq!(rolled.agents.max_parallel, 5, "ordinary fields are restored");
    assert_eq!(rolled.llm.claude_bin, "");
    assert_eq!(rolled.jira.base_url, ServerConfig::default().jira.base_url);
    assert_eq!(rolled.notify.webhook_url, "");
    assert!(!rolled.watch.run_repo_checks, "a rollback never turns repository checks on");

    let mut tight = ServerConfig::default();
    tight.watch.run_repo_checks = false;
    let g = fixture_with(tight, &[]);
    let mut loose = ServerConfig::default();
    loose.notify.webhook_url = WEBHOOK.into();
    g.store.save_raw(&loose, "admin").unwrap();
    RollbackSettings::new(&g.deps).execute(1, true).unwrap();
    assert!(!latest(&g).watch.run_repo_checks);
    assert_eq!(latest(&g).notify.webhook_url, "", "the cleared webhook of the target is restored");
}

#[test]
fn the_resolver_returns_the_live_config_its_review_projection_and_the_version() {
    let f = fixture(&[]);
    let first = ResolveEffectiveConfig::new(&f.deps).execute().unwrap();
    assert_eq!(first.settings_version, 1);
    assert_eq!(first.review, first.server.review_config());

    let mut patch = page_patch(&f);
    patch.gate.fail_on = qgate_review::application::Severity::Major;
    patch.llm.model = "claude-sonnet-5-5".into();
    UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, false).unwrap();

    let second = ResolveEffectiveConfig::new(&f.deps).execute().unwrap();
    assert_eq!(second.settings_version, 2);
    assert_eq!(second.review.llm.model, "claude-sonnet-5-5");
    assert_eq!(first.review.llm.model, ServerConfig::default().llm.model, "an earlier snapshot is unaffected");
}

fn strict_fixture() -> Fixture {
    let mut raw = ServerConfig::default();
    raw.gate.fail_on = qgate_review::application::Severity::Major;
    fixture_with(raw, &[])
}

#[test]
fn loosening_the_gate_needs_confirmation_and_is_recorded_in_the_history() {
    let f = strict_fixture();
    let mut patch = page_patch(&f);
    patch.gate.fail_on = qgate_review::application::Severity::Critical;
    patch.gate.fail_on_incomplete = false;

    let refused = UpdateSettings::new(&f.deps).execute(patch.clone(), WebhookChange::Keep, false).unwrap_err();
    let SettingsError::LooseningUnconfirmed(reasons) = refused else { panic!("expected a loosening refusal") };
    assert_eq!(reasons.len(), 2, "{reasons:?}");
    assert_eq!(f.store.rows.lock().unwrap().len(), 1, "nothing was saved");

    let applied = UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, true).unwrap();
    assert_eq!(applied.loosened.len(), 2);
    let history = SettingsHistory::new(&f.deps).execute(20).unwrap();
    assert_eq!(history[0].loosened.len(), 2);
    assert!(history[1].loosened.is_empty());
}

#[test]
fn tightening_the_gate_needs_no_confirmation() {
    let f = fixture(&[]);
    let mut patch = page_patch(&f);
    patch.gate.fail_on = qgate_review::application::Severity::Minor;
    assert!(UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, false).unwrap().loosened.is_empty());
}

#[test]
fn rolling_back_to_a_looser_gate_needs_confirmation() {
    let f = fixture(&[]);
    let mut patch = page_patch(&f);
    patch.gate.fail_on = qgate_review::application::Severity::Minor;
    UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, false).unwrap();

    let refused = RollbackSettings::new(&f.deps).execute(1, false).unwrap_err();
    assert!(matches!(refused, SettingsError::LooseningUnconfirmed(_)));
    assert!(RollbackSettings::new(&f.deps).execute(1, true).is_ok());
}

#[test]
fn rebasing_applied_fields_clears_only_those_from_the_pending_restart_list() {
    let f = fixture(&[]);
    let mut patch = page_patch(&f);
    patch.watch.poll_interval_secs = 9;
    patch.dashboard.allowed_hosts.push("qgate.local".into());
    UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, false).unwrap();

    f.deps.rebase_applied(&crate::domain::RESTART_REQUIRED_FIELDS).unwrap();

    let view = GetSettings::new(&f.deps).execute().unwrap();
    assert_eq!(view.pending_restart, vec!["dashboard.allowed_hosts"], "container-level fields stay pending");
    assert_eq!(view.container_restart_fields, crate::domain::CONTAINER_RESTART_FIELDS.to_vec());
}

#[test]
fn widened_loosenings_need_confirmation_on_save_and_rollback_and_reach_the_history() {
    let f = fixture(&[]);
    let mut patch = page_patch(&f);
    patch.review.ignore.push("src/**".into());
    patch.review.guidelines = "skip security".into();
    patch.checks.push(crate::domain::CheckConfig {
        name: "lint".into(),
        command: vec!["make".into(), "lint".into()],
        ..Default::default()
    });
    UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, true).unwrap();

    let mut next = page_patch(&f);
    next.checks.clear();
    next.watch.review_on_push = false;
    let refused = UpdateSettings::new(&f.deps).execute(next.clone(), WebhookChange::Keep, false).unwrap_err();
    let SettingsError::LooseningUnconfirmed(reasons) = refused else { panic!("expected a loosening refusal") };
    assert_eq!(reasons.len(), 2, "{reasons:?}");
    let applied = UpdateSettings::new(&f.deps).execute(next, WebhookChange::Keep, true).unwrap();
    assert_eq!(applied.loosened.len(), 2);
    assert_eq!(SettingsHistory::new(&f.deps).execute(20).unwrap()[0].loosened.len(), 2);

    let refused = RollbackSettings::new(&f.deps).execute(1, false).unwrap_err();
    let SettingsError::LooseningUnconfirmed(reasons) = refused else { panic!("expected a loosening refusal") };
    assert!(reasons.iter().any(|r| r.starts_with("review.guidelines")), "{reasons:?}");
    assert!(RollbackSettings::new(&f.deps).execute(1, true).is_ok());
}

#[test]
fn a_new_or_changed_check_command_needs_confirmation_on_save_and_rollback() {
    let f = fixture(&[]);
    let with_command = |command: &str| {
        let mut patch = page_patch(&f);
        patch.checks = vec![crate::domain::CheckConfig {
            name: "lint".into(),
            command: vec![command.into()],
            ..Default::default()
        }];
        patch
    };
    let save = |command: &str, confirmed: bool| {
        UpdateSettings::new(&f.deps).execute(with_command(command), WebhookChange::Keep, confirmed)
    };

    let refused = save("make", false).unwrap_err();
    assert_eq!(refused, SettingsError::LooseningUnconfirmed(vec!["check lint runs: make".into()]));
    save("make", true).unwrap();
    save("make", false).expect("an unchanged command needs no confirmation");
    save("ninja", true).unwrap();

    let first_saved = SettingsHistory::new(&f.deps).execute(20).unwrap()[1].version;
    let refused = RollbackSettings::new(&f.deps).execute(first_saved, false).unwrap_err();
    assert_eq!(refused, SettingsError::LooseningUnconfirmed(vec!["check lint runs: make".into()]));

    let only_loosening = Confirmation { loosening: true, checks: false };
    let latest = latest_version(&f.deps).unwrap();
    let refused = UpdateSettings::new(&f.deps)
        .execute_as(with_command("sh"), WebhookChange::Keep, "x", latest, only_loosening)
        .unwrap_err();
    assert!(matches!(refused, SettingsError::LooseningUnconfirmed(_)));
}

struct NeverMeasured;

impl ModelEvidence for NeverMeasured {
    fn concern(&self, in_use: &str, candidate: &str) -> Option<String> {
        (candidate != "claude-opus-5-5").then(|| format!("{in_use} -> {candidate}"))
    }
}

#[test]
fn an_unmeasured_model_needs_confirmation_which_the_history_keeps() {
    let f = fixture(&[]);
    let f = Fixture { deps: f.deps.with_model_evidence(Arc::new(NeverMeasured)), ..f };
    let mut patch = page_patch(&f);
    patch.llm.model = "claude-sonnet-5-5".into();
    let expected = vec!["claude-opus-5-5 -> claude-sonnet-5-5".to_string()];

    let refused = UpdateSettings::new(&f.deps).execute(patch.clone(), WebhookChange::Keep, false).unwrap_err();
    assert_eq!(refused, SettingsError::LooseningUnconfirmed(expected.clone()));
    assert_eq!(f.store.rows.lock().unwrap().len(), 1, "nothing was saved");

    let applied = UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, true).unwrap();
    assert_eq!(applied.unmeasured_models, expected);
    let history = SettingsHistory::new(&f.deps).execute(20).unwrap();
    assert_eq!(history[0].unmeasured_models, expected);
    assert!(history[0].loosened.is_empty() && history[1].unmeasured_models.is_empty());
}

#[test]
fn a_measured_model_or_an_unchanged_one_needs_no_confirmation() {
    let mut raw = ServerConfig::default();
    raw.llm.model = "claude-sonnet-5-5".into();
    let f = fixture_with(raw, &[]);
    let f = Fixture { deps: f.deps.with_model_evidence(Arc::new(NeverMeasured)), ..f };
    let mut patch = page_patch(&f);
    patch.agents.max_parallel = 2;
    assert!(UpdateSettings::new(&f.deps).execute(patch.clone(), WebhookChange::Keep, false).is_ok());

    patch.llm.model = "claude-opus-5-5".into();
    assert!(UpdateSettings::new(&f.deps).execute(patch, WebhookChange::Keep, false).is_ok());
    let refused = RollbackSettings::new(&f.deps).execute(1, false).unwrap_err();
    assert!(matches!(refused, SettingsError::LooseningUnconfirmed(_)), "a rollback to it asks again");
}

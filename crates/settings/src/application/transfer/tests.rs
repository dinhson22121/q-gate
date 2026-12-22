use std::sync::{Arc, Mutex, RwLock};

use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::*;
use crate::application::credentials::fakes::MemoryStore;
use crate::application::server_settings::fakes::{FixedSeed, MemoryConfigStore, env};
use crate::application::{LoadEffectiveSettings, ServerConfigStore, SettingsDeps, SettingsError};
use crate::domain::transfer::{
    GlobalRuleStatus, GlobalRuleTransfer, MAX_GLOBAL_RULES, MAX_IMPORT_BYTES, MAX_RULE_DESCRIPTION_CHARS,
    MAX_RULE_SCOPE_GLOBS, MAX_RULE_TITLE_CHARS, SCHEMA_VERSION, TransferError,
};
use crate::infrastructure::SqliteKeyRing;
use qgate_review::application::Severity;

#[derive(Default)]
struct MemoryGlobalRules {
    rules: Mutex<Vec<GlobalRuleTransfer>>,
    fail_replace: Mutex<Option<String>>,
}

impl MemoryGlobalRules {
    fn with(rules: Vec<GlobalRuleTransfer>) -> Self {
        Self { rules: Mutex::new(rules), fail_replace: Mutex::new(None) }
    }

    fn current(&self) -> Vec<GlobalRuleTransfer> {
        self.rules.lock().unwrap().clone()
    }
}

impl GlobalRulesPort for MemoryGlobalRules {
    fn list_global_rules(&self) -> BoxFuture<'_, Result<Vec<GlobalRuleTransfer>, SettingsError>> {
        let rules = self.rules.lock().unwrap().clone();
        Box::pin(async move { Ok(rules) })
    }

    fn replace_global_rules(&self, rules: Vec<GlobalRuleTransfer>) -> BoxFuture<'_, Result<(), SettingsError>> {
        if let Some(err) = self.fail_replace.lock().unwrap().clone() {
            return Box::pin(async move { Err(SettingsError::Storage(err)) });
        }
        *self.rules.lock().unwrap() = rules;
        Box::pin(async { Ok(()) })
    }
}

struct Fixture {
    deps: SettingsDeps,
    shared: Arc<RwLock<crate::domain::ServerConfig>>,
    store: Arc<MemoryConfigStore>,
    own: SqliteKeyRing,
    peer: SqliteKeyRing,
    rules: MemoryGlobalRules,
    _dir: tempfile::TempDir,
}

fn fixture(pairs: &[(&str, &str)]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryConfigStore::default());
    let environment = env(pairs);
    let effective =
        LoadEffectiveSettings::new(store.clone(), Arc::new(FixedSeed(None)), environment.clone()).execute().unwrap();
    let shared = Arc::new(RwLock::new(effective));
    let deps = SettingsDeps::new(store.clone(), Arc::new(MemoryStore::default()), shared.clone(), environment);
    let own = SqliteKeyRing::open(dir.path().join("own.db")).unwrap();
    let peer = SqliteKeyRing::open(dir.path().join("peer.db")).unwrap();
    Fixture { deps, shared, store, own, peer, rules: MemoryGlobalRules::default(), _dir: dir }
}

fn sample_rule(title: &str) -> GlobalRuleTransfer {
    GlobalRuleTransfer {
        title: title.into(),
        description: format!("{title} description."),
        scope_globs: vec!["src/**/*.rs".into()],
        status: GlobalRuleStatus::Approved,
    }
}

async fn export_bytes(f: &Fixture) -> Vec<u8> {
    serde_json::to_vec(&ExportSettings::new(&f.deps, &f.own, &f.rules).execute().await.unwrap()).unwrap()
}

fn resign(ring: &SqliteKeyRing, mut envelope: Value) -> Vec<u8> {
    envelope.as_object_mut().unwrap().remove("signature");
    let message = crate::domain::transfer::signing_input(&envelope).unwrap();
    envelope["signature"] = Value::from(ring.sign(message.as_bytes()).unwrap());
    serde_json::to_vec(&envelope).unwrap()
}

async fn edited(f: &Fixture, edit: impl FnOnce(&mut Value)) -> Value {
    let mut envelope: Value = serde_json::from_slice(&export_bytes(f).await).unwrap();
    edit(&mut envelope);
    envelope
}

#[tokio::test]
async fn an_export_carries_only_portable_settings_and_verifies_against_the_own_key() {
    let f = fixture(&[]);
    let bytes = export_bytes(&f).await;
    let text = String::from_utf8(bytes.clone()).unwrap();
    for forbidden in ["claude_bin", "webhook", "roots", "bind", "private"] {
        assert!(!text.contains(forbidden), "{forbidden} leaked");
    }
    let envelope: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(envelope["schema_version"], SCHEMA_VERSION);
    assert_eq!(envelope["key_id"], f.own.identity().unwrap().key_id);
    assert_eq!(envelope["global_rules"], json!([]));
    let verified = VerifyImport::new(&f.own).execute(&bytes).unwrap();
    assert_eq!(verified.key_label, "this instance");
}

#[tokio::test]
async fn tampering_with_any_signed_value_is_a_bad_signature() {
    let f = fixture(&[]);
    let tampered = edited(&f, |e| e["settings"]["gate"]["fail_on"] = json!("info")).await;
    let bytes = serde_json::to_vec(&tampered).unwrap();
    assert_eq!(VerifyImport::new(&f.own).execute(&bytes).unwrap_err(), TransferError::BadSignature);
    let renamed = edited(&f, |e| e["instance_id"] = json!("someone-else")).await;
    assert_eq!(
        VerifyImport::new(&f.own).execute(&serde_json::to_vec(&renamed).unwrap()).unwrap_err(),
        TransferError::BadSignature
    );
    let tampered_rules = edited(&f, |e| e["global_rules"] = json!([sample_rule("Injected")])).await;
    assert_eq!(
        VerifyImport::new(&f.own).execute(&serde_json::to_vec(&tampered_rules).unwrap()).unwrap_err(),
        TransferError::BadSignature
    );
}

#[tokio::test]
async fn a_file_signed_by_an_untrusted_key_is_refused_until_the_key_is_trusted() {
    let f = fixture(&[]);
    let peer = f.peer.identity().unwrap();
    let signed = resign(&f.peer, edited(&f, |e| e["key_id"] = json!(peer.key_id)).await);
    assert_eq!(
        VerifyImport::new(&f.own).execute(&signed).unwrap_err(),
        TransferError::UntrustedKey(peer.key_id.clone())
    );
    TrustKey::new(&f.own).execute(&peer.public_key, "staging").unwrap();
    assert_eq!(VerifyImport::new(&f.own).execute(&signed).unwrap().key_label, "staging");
    UntrustKey::new(&f.own).execute(&peer.key_id).unwrap();
    assert!(matches!(VerifyImport::new(&f.own).execute(&signed), Err(TransferError::UntrustedKey(_))));
}

#[tokio::test]
async fn a_trusted_key_id_with_somebody_elses_signature_is_a_bad_signature() {
    let f = fixture(&[]);
    let peer = f.peer.identity().unwrap();
    TrustKey::new(&f.own).execute(&peer.public_key, "staging").unwrap();
    let forged = resign(&f.own, edited(&f, |e| e["key_id"] = json!(peer.key_id)).await);
    assert_eq!(VerifyImport::new(&f.own).execute(&forged).unwrap_err(), TransferError::BadSignature);
}

#[tokio::test]
async fn unknown_schema_unknown_fields_invalid_values_and_oversize_files_are_rejected_with_reasons() {
    let f = fixture(&[]);
    let v = |envelope: Value| VerifyImport::new(&f.own).execute(&serde_json::to_vec(&envelope).unwrap());
    let own = |envelope: Value| resign(&f.own, envelope);
    let verify = |bytes: Vec<u8>| VerifyImport::new(&f.own).execute(&bytes);

    assert!(
        matches!(v(edited(&f, |e| e["schema_version"] = json!(3)).await), Err(TransferError::UnsupportedSchema(s)) if s == "3")
    );
    assert!(matches!(v(json!({"a": 1})), Err(TransferError::UnsupportedSchema(s)) if s == "missing"));
    assert!(
        matches!(verify(own(edited(&f, |e| e["extra"] = json!(1)).await)), Err(TransferError::UnknownFields(m)) if m.contains("extra"))
    );
    assert!(matches!(
        verify(own(edited(&f, |e| e["settings"]["dashboard"] = json!({"bind": "0.0.0.0:1"})).await)),
        Err(TransferError::UnknownFields(_))
    ));
    assert!(matches!(
        verify(own(edited(&f, |e| e["settings"]["llm"]["model"] = json!("opus")).await)),
        Err(TransferError::Invalid(e)) if e.field == "llm.model"
    ));
    assert!(matches!(VerifyImport::new(&f.own).execute(b"not json"), Err(TransferError::Malformed(_))));
    assert!(matches!(
        v(edited(&f, |e| e.as_object_mut().unwrap().remove("key_id").map(drop).unwrap()).await),
        Err(TransferError::Malformed(m)) if m.contains("key_id")
    ));
    let big = vec![b' '; MAX_IMPORT_BYTES + 1];
    assert_eq!(VerifyImport::new(&f.own).execute(&big).unwrap_err(), TransferError::TooLarge);
}

#[tokio::test]
async fn the_preview_diffs_against_the_current_settings_and_flags_loosening() {
    let f = fixture(&[]);
    let loose = resign(
        &f.own,
        edited(&f, |e| {
            e["settings"]["gate"]["fail_on"] = json!("critical");
            e["settings"]["gate"]["min_confidence"] = json!("high");
            e["settings"]["llm"]["concurrency"] = json!(2);
        })
        .await,
    );
    let mut strict = crate::domain::ServerConfig::default();
    strict.gate.fail_on = Severity::Minor;
    strict.gate.min_confidence = qgate_review::application::Confidence::Low;
    f.store.save_raw(&strict, "t").unwrap();
    let deps =
        SettingsDeps::new(f.store.clone(), Arc::new(MemoryStore::default()), Arc::new(RwLock::new(strict)), env(&[]));
    let preview = PreviewImport::new(&deps, &f.own, &f.rules).execute(&loose).await.unwrap();
    let fields: Vec<&str> = preview.changes.iter().map(|c| c.field.as_str()).collect();
    assert_eq!(fields, ["gate.fail_on", "gate.min_confidence", "llm.concurrency"]);
    assert_eq!(preview.loosened.len(), 2, "{:?}", preview.loosened);
    assert_eq!(preview.key_label, "this instance");
}

#[tokio::test]
async fn applying_an_import_overwrites_the_portable_keys_as_a_new_version_and_keeps_the_rest() {
    let f = fixture(&[]);
    let before = f.store.rows.lock().unwrap().len();
    let signed = resign(&f.own, edited(&f, |e| e["settings"]["report"]["min_severity"] = json!("major")).await);
    let applied = ApplyImport::new(&f.deps, &f.own, &f.rules)
        .execute(&signed, Some("team export.json"), ImportConfirmation::default())
        .await
        .unwrap();
    assert_eq!(applied.changed_fields, vec!["report.min_severity".to_string()]);
    let rows = f.store.rows.lock().unwrap();
    assert_eq!(rows.len(), before + 1);
    let last = rows.last().unwrap();
    assert_eq!(last.changed_by, "import:team_export.json");
    assert_eq!(last.config.dashboard, crate::domain::ServerConfig::default().dashboard);
}

#[tokio::test]
async fn a_loosening_import_needs_confirmation_and_a_locked_field_cannot_be_overwritten() {
    let f = fixture(&[]);
    let signed = resign(&f.own, edited(&f, |e| e["settings"]["gate"]["fail_on"] = json!("critical")).await);
    let strict = {
        let mut c = crate::domain::ServerConfig::default();
        c.gate.fail_on = Severity::Minor;
        c
    };
    f.store.save_raw(&strict, "t").unwrap();
    *f.shared.write().unwrap() = strict;
    let refused = ApplyImport::new(&f.deps, &f.own, &f.rules)
        .execute(&signed, None, ImportConfirmation::default())
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("loosens the quality gate"), "{refused}");
    ApplyImport::new(&f.deps, &f.own, &f.rules)
        .execute(&signed, None, ImportConfirmation { loosening: true, checks: false })
        .await
        .unwrap();

    let locked = fixture(&[("QGATE_JIRA_ENABLED", "false")]);
    let enable = resign(&locked.own, edited(&locked, |e| e["settings"]["jira"]["enabled"] = json!(true)).await);
    let err = ApplyImport::new(&locked.deps, &locked.own, &locked.rules)
        .execute(&enable, None, ImportConfirmation { loosening: true, checks: false })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("QGATE_JIRA_ENABLED"), "{err}");
}

#[test]
fn the_changed_by_label_is_sanitised_and_falls_back_to_the_key_id() {
    assert_eq!(import_changed_by(Some("a b/../c.json"), "k1"), "import:a_b_.._c.json");
    assert_eq!(import_changed_by(Some("///"), "k1"), "import:k1");
    assert_eq!(import_changed_by(None, "k1"), "import:k1");
    assert_eq!(import_changed_by(Some(&"x".repeat(200)), "k").len(), "import:".len() + 64);
}

#[test]
fn key_management_rejects_the_own_key_and_unknown_removals() {
    let f = fixture(&[]);
    let own = f.own.identity().unwrap();
    assert!(matches!(TrustKey::new(&f.own).execute(&own.public_key, "me"), Err(SettingsError::Conflict(_))));
    assert!(matches!(UntrustKey::new(&f.own).execute("nope"), Err(SettingsError::Conflict(_))));
    TrustKey::new(&f.own).execute(&f.peer.identity().unwrap().public_key, "peer").unwrap();
    let overview = ListKeys::new(&f.own).execute().unwrap();
    let text = serde_json::to_string(&overview).unwrap();
    assert_eq!((overview.own, overview.trusted.len()), (own, 1));
    assert!(!text.contains("private"));
}

#[tokio::test]
async fn added_or_changed_check_commands_are_flagged_and_need_their_own_confirmation() {
    let f = fixture(&[]);
    let with_check = |base: Value, command: &str| {
        let mut envelope = base;
        envelope["settings"]["checks"] =
            json!([{ "name": "lint", "command": [command], "required": true, "timeout_secs": 60, "when_files": [] }]);
        resign(&f.own, envelope)
    };
    let base: Value = serde_json::from_slice(&export_bytes(&f).await).unwrap();
    let signed = with_check(base.clone(), "make");
    let preview = PreviewImport::new(&f.deps, &f.own, &f.rules).execute(&signed).await.unwrap();
    assert_eq!(preview.check_commands, ["check lint runs: make"]);

    let refused = ApplyImport::new(&f.deps, &f.own, &f.rules)
        .execute(&signed, None, ImportConfirmation::default())
        .await
        .unwrap_err();
    assert!(matches!(&refused, TransferError::ChecksUnconfirmed(found) if found.len() == 1), "{refused}");
    assert_eq!(refused.code(), "checks_unconfirmed");
    let confirmed = ImportConfirmation { loosening: false, checks: true };
    ApplyImport::new(&f.deps, &f.own, &f.rules).execute(&signed, None, confirmed).await.unwrap();

    let same = PreviewImport::new(&f.deps, &f.own, &f.rules).execute(&with_check(base.clone(), "make")).await.unwrap();
    assert!(same.check_commands.is_empty(), "an unchanged command needs no confirmation");
    let changed = with_check(base, "sh");
    assert_eq!(
        PreviewImport::new(&f.deps, &f.own, &f.rules).execute(&changed).await.unwrap().check_commands,
        ["check lint runs: sh"]
    );
}

#[tokio::test]
async fn removing_a_check_or_ignoring_files_in_an_import_is_a_flagged_loosening() {
    let f = fixture(&[]);
    let signed = resign(&f.own, edited(&f, |e| e["settings"]["review"]["ignore"] = json!(["src/**"])).await);
    let preview = PreviewImport::new(&f.deps, &f.own, &f.rules).execute(&signed).await.unwrap();
    assert_eq!(preview.loosened, ["review.ignore now skips src/**"]);
    let refused = ApplyImport::new(&f.deps, &f.own, &f.rules)
        .execute(&signed, None, ImportConfirmation::default())
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("needs confirmation"), "{refused}");
}

#[tokio::test]
async fn export_includes_global_rules_without_ids_and_import_replaces_them() {
    let mut f = fixture(&[]);
    let exported_rules = vec![sample_rule("No unwrap"), sample_rule("Keep domain pure")];
    f.rules = MemoryGlobalRules::with(exported_rules.clone());

    let bytes = export_bytes(&f).await;
    let envelope: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(envelope["schema_version"], 2);
    assert!(envelope["global_rules"][0].get("id").is_none());

    let target_rules = MemoryGlobalRules::with(vec![sample_rule("Old rule")]);
    ApplyImport::new(&f.deps, &f.own, &target_rules)
        .execute(&bytes, Some("rules.json"), ImportConfirmation::default())
        .await
        .unwrap();
    assert_eq!(target_rules.current(), exported_rules);
}

#[tokio::test]
async fn v1_export_imports_and_leaves_global_rules_untouched() {
    let f = fixture(&[]);
    let v1 = resign(
        &f.own,
        edited(&f, |e| {
            e["schema_version"] = json!(1);
            e["settings"]["report"]["min_severity"] = json!("major");
            e.as_object_mut().unwrap().remove("global_rules");
        })
        .await,
    );
    let existing = vec![sample_rule("Stay untouched")];
    let target_rules = MemoryGlobalRules::with(existing.clone());

    let preview = PreviewImport::new(&f.deps, &f.own, &target_rules).execute(&v1).await.unwrap();
    assert!(preview.global_rules.added.is_empty());
    assert!(preview.global_rules.changed.is_empty());
    assert!(preview.global_rules.removed.is_empty());

    ApplyImport::new(&f.deps, &f.own, &target_rules)
        .execute(&v1, Some("legacy.json"), ImportConfirmation::default())
        .await
        .unwrap();
    assert_eq!(target_rules.current(), existing);
}

#[tokio::test]
async fn v1_export_with_global_rules_is_rejected_as_unknown_fields() {
    let f = fixture(&[]);
    let v1_with_rules = resign(&f.own, edited(&f, |e| e["schema_version"] = json!(1)).await);
    assert!(matches!(
        VerifyImport::new(&f.own).execute(&v1_with_rules),
        Err(TransferError::UnknownFields(msg)) if msg.contains("global_rules")
    ));
}

#[tokio::test]
async fn preview_reports_added_changed_and_removed_global_rules_matched_by_title() {
    let f = fixture(&[]);
    let mut updated = sample_rule("domain stays PURE");
    updated.description = "Updated description.".into();
    let incoming = vec![sample_rule("Keep same"), updated, sample_rule("Brand new")];
    let signed = resign(&f.own, edited(&f, |e| e["global_rules"] = json!(incoming)).await);

    let current = MemoryGlobalRules::with(vec![
        sample_rule("Keep same"),
        sample_rule("Domain stays pure!"),
        sample_rule("Removed rule"),
    ]);
    let preview = PreviewImport::new(&f.deps, &f.own, &current).execute(&signed).await.unwrap();
    assert_eq!(preview.global_rules.added, vec!["Brand new"]);
    assert_eq!(preview.global_rules.changed, vec!["domain stays PURE"]);
    assert_eq!(preview.global_rules.removed, vec!["Removed rule"]);
}

#[tokio::test]
async fn invalid_global_rules_and_extra_fields_are_rejected() {
    let f = fixture(&[]);
    let base: Value = serde_json::from_slice(&export_bytes(&f).await).unwrap();
    let check = |rules: Value| {
        let mut envelope = base.clone();
        envelope["global_rules"] = rules;
        VerifyImport::new(&f.own).execute(&resign(&f.own, envelope))
    };

    assert!(matches!(
        check(json!([{"id": "G1", "title": "x", "description": "y", "scope_globs": [], "status": "approved"}])),
        Err(TransferError::UnknownFields(m)) if m.contains("id")
    ));

    let too_many: Vec<_> = (0..=MAX_GLOBAL_RULES).map(|i| sample_rule(&format!("Rule {i}"))).collect();
    assert!(matches!(check(json!(too_many)), Err(TransferError::Invalid(e)) if e.field == "global_rules"));

    let mut long_title = sample_rule("a");
    long_title.title = "t".repeat(MAX_RULE_TITLE_CHARS + 1);
    assert!(matches!(check(json!([long_title])), Err(TransferError::Invalid(e)) if e.field == "global_rules[0].title"));

    let mut long_desc = sample_rule("a");
    long_desc.description = "d".repeat(MAX_RULE_DESCRIPTION_CHARS + 1);
    assert!(
        matches!(check(json!([long_desc])), Err(TransferError::Invalid(e)) if e.field == "global_rules[0].description")
    );

    let mut too_many_globs = sample_rule("a");
    too_many_globs.scope_globs = (0..=MAX_RULE_SCOPE_GLOBS).map(|i| format!("src/{i}.rs")).collect();
    assert!(
        matches!(check(json!([too_many_globs])), Err(TransferError::Invalid(e)) if e.field == "global_rules[0].scope_globs")
    );

    let mut bad_glob = sample_rule("a");
    bad_glob.scope_globs = vec!["[invalid".into()];
    assert!(
        matches!(check(json!([bad_glob])), Err(TransferError::Invalid(e)) if e.field == "global_rules[0].scope_globs")
    );

    let dupes = vec![sample_rule("No unwrap!"), sample_rule("no UNWRAP")];
    assert!(matches!(check(json!(dupes)), Err(TransferError::Invalid(e)) if e.field == "global_rules[1].title"));
}

#[tokio::test]
async fn partial_failure_when_replacing_global_rules_returns_storage_error() {
    let f = fixture(&[]);
    let signed = resign(&f.own, edited(&f, |e| e["global_rules"] = json!([sample_rule("Rule A")])).await);
    let failing = MemoryGlobalRules::default();
    *failing.fail_replace.lock().unwrap() = Some("disk full".into());

    let err = ApplyImport::new(&f.deps, &f.own, &failing)
        .execute(&signed, None, ImportConfirmation::default())
        .await
        .unwrap_err();
    assert!(matches!(err, TransferError::Storage(msg) if msg.contains("disk full")));
}

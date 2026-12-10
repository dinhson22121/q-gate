use std::sync::{Arc, RwLock};

use serde_json::{Value, json};

use super::*;
use crate::review::application::Severity;
use crate::settings::application::credentials::fakes::MemoryStore;
use crate::settings::application::server_settings::fakes::{FixedSeed, MemoryConfigStore, env};
use crate::settings::application::{LoadEffectiveSettings, ServerConfigStore, SettingsDeps, SettingsError};
use crate::settings::domain::transfer::{MAX_IMPORT_BYTES, TransferError};
use crate::settings::infrastructure::SqliteKeyRing;

struct Fixture {
    deps: SettingsDeps,
    shared: Arc<RwLock<crate::settings::domain::ServerConfig>>,
    store: Arc<MemoryConfigStore>,
    own: SqliteKeyRing,
    peer: SqliteKeyRing,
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
    Fixture { deps, shared, store, own, peer, _dir: dir }
}

fn export_bytes(f: &Fixture) -> Vec<u8> {
    serde_json::to_vec(&ExportSettings::new(&f.deps, &f.own).execute().unwrap()).unwrap()
}

fn resign(ring: &SqliteKeyRing, mut envelope: Value) -> Vec<u8> {
    envelope.as_object_mut().unwrap().remove("signature");
    let message = crate::settings::domain::transfer::signing_input(&envelope).unwrap();
    envelope["signature"] = Value::from(ring.sign(message.as_bytes()).unwrap());
    serde_json::to_vec(&envelope).unwrap()
}

fn edited(f: &Fixture, edit: impl FnOnce(&mut Value)) -> Value {
    let mut envelope: Value = serde_json::from_slice(&export_bytes(f)).unwrap();
    edit(&mut envelope);
    envelope
}

#[test]
fn an_export_carries_only_portable_settings_and_verifies_against_the_own_key() {
    let f = fixture(&[]);
    let bytes = export_bytes(&f);
    let text = String::from_utf8(bytes.clone()).unwrap();
    for forbidden in ["claude_bin", "webhook", "roots", "bind", "private"] {
        assert!(!text.contains(forbidden), "{forbidden} leaked");
    }
    let envelope: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(envelope["schema_version"], 1);
    assert_eq!(envelope["key_id"], f.own.identity().unwrap().key_id);
    let verified = VerifyImport::new(&f.own).execute(&bytes).unwrap();
    assert_eq!(verified.key_label, "this instance");
}

#[test]
fn tampering_with_any_signed_value_is_a_bad_signature() {
    let f = fixture(&[]);
    let tampered = edited(&f, |e| e["settings"]["gate"]["fail_on"] = json!("info"));
    let bytes = serde_json::to_vec(&tampered).unwrap();
    assert_eq!(VerifyImport::new(&f.own).execute(&bytes).unwrap_err(), TransferError::BadSignature);
    let renamed = edited(&f, |e| e["instance_id"] = json!("someone-else"));
    assert_eq!(
        VerifyImport::new(&f.own).execute(&serde_json::to_vec(&renamed).unwrap()).unwrap_err(),
        TransferError::BadSignature
    );
}

#[test]
fn a_file_signed_by_an_untrusted_key_is_refused_until_the_key_is_trusted() {
    let f = fixture(&[]);
    let peer = f.peer.identity().unwrap();
    let signed = resign(&f.peer, edited(&f, |e| e["key_id"] = json!(peer.key_id)));
    assert_eq!(
        VerifyImport::new(&f.own).execute(&signed).unwrap_err(),
        TransferError::UntrustedKey(peer.key_id.clone())
    );
    TrustKey::new(&f.own).execute(&peer.public_key, "staging").unwrap();
    assert_eq!(VerifyImport::new(&f.own).execute(&signed).unwrap().key_label, "staging");
    UntrustKey::new(&f.own).execute(&peer.key_id).unwrap();
    assert!(matches!(VerifyImport::new(&f.own).execute(&signed), Err(TransferError::UntrustedKey(_))));
}

#[test]
fn a_trusted_key_id_with_somebody_elses_signature_is_a_bad_signature() {
    let f = fixture(&[]);
    let peer = f.peer.identity().unwrap();
    TrustKey::new(&f.own).execute(&peer.public_key, "staging").unwrap();
    let forged = resign(&f.own, edited(&f, |e| e["key_id"] = json!(peer.key_id)));
    assert_eq!(VerifyImport::new(&f.own).execute(&forged).unwrap_err(), TransferError::BadSignature);
}

#[test]
fn unknown_schema_unknown_fields_invalid_values_and_oversize_files_are_rejected_with_reasons() {
    let f = fixture(&[]);
    let v = |envelope: Value| VerifyImport::new(&f.own).execute(&serde_json::to_vec(&envelope).unwrap());
    let own = |envelope: Value| resign(&f.own, envelope);
    let verify = |bytes: Vec<u8>| VerifyImport::new(&f.own).execute(&bytes);

    assert!(
        matches!(v(edited(&f, |e| e["schema_version"] = json!(2))), Err(TransferError::UnsupportedSchema(s)) if s == "2")
    );
    assert!(matches!(v(json!({"a": 1})), Err(TransferError::UnsupportedSchema(s)) if s == "missing"));
    assert!(
        matches!(verify(own(edited(&f, |e| e["extra"] = json!(1)))), Err(TransferError::UnknownFields(m)) if m.contains("extra"))
    );
    assert!(matches!(
        verify(own(edited(&f, |e| e["settings"]["dashboard"] = json!({"bind": "0.0.0.0:1"})))),
        Err(TransferError::UnknownFields(_))
    ));
    assert!(matches!(
        verify(own(edited(&f, |e| e["settings"]["llm"]["model"] = json!("opus")))),
        Err(TransferError::Invalid(e)) if e.field == "llm.model"
    ));
    assert!(matches!(VerifyImport::new(&f.own).execute(b"not json"), Err(TransferError::Malformed(_))));
    assert!(matches!(
        v(edited(&f, |e| e.as_object_mut().unwrap().remove("key_id").map(drop).unwrap())),
        Err(TransferError::Malformed(m)) if m.contains("key_id")
    ));
    let big = vec![b' '; MAX_IMPORT_BYTES + 1];
    assert_eq!(VerifyImport::new(&f.own).execute(&big).unwrap_err(), TransferError::TooLarge);
}

#[test]
fn the_preview_diffs_against_the_current_settings_and_flags_loosening() {
    let f = fixture(&[]);
    let loose = resign(
        &f.own,
        edited(&f, |e| {
            e["settings"]["gate"]["fail_on"] = json!("critical");
            e["settings"]["gate"]["min_confidence"] = json!("high");
            e["settings"]["llm"]["concurrency"] = json!(2);
        }),
    );
    let mut strict = crate::settings::domain::ServerConfig::default();
    strict.gate.fail_on = Severity::Minor;
    strict.gate.min_confidence = crate::review::application::Confidence::Low;
    f.store.save_raw(&strict, "t").unwrap();
    let deps =
        SettingsDeps::new(f.store.clone(), Arc::new(MemoryStore::default()), Arc::new(RwLock::new(strict)), env(&[]));
    let preview = PreviewImport::new(&deps, &f.own).execute(&loose).unwrap();
    let fields: Vec<&str> = preview.changes.iter().map(|c| c.field.as_str()).collect();
    assert_eq!(fields, ["gate.fail_on", "gate.min_confidence", "llm.concurrency"]);
    assert_eq!(preview.loosened.len(), 2, "{:?}", preview.loosened);
    assert_eq!(preview.key_label, "this instance");
}

#[test]
fn applying_an_import_overwrites_the_portable_keys_as_a_new_version_and_keeps_the_rest() {
    let f = fixture(&[]);
    let before = f.store.rows.lock().unwrap().len();
    let signed = resign(&f.own, edited(&f, |e| e["settings"]["report"]["min_severity"] = json!("major")));
    let applied = ApplyImport::new(&f.deps, &f.own)
        .execute(&signed, Some("team export.json"), ImportConfirmation::default())
        .unwrap();
    assert_eq!(applied.changed_fields, vec!["report.min_severity".to_string()]);
    let rows = f.store.rows.lock().unwrap();
    assert_eq!(rows.len(), before + 1);
    let last = rows.last().unwrap();
    assert_eq!(last.changed_by, "import:team_export.json");
    assert_eq!(last.config.dashboard, crate::settings::domain::ServerConfig::default().dashboard);
}

#[test]
fn a_loosening_import_needs_confirmation_and_a_locked_field_cannot_be_overwritten() {
    let f = fixture(&[]);
    let signed = resign(&f.own, edited(&f, |e| e["settings"]["gate"]["fail_on"] = json!("critical")));
    let strict = {
        let mut c = crate::settings::domain::ServerConfig::default();
        c.gate.fail_on = Severity::Minor;
        c
    };
    f.store.save_raw(&strict, "t").unwrap();
    *f.shared.write().unwrap() = strict;
    let refused = ApplyImport::new(&f.deps, &f.own).execute(&signed, None, ImportConfirmation::default()).unwrap_err();
    assert!(refused.to_string().contains("loosens the quality gate"), "{refused}");
    ApplyImport::new(&f.deps, &f.own)
        .execute(&signed, None, ImportConfirmation { loosening: true, checks: false })
        .unwrap();

    let locked = fixture(&[("QGATE_JIRA_ENABLED", "false")]);
    let enable = resign(&locked.own, edited(&locked, |e| e["settings"]["jira"]["enabled"] = json!(true)));
    let err = ApplyImport::new(&locked.deps, &locked.own)
        .execute(&enable, None, ImportConfirmation { loosening: true, checks: false })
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

#[test]
fn added_or_changed_check_commands_are_flagged_and_need_their_own_confirmation() {
    let f = fixture(&[]);
    let with_check = |command: &str| {
        resign(
            &f.own,
            edited(&f, |e| {
                e["settings"]["checks"] = json!([{ "name": "lint", "command": [command], "required": true, "timeout_secs": 60, "when_files": [] }]);
            }),
        )
    };
    let signed = with_check("make");
    let preview = PreviewImport::new(&f.deps, &f.own).execute(&signed).unwrap();
    assert_eq!(preview.check_commands, ["check lint runs: make"]);

    let refused = ApplyImport::new(&f.deps, &f.own).execute(&signed, None, ImportConfirmation::default()).unwrap_err();
    assert!(matches!(&refused, TransferError::ChecksUnconfirmed(found) if found.len() == 1), "{refused}");
    assert_eq!(refused.code(), "checks_unconfirmed");
    let confirmed = ImportConfirmation { loosening: false, checks: true };
    ApplyImport::new(&f.deps, &f.own).execute(&signed, None, confirmed).unwrap();

    let same = PreviewImport::new(&f.deps, &f.own).execute(&with_check("make")).unwrap();
    assert!(same.check_commands.is_empty(), "an unchanged command needs no confirmation");
    let changed = with_check("sh");
    assert_eq!(PreviewImport::new(&f.deps, &f.own).execute(&changed).unwrap().check_commands, ["check lint runs: sh"]);
}

#[test]
fn removing_a_check_or_ignoring_files_in_an_import_is_a_flagged_loosening() {
    let f = fixture(&[]);
    let signed = resign(&f.own, edited(&f, |e| e["settings"]["review"]["ignore"] = json!(["src/**"])));
    let preview = PreviewImport::new(&f.deps, &f.own).execute(&signed).unwrap();
    assert_eq!(preview.loosened, ["review.ignore now skips src/**"]);
    let refused = ApplyImport::new(&f.deps, &f.own).execute(&signed, None, ImportConfirmation::default()).unwrap_err();
    assert!(refused.to_string().contains("needs confirmation"), "{refused}");
}

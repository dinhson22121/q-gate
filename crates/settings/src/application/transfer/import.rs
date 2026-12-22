use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;

use super::ports::{GlobalRulesPort, KeyRing};
use crate::application::server_settings::{Applied, GetSettings, UpdateSettings, WebhookChange, latest_version};
use crate::application::{SettingsDeps, SettingsError};
use crate::domain::diff::{FieldChange, changes};
use crate::domain::transfer::{
    GlobalRulesDiff, MAX_IMPORT_BYTES, SignedExport, TransferError, diff_global_rules, parse_schema_version,
    parse_signed_export, signing_input, validate_global_rules,
};
use crate::domain::{PortableSettings, check_command_changes, config_loosenings};

const IMPORT_PREFIX: &str = "import:";
const MAX_LABEL_CHARS: usize = 64;
const STALE_EXPORT_DAYS: i64 = 30;
const OWN_KEY_LABEL: &str = "this instance";

#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedImport {
    pub export: SignedExport,
    pub key_label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportPreview {
    pub key_id: String,
    pub key_label: String,
    pub instance_id: String,
    pub exported_at: String,
    pub qgate_version: String,
    pub changes: Vec<FieldChange>,
    pub loosened: Vec<String>,
    pub check_commands: Vec<String>,
    pub warnings: Vec<String>,
    pub global_rules: GlobalRulesDiff,
}

pub struct VerifyImport<'a> {
    keys: &'a dyn KeyRing,
}

impl<'a> VerifyImport<'a> {
    pub fn new(keys: &'a dyn KeyRing) -> Self {
        Self { keys }
    }

    pub fn execute(&self, file: &[u8]) -> Result<VerifiedImport, TransferError> {
        if file.len() > MAX_IMPORT_BYTES {
            return Err(TransferError::TooLarge);
        }
        let envelope: Value = serde_json::from_slice(file).map_err(|e| TransferError::Malformed(e.to_string()))?;
        parse_schema_version(&envelope)?;
        let key_id = text_field(&envelope, "key_id")?;
        let signature = text_field(&envelope, "signature")?;
        let (public_key, key_label) = self.public_key_for(&key_id)?;
        let message = signing_input(&envelope)?;
        if !self.keys.verify(&public_key, message.as_bytes(), &signature) {
            return Err(TransferError::BadSignature);
        }
        let export = parse_signed_export(envelope)?;
        export.settings.validate().map_err(TransferError::Invalid)?;
        if let Some(rules) = &export.global_rules {
            validate_global_rules(rules).map_err(TransferError::Invalid)?;
        }
        Ok(VerifiedImport { export, key_label })
    }

    fn public_key_for(&self, key_id: &str) -> Result<(String, String), TransferError> {
        let storage = |e: SettingsError| TransferError::Storage(e.to_string());
        let own = self.keys.identity().map_err(storage)?;
        if own.key_id == key_id {
            return Ok((own.public_key, OWN_KEY_LABEL.into()));
        }
        let trusted = self.keys.trusted().map_err(storage)?;
        trusted
            .into_iter()
            .find(|key| key.key_id == key_id)
            .map(|key| (key.public_key, key.label))
            .ok_or_else(|| TransferError::UntrustedKey(key_id.to_string()))
    }
}

fn text_field(envelope: &Value, name: &str) -> Result<String, TransferError> {
    envelope
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| TransferError::Malformed(format!("`{name}` is missing or not a string")))
}

pub fn import_file_label(file_name: Option<&str>, key_id: &str) -> String {
    let cleaned: String = file_name
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .take(MAX_LABEL_CHARS)
        .collect();
    if cleaned.trim_matches('_').is_empty() { key_id.to_string() } else { cleaned }
}

pub fn import_changed_by(file_name: Option<&str>, key_id: &str) -> String {
    format!("{IMPORT_PREFIX}{}", import_file_label(file_name, key_id))
}

fn stale_warning(exported_at: &str, now: DateTime<Utc>) -> Option<String> {
    let age_days = now.signed_duration_since(DateTime::parse_from_rfc3339(exported_at).ok()?).num_days();
    (age_days > STALE_EXPORT_DAYS).then(|| format!("this file was exported {age_days} days ago and may be out of date"))
}

fn storage(e: SettingsError) -> TransferError {
    TransferError::Storage(e.to_string())
}

fn to_value(settings: &PortableSettings) -> Result<Value, TransferError> {
    serde_json::to_value(settings).map_err(|e| TransferError::Storage(format!("cannot serialize settings: {e}")))
}

pub struct PreviewImport<'a> {
    deps: &'a SettingsDeps,
    keys: &'a dyn KeyRing,
    global_rules: &'a dyn GlobalRulesPort,
}

impl<'a> PreviewImport<'a> {
    pub fn new(deps: &'a SettingsDeps, keys: &'a dyn KeyRing, global_rules: &'a dyn GlobalRulesPort) -> Self {
        Self { deps, keys, global_rules }
    }

    pub async fn execute(&self, file: &[u8]) -> Result<ImportPreview, TransferError> {
        let verified = VerifyImport::new(self.keys).execute(file)?;
        let current = GetSettings::new(self.deps).execute().map_err(storage)?.config;
        let now = PortableSettings::from_server(&current);
        let export = verified.export;
        let next = export.settings.applied_to(&current);
        let global_rules = match &export.global_rules {
            Some(incoming) => {
                let existing = self.global_rules.list_global_rules().await.map_err(storage)?;
                diff_global_rules(&existing, incoming)
            }
            None => GlobalRulesDiff::default(),
        };
        Ok(ImportPreview {
            loosened: [config_loosenings(&current, &next), self.deps.unmeasured_models(&current, &next)].concat(),
            check_commands: check_command_changes(&current.checks, &export.settings.checks),
            changes: changes(&to_value(&now)?, &to_value(&export.settings)?),
            warnings: stale_warning(&export.exported_at, Utc::now()).into_iter().collect(),
            global_rules,
            key_id: export.key_id,
            key_label: verified.key_label,
            instance_id: export.instance_id,
            exported_at: export.exported_at,
            qgate_version: export.qgate_version,
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportConfirmation {
    pub loosening: bool,
    pub checks: bool,
}

pub struct ApplyImport<'a> {
    deps: &'a SettingsDeps,
    keys: &'a dyn KeyRing,
    global_rules: &'a dyn GlobalRulesPort,
}

impl<'a> ApplyImport<'a> {
    pub fn new(deps: &'a SettingsDeps, keys: &'a dyn KeyRing, global_rules: &'a dyn GlobalRulesPort) -> Self {
        Self { deps, keys, global_rules }
    }

    pub async fn execute(
        &self,
        file: &[u8],
        file_name: Option<&str>,
        confirmation: ImportConfirmation,
    ) -> Result<Applied, TransferError> {
        let verified = VerifyImport::new(self.keys).execute(file)?;
        let current = GetSettings::new(self.deps).execute().map_err(storage)?.config;
        let check_commands = check_command_changes(&current.checks, &verified.export.settings.checks);
        if !check_commands.is_empty() && !confirmation.checks {
            return Err(TransferError::ChecksUnconfirmed(check_commands));
        }
        let patch = verified.export.settings.applied_to(&current);
        let changed_by = import_changed_by(file_name, &verified.export.key_id);
        let expected = latest_version(self.deps).map_err(storage)?;
        let applied = UpdateSettings::new(self.deps)
            .execute_as(patch, WebhookChange::Keep, &changed_by, expected, confirmation.loosening)
            .map_err(|e| match e {
                SettingsError::Invalid(error) => TransferError::Invalid(error),
                other => TransferError::Storage(other.to_string()),
            })?;
        if let Some(rules) = verified.export.global_rules {
            self.global_rules.replace_global_rules(rules).await.map_err(|e| {
                TransferError::Storage(format!("settings were applied, but replacing global rules failed: {e}"))
            })?;
        }
        Ok(applied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn exports_older_than_thirty_days_are_flagged() {
        let now = at("2026-12-10T00:00:00Z");
        assert!(stale_warning("2026-11-10T00:00:00Z", now).is_none(), "exactly 30 days is still fresh");
        assert!(stale_warning("2026-11-09T00:00:00Z", now).unwrap().contains("31 days ago"));
        assert!(stale_warning("not a date", now).is_none());
    }

    #[test]
    fn the_file_label_is_ascii_only_and_falls_back_to_the_key_id() {
        assert_eq!(import_file_label(Some("a\u{202E}b c.json"), "k1"), "a_b_c.json");
        assert_eq!(import_file_label(Some("\u{200B}"), "k1"), "k1");
    }
}

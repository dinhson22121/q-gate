use serde_json::{Value, json};

use super::ports::{GlobalRulesPort, KeyRing};
use crate::application::SettingsDeps;
use crate::application::server_settings::GetSettings;
use crate::domain::PortableSettings;
use crate::domain::transfer::{SCHEMA_VERSION, TransferError, signing_input};

pub struct ExportSettings<'a> {
    deps: &'a SettingsDeps,
    keys: &'a dyn KeyRing,
    global_rules: &'a dyn GlobalRulesPort,
}

impl<'a> ExportSettings<'a> {
    pub fn new(deps: &'a SettingsDeps, keys: &'a dyn KeyRing, global_rules: &'a dyn GlobalRulesPort) -> Self {
        Self { deps, keys, global_rules }
    }

    pub async fn execute(&self) -> Result<Value, TransferError> {
        let storage = |e: crate::application::SettingsError| TransferError::Storage(e.to_string());
        let view = GetSettings::new(self.deps).execute().map_err(storage)?;
        let identity = self.keys.identity().map_err(storage)?;
        let rules = self.global_rules.list_global_rules().await.map_err(storage)?;
        let settings = serde_json::to_value(PortableSettings::from_server(&view.config))
            .map_err(|e| TransferError::Storage(format!("cannot serialize settings: {e}")))?;
        let global_rules = serde_json::to_value(rules)
            .map_err(|e| TransferError::Storage(format!("cannot serialize global rules: {e}")))?;
        let mut envelope = json!({
            "schema_version": SCHEMA_VERSION,
            "qgate_version": env!("CARGO_PKG_VERSION"),
            "exported_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "instance_id": identity.instance_id,
            "key_id": identity.key_id,
            "settings": settings,
            "global_rules": global_rules,
        });
        let signature = self.keys.sign(signing_input(&envelope)?.as_bytes()).map_err(storage)?;
        envelope["signature"] = Value::String(signature);
        Ok(envelope)
    }
}

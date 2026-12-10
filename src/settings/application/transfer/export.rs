use serde_json::{Value, json};

use super::ports::KeyRing;
use crate::settings::application::SettingsDeps;
use crate::settings::application::server_settings::GetSettings;
use crate::settings::domain::PortableSettings;
use crate::settings::domain::transfer::{SCHEMA_VERSION, TransferError, signing_input};

pub struct ExportSettings<'a> {
    deps: &'a SettingsDeps,
    keys: &'a dyn KeyRing,
}

impl<'a> ExportSettings<'a> {
    pub fn new(deps: &'a SettingsDeps, keys: &'a dyn KeyRing) -> Self {
        Self { deps, keys }
    }

    pub fn execute(&self) -> Result<Value, TransferError> {
        let storage = |e: crate::settings::application::SettingsError| TransferError::Storage(e.to_string());
        let view = GetSettings::new(self.deps).execute().map_err(storage)?;
        let identity = self.keys.identity().map_err(storage)?;
        let settings = serde_json::to_value(PortableSettings::from_server(&view.config))
            .map_err(|e| TransferError::Storage(format!("cannot serialize settings: {e}")))?;
        let mut envelope = json!({
            "schema_version": SCHEMA_VERSION,
            "qgate_version": env!("CARGO_PKG_VERSION"),
            "exported_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "instance_id": identity.instance_id,
            "key_id": identity.key_id,
            "settings": settings,
        });
        let signature = self.keys.sign(signing_input(&envelope)?.as_bytes()).map_err(storage)?;
        envelope["signature"] = Value::String(signature);
        Ok(envelope)
    }
}

mod effective;
mod fields;
mod load;
mod ports;
mod secrets;
mod use_cases;

#[cfg(any(test, feature = "test-support"))]
pub mod fakes;
#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};

pub use effective::{EffectiveConfig, ResolveEffectiveConfig};
pub use load::{DEFAULTS_ORIGIN, LoadEffectiveSettings};
pub use ports::{EnvLookup, ModelEvidence, SeedConfigSource, ServerConfigStore, SettingsError, StoredSettings};
pub use secrets::{ClearSecret, SecretSource, SecretStatus, SetSecret};
pub use use_cases::{
    Applied, Confirmation, GetSettings, HistoryEntry, LockedField, PAGE_CHANGED_BY, RollbackSettings, SettingsHistory,
    SettingsView, UpdateSettings, WebhookChange, latest_version,
};

use super::SharedServerConfig;
use super::credentials::CredentialStore;
use crate::domain::ServerConfig;

pub struct SettingsDeps {
    store: Arc<dyn ServerConfigStore>,
    credentials: Arc<dyn CredentialStore>,
    shared: SharedServerConfig,
    env: EnvLookup,
    boot: RwLock<ServerConfig>,
    write_lock: Mutex<()>,
    model_evidence: Option<Arc<dyn ModelEvidence>>,
}

impl SettingsDeps {
    pub fn new(
        store: Arc<dyn ServerConfigStore>,
        credentials: Arc<dyn CredentialStore>,
        shared: SharedServerConfig,
        env: EnvLookup,
    ) -> Self {
        let boot = read_shared(&shared);
        Self {
            store,
            credentials,
            shared,
            env,
            boot: RwLock::new(boot),
            write_lock: Mutex::new(()),
            model_evidence: None,
        }
    }

    pub fn with_model_evidence(self, evidence: Arc<dyn ModelEvidence>) -> Self {
        Self { model_evidence: Some(evidence), ..self }
    }

    pub(crate) fn unmeasured_models(&self, current: &ServerConfig, next: &ServerConfig) -> Vec<String> {
        let (in_use, candidate) = (&current.llm.model, &next.llm.model);
        if in_use == candidate {
            return Vec::new();
        }
        self.model_evidence.iter().filter_map(|evidence| evidence.concern(in_use, candidate)).collect()
    }

    pub fn credential_store(&self) -> Arc<dyn CredentialStore> {
        self.credentials.clone()
    }

    pub fn credentials(&self) -> &dyn CredentialStore {
        self.credentials.as_ref()
    }

    pub fn rebase_applied(&self, fields: &[&str]) -> Result<(), SettingsError> {
        let current = read_shared(&self.shared);
        let mut boot = fields::to_json(&self.boot())?;
        let now = fields::to_json(&current)?;
        for field in fields {
            fields::copy(&now, &mut boot, field);
        }
        *self.boot.write().unwrap_or_else(PoisonError::into_inner) = fields::from_json(boot)?;
        Ok(())
    }

    fn boot(&self) -> ServerConfig {
        self.boot.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn write_guard(&self) -> MutexGuard<'_, ()> {
        self.write_lock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn effective(&self, raw: ServerConfig) -> ServerConfig {
        raw.with_env_overrides(|name| (self.env)(name))
    }

    fn replace_shared(&self, config: ServerConfig) {
        *self.shared.write().unwrap_or_else(PoisonError::into_inner) = config;
    }
}

fn read_shared(shared: &SharedServerConfig) -> ServerConfig {
    shared.read().unwrap_or_else(PoisonError::into_inner).clone()
}

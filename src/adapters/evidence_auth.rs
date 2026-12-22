use std::collections::BTreeMap;
use std::sync::Arc;

use qgate_evidence::application::{EnvironmentAuthStore, EvidenceError};
use qgate_evidence::domain::auth::{AccountStatus, FlowSecrets};
use qgate_settings::application::{CredentialName, CredentialStore, Secret};

pub struct CredentialEvidenceAuthStore {
    store: Arc<dyn CredentialStore>,
}

impl CredentialEvidenceAuthStore {
    pub fn new(store: Arc<dyn CredentialStore>) -> Self {
        Self { store }
    }

    fn load_map(&self) -> Result<BTreeMap<i64, FlowSecrets>, EvidenceError> {
        let secret = self
            .store
            .get(CredentialName::EvidenceLogins)
            .map_err(|e| EvidenceError::Storage(format!("cannot read evidence credentials: {e}")))?;
        match secret {
            None => Ok(BTreeMap::new()),
            Some(s) => serde_json::from_str(s.expose())
                .map_err(|e| EvidenceError::Storage(format!("corrupt evidence credentials: {e}"))),
        }
    }

    fn save_map(&self, map: &BTreeMap<i64, FlowSecrets>) -> Result<(), EvidenceError> {
        if map.is_empty() {
            return self
                .store
                .delete(CredentialName::EvidenceLogins)
                .map_err(|e| EvidenceError::Storage(format!("cannot clear evidence credentials: {e}")));
        }
        let encoded = serde_json::to_string(map)
            .map_err(|e| EvidenceError::Storage(format!("cannot encode evidence credentials: {e}")))?;
        self.store
            .set(CredentialName::EvidenceLogins, &Secret::new(encoded))
            .map_err(|e| EvidenceError::Storage(format!("cannot save evidence credentials: {e}")))
    }
}

impl EnvironmentAuthStore for CredentialEvidenceAuthStore {
    fn get_status(&self, env_id: i64) -> Result<AccountStatus, EvidenceError> {
        let map = self.load_map()?;
        Ok(match map.get(&env_id) {
            Some(acc) => AccountStatus { configured: true, username: acc.username.clone() },
            None => AccountStatus::default(),
        })
    }

    fn load_secrets(&self, env_id: i64) -> Result<Option<FlowSecrets>, EvidenceError> {
        let map = self.load_map()?;
        Ok(map.get(&env_id).cloned())
    }

    fn save(&self, env_id: i64, username: &str, password: &str) -> Result<AccountStatus, EvidenceError> {
        let username = username.trim();
        if username.is_empty() && password.is_empty() {
            return Err(EvidenceError::InvalidAccount("username or password is required".into()));
        }
        let mut map = self.load_map()?;
        let entry = FlowSecrets {
            username: (!username.is_empty()).then(|| username.to_string()),
            password: (!password.is_empty()).then(|| password.to_string()),
        };
        let status = AccountStatus { configured: true, username: entry.username.clone() };
        map.insert(env_id, entry);
        self.save_map(&map)?;
        Ok(status)
    }

    fn delete(&self, env_id: i64) -> Result<(), EvidenceError> {
        let mut map = self.load_map()?;
        if map.remove(&env_id).is_some() {
            self.save_map(&map)?;
        }
        Ok(())
    }
}

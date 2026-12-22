use futures::future::BoxFuture;
use serde::Serialize;

use crate::application::SettingsError;
use crate::domain::transfer::GlobalRuleTransfer;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeyIdentity {
    pub instance_id: String,
    pub key_id: String,
    pub public_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrustedKey {
    pub key_id: String,
    pub public_key: String,
    pub label: String,
    pub added_at: String,
}

pub trait KeyRing: Send + Sync {
    fn identity(&self) -> Result<KeyIdentity, SettingsError>;
    fn sign(&self, message: &[u8]) -> Result<String, SettingsError>;
    fn trusted(&self) -> Result<Vec<TrustedKey>, SettingsError>;
    fn trust(&self, public_key: &str, label: &str) -> Result<TrustedKey, SettingsError>;
    fn untrust(&self, key_id: &str) -> Result<bool, SettingsError>;
    fn verify(&self, public_key: &str, message: &[u8], signature: &str) -> bool;
}

pub trait GlobalRulesPort: Send + Sync {
    fn list_global_rules(&self) -> BoxFuture<'_, Result<Vec<GlobalRuleTransfer>, SettingsError>>;
    fn replace_global_rules(&self, rules: Vec<GlobalRuleTransfer>) -> BoxFuture<'_, Result<(), SettingsError>>;
}

#[derive(Default)]
pub struct NoopGlobalRules;

impl GlobalRulesPort for NoopGlobalRules {
    fn list_global_rules(&self) -> BoxFuture<'_, Result<Vec<GlobalRuleTransfer>, SettingsError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn replace_global_rules(&self, _rules: Vec<GlobalRuleTransfer>) -> BoxFuture<'_, Result<(), SettingsError>> {
        Box::pin(async { Ok(()) })
    }
}

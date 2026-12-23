use std::sync::Arc;

use crate::domain::{ServerConfig, ValidationError};

pub type EnvLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

#[derive(Debug, Clone, PartialEq)]
pub struct StoredSettings {
    pub version: i64,
    pub changed_by: String,
    pub created_at: String,
    pub config: ServerConfig,
    pub unmeasured_models: Vec<String>,
}

pub trait ServerConfigStore: Send + Sync {
    fn load_raw(&self) -> Result<Option<ServerConfig>, SettingsError>;
    fn save(&self, config: &ServerConfig, changed_by: &str, unmeasured_models: &[String])
    -> Result<i64, SettingsError>;
    fn save_raw(&self, config: &ServerConfig, changed_by: &str) -> Result<i64, SettingsError> {
        self.save(config, changed_by, &[])
    }
    fn seed(&self, config: &ServerConfig, changed_by: &str) -> Result<Option<i64>, SettingsError>;
    fn version(&self, version: i64) -> Result<Option<StoredSettings>, SettingsError>;
    fn recent(&self, limit: u32) -> Result<Vec<StoredSettings>, SettingsError>;
}

pub trait ModelEvidence: Send + Sync {
    /// Why `candidate` should not replace the model in use without a confirmation, if there is a reason.
    fn concern(&self, in_use: &str, candidate: &str) -> Option<String>;
}

pub trait SeedConfigSource: Send + Sync {
    fn origin(&self) -> &str;
    fn load(&self) -> Result<Option<ServerConfig>, SettingsError>;
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SettingsError {
    #[error("{0}")]
    Invalid(ValidationError),
    #[error("{field} is set by the environment variable {env_var}; change it in qgate.env and restart qgate")]
    Locked { field: String, env_var: &'static str },
    #[error("{field} is admin-only and cannot be changed over HTTP: set {env_var} in qgate.env and restart qgate")]
    AdminOnly { field: String, env_var: &'static str },
    #[error("{name} comes from the environment variable {env_var}; change or remove it in qgate.env and restart qgate")]
    SecretFromEnv { name: &'static str, env_var: &'static str },
    #[error("invalid secret: {0}")]
    InvalidSecret(&'static str),
    #[error("this change loosens the quality gate, uses an unmeasured model or changes a check command and needs confirmation: {}", .0.join("; "))]
    LooseningUnconfirmed(Vec<String>),
    #[error("settings version {0} does not exist")]
    VersionNotFound(i64),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Storage(String),
}

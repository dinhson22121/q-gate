pub mod credentials;
pub mod server_settings;
pub mod transfer;

pub use crate::domain::{
    AgentEffort, AgentsConfig, CheckConfig, Config, CredentialName, DesignCheck, Effort, FailAction, FigmaConfig,
    FigmaProvider, JiraConfig, JiraOverride, JiraProvider, LearnConfig, LlmProvider, OUTPUT_PLACEHOLDERS, OutputConfig,
    OutputFormat, Secret, ServerConfig, ServerLlmConfig, TestLanguage, ValidationError,
};
pub use credentials::{CredentialError, CredentialStore, delete_secret, resolve, store_secret};
pub use server_settings::{
    EffectiveConfig, EnvLookup, LoadEffectiveSettings, ModelEvidence, ResolveEffectiveConfig, SeedConfigSource,
    ServerConfigStore, SettingsDeps, SettingsError, StoredSettings,
};

pub type SharedServerConfig = std::sync::Arc<std::sync::RwLock<ServerConfig>>;

use super::SettingsDeps;
use super::ports::SettingsError;
use super::use_cases::latest_version;
use crate::settings::domain::{Config, ServerConfig};

#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveConfig {
    pub server: ServerConfig,
    pub review: Config,
    pub settings_version: i64,
}

pub struct ResolveEffectiveConfig<'a> {
    deps: &'a SettingsDeps,
}

impl<'a> ResolveEffectiveConfig<'a> {
    pub fn new(deps: &'a SettingsDeps) -> Self {
        Self { deps }
    }

    pub fn execute(&self) -> Result<EffectiveConfig, SettingsError> {
        let _guard = self.deps.write_guard();
        let server = super::read_shared(&self.deps.shared);
        let settings_version = latest_version(self.deps)?;
        Ok(EffectiveConfig { review: server.review_config(), server, settings_version })
    }
}

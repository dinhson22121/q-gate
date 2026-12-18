use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use qgate_changeover::application::RunActivity;
use qgate_clis::application::{ActivityProbe, CliConfigProvider, CliManager};
use qgate_clis::domain::{CliKind, Platform, VersionPolicy};
use qgate_clis::infrastructure::{DefaultAuthProbe, FsCliStore, ProcessSmokeChecker, VendorManifestClient};
use qgate_llm::{AGY_REQUIRED_FLAGS, CLAUDE_REQUIRED_FLAGS};
use qgate_settings::application::{LlmProvider, SharedServerConfig};

pub const NO_PROVIDER_READY_REASON: &str = "no AI provider ready: enable one in Settings";

pub fn cli_kind_for(provider: LlmProvider) -> CliKind {
    match provider {
        LlmProvider::Claude => CliKind::Claude,
        LlmProvider::Agy => CliKind::Agy,
    }
}

pub fn required_smoke_flags() -> HashMap<CliKind, Vec<String>> {
    let mut map = HashMap::new();
    map.insert(CliKind::Claude, CLAUDE_REQUIRED_FLAGS.iter().map(|s| (*s).to_string()).collect());
    map.insert(CliKind::Agy, AGY_REQUIRED_FLAGS.iter().map(|s| (*s).to_string()).collect());
    map
}

struct SettingsCliConfigProvider {
    server: SharedServerConfig,
}

impl CliConfigProvider for SettingsCliConfigProvider {
    fn version_policy(&self, cli: CliKind) -> VersionPolicy {
        let llm = match self.server.read() {
            Ok(cfg) => cfg.llm.clone(),
            Err(poisoned) => poisoned.into_inner().llm.clone(),
        };
        let raw = match cli {
            CliKind::Claude => llm.claude_version.as_str(),
            CliKind::Agy => llm.agy_version.as_str(),
        };
        VersionPolicy::parse_for(cli, raw).unwrap_or(VersionPolicy::Auto)
    }

    fn external_override(&self, cli: CliKind) -> Option<PathBuf> {
        let llm = match self.server.read() {
            Ok(cfg) => cfg.llm.clone(),
            Err(poisoned) => poisoned.into_inner().llm.clone(),
        };
        let raw = match cli {
            CliKind::Claude => llm.claude_bin.trim(),
            CliKind::Agy => llm.agy_bin.trim(),
        };
        if raw.is_empty() { None } else { Some(PathBuf::from(raw)) }
    }
}

struct RunActivityProbe {
    activity: Arc<RunActivity>,
}

impl ActivityProbe for RunActivityProbe {
    fn active_runs(&self) -> usize {
        self.activity.running()
    }
}

pub fn build_cli_manager(data_dir: &Path, server: SharedServerConfig, activity: Arc<RunActivity>) -> Arc<CliManager> {
    let platform = Platform::current().unwrap_or(Platform::LinuxX64);
    CliManager::new(
        platform,
        Arc::new(FsCliStore::new(data_dir.join("clis"))),
        Arc::new(VendorManifestClient::production()),
        Arc::new(VendorManifestClient::production()),
        Arc::new(ProcessSmokeChecker::new(required_smoke_flags())),
        Arc::new(DefaultAuthProbe::from_env()),
        Arc::new(SettingsCliConfigProvider { server }),
        Arc::new(RunActivityProbe { activity }),
    )
}

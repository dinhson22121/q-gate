use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::error::CliError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliKind {
    Claude,
    Agy,
}

impl CliKind {
    pub const ALL: [Self; 2] = [Self::Claude, Self::Agy];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Agy => "Antigravity (agy)",
        }
    }

    pub fn binary_name(self) -> &'static str {
        self.as_str()
    }

    pub fn self_update_disable_env(self) -> (&'static str, &'static str) {
        match self {
            Self::Claude => ("DISABLE_AUTOUPDATER", "1"),
            Self::Agy => ("AGY_CLI_DISABLE_AUTO_UPDATE", "1"),
        }
    }

    pub fn allowed_hosts(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &["downloads.claude.ai"],
            Self::Agy => &["antigravity-cli-auto-updater-974169037036.us-central1.run.app", "storage.googleapis.com"],
        }
    }
}

impl fmt::Display for CliKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for CliKind {
    type Err = CliError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "claude" => Ok(Self::Claude),
            "agy" => Ok(Self::Agy),
            other => Err(CliError::UnknownCli(other.to_string())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentState {
    Off,
    Downloading,
    Verifying,
    Ready,
    Updating,
    Error,
    External,
}

impl ComponentState {
    pub fn is_active_transfer(self) -> bool {
        matches!(self, Self::Downloading | Self::Verifying | Self::Updating)
    }

    pub fn is_usable(self) -> bool {
        matches!(self, Self::Ready | Self::Updating | Self::External)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", content = "version", rename_all = "snake_case")]
pub enum VersionPolicy {
    #[default]
    Auto,
    Frozen,
    Pinned(String),
}

impl VersionPolicy {
    pub fn parse_for(cli: CliKind, raw: &str) -> Result<Self, CliError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
            return Ok(Self::Auto);
        }
        if trimmed.eq_ignore_ascii_case("frozen") || trimmed.eq_ignore_ascii_case("pinned") {
            return match cli {
                CliKind::Agy => Ok(Self::Frozen),
                CliKind::Claude => Err(CliError::InvalidPolicy(
                    "claude requires a semver version (e.g. 2.1.114) or 'auto'".to_string(),
                )),
            };
        }
        match cli {
            CliKind::Claude => {
                if !is_valid_semver(trimmed) {
                    return Err(CliError::InvalidPolicy(format!("invalid semver '{trimmed}' for claude")));
                }
                Ok(Self::Pinned(trimmed.to_string()))
            }
            CliKind::Agy => Err(CliError::InvalidPolicy(
                "antigravity only supports 'auto' or 'frozen' (upstream manifest has no checksums for older versions)"
                    .to_string(),
            )),
        }
    }

    pub fn allows_update(&self) -> bool {
        !matches!(self, Self::Frozen)
    }
}

pub fn is_valid_semver(s: &str) -> bool {
    if s.is_empty() || s.len() > 64 {
        return false;
    }
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (s, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return false;
    }
    if !parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
        return false;
    }
    if let Some(pre) = pre
        && (pre.is_empty()
            || !pre.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
            || pre.contains(".."))
    {
        return false;
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthState {
    Ready,
    Missing,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthStatus {
    pub status: AuthState,
    pub detail: String,
}

impl AuthStatus {
    pub fn ready(detail: impl Into<String>) -> Self {
        Self { status: AuthState::Ready, detail: detail.into() }
    }

    pub fn missing(detail: impl Into<String>) -> Self {
        Self { status: AuthState::Missing, detail: detail.into() }
    }

    pub fn unknown(detail: impl Into<String>) -> Self {
        Self { status: AuthState::Unknown, detail: detail.into() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentStatus {
    pub id: CliKind,
    pub state: ComponentState,
    pub installed_version: Option<String>,
    pub available_version: Option<String>,
    pub external_path: Option<String>,
    pub policy: VersionPolicy,
    pub progress: Option<DownloadProgress>,
    pub auth: AuthStatus,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    LinuxX64,
    LinuxArm64,
    DarwinArm64,
    DarwinX64,
}

impl Platform {
    pub fn current() -> Result<Self, CliError> {
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("linux", "x86_64") => Ok(Self::LinuxX64),
            ("linux", "aarch64") => Ok(Self::LinuxArm64),
            ("macos", "aarch64") => Ok(Self::DarwinArm64),
            ("macos", "x86_64") => Ok(Self::DarwinX64),
            (os, arch) => Err(CliError::UnsupportedPlatform(format!("{os}/{arch}"))),
        }
    }

    pub fn claude_platform_key(self) -> &'static str {
        match self {
            Self::LinuxX64 => "linux-x64",
            Self::LinuxArm64 => "linux-arm64",
            Self::DarwinArm64 => "darwin-arm64",
            Self::DarwinX64 => "darwin-x64",
        }
    }

    pub fn agy_manifest_filename(self) -> &'static str {
        match self {
            Self::LinuxX64 => "linux_amd64.json",
            Self::LinuxArm64 => "linux_arm64.json",
            Self::DarwinArm64 => "darwin_arm64.json",
            Self::DarwinX64 => "darwin_amd64.json",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_kind_parses_and_exposes_metadata() {
        assert_eq!("claude".parse::<CliKind>().unwrap(), CliKind::Claude);
        assert_eq!("agy".parse::<CliKind>().unwrap(), CliKind::Agy);
        assert!("codex".parse::<CliKind>().is_err());
        assert_eq!(CliKind::Claude.self_update_disable_env(), ("DISABLE_AUTOUPDATER", "1"));
        assert_eq!(CliKind::Agy.self_update_disable_env(), ("AGY_CLI_DISABLE_AUTO_UPDATE", "1"));
        assert_eq!(CliKind::Claude.to_string(), "claude");
        assert_eq!(CliKind::Agy.to_string(), "agy");
        assert_eq!(CliKind::Claude.display_name(), "Claude Code");
        assert_eq!(CliKind::Agy.display_name(), "Antigravity (agy)");
    }

    #[test]
    fn version_policy_rules_differ_for_claude_and_agy() {
        assert_eq!(VersionPolicy::parse_for(CliKind::Claude, "").unwrap(), VersionPolicy::Auto);
        assert_eq!(VersionPolicy::parse_for(CliKind::Claude, "auto").unwrap(), VersionPolicy::Auto);
        assert_eq!(
            VersionPolicy::parse_for(CliKind::Claude, "2.1.114").unwrap(),
            VersionPolicy::Pinned("2.1.114".to_string())
        );
        assert!(VersionPolicy::parse_for(CliKind::Claude, "frozen").is_err());
        assert!(VersionPolicy::parse_for(CliKind::Claude, "../1.0.0").is_err());

        assert_eq!(VersionPolicy::parse_for(CliKind::Agy, "auto").unwrap(), VersionPolicy::Auto);
        assert_eq!(VersionPolicy::parse_for(CliKind::Agy, "frozen").unwrap(), VersionPolicy::Frozen);
        assert_eq!(VersionPolicy::parse_for(CliKind::Agy, "pinned").unwrap(), VersionPolicy::Frozen);
        assert!(VersionPolicy::parse_for(CliKind::Agy, "1.2.3").is_err());
        assert!(!VersionPolicy::Frozen.allows_update());
        assert!(VersionPolicy::Auto.allows_update());
    }

    #[test]
    fn semver_validation_rejects_traversal_and_junk() {
        assert!(is_valid_semver("1.0.0"));
        assert!(is_valid_semver("2.1.114-rc.1"));
        assert!(!is_valid_semver(""));
        assert!(!is_valid_semver("1.0"));
        assert!(!is_valid_semver("1.0.0/../../etc"));
        assert!(!is_valid_semver("1.0.0-a..b"));
        assert!(!is_valid_semver("v1.0.0"));
    }

    #[test]
    fn component_state_helpers() {
        assert!(ComponentState::Downloading.is_active_transfer());
        assert!(ComponentState::Verifying.is_active_transfer());
        assert!(ComponentState::Updating.is_active_transfer());
        assert!(!ComponentState::Ready.is_active_transfer());
        assert!(ComponentState::Ready.is_usable());
        assert!(ComponentState::Updating.is_usable());
        assert!(ComponentState::External.is_usable());
        assert!(!ComponentState::Off.is_usable());
    }

    #[test]
    fn platform_keys_match_vendor_manifests() {
        assert_eq!(Platform::LinuxX64.claude_platform_key(), "linux-x64");
        assert_eq!(Platform::LinuxArm64.claude_platform_key(), "linux-arm64");
        assert_eq!(Platform::LinuxX64.agy_manifest_filename(), "linux_amd64.json");
        assert_eq!(Platform::LinuxArm64.agy_manifest_filename(), "linux_arm64.json");
        assert!(Platform::current().is_ok());
    }
}

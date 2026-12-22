use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::agents::{AgentsConfig, FigmaConfig};
use super::config::{
    CheckConfig, Config, Effort, GateConfig, LlmConfig, LlmProvider, ReportConfig, ReviewConfig, WatchConfig,
    inherited_effort,
};
use super::jira::{JiraConfig, JiraOverride};
use super::legacy::LegacyField;
use super::output::OutputConfig;
use super::validation::{ValidationError, ValidationResult, require_http_url, require_range};
use qgate_egress::application::{DEFAULT_ALLOWED_HOSTS as DEFAULT_RUNNER_HOSTS, validate_allowed_hosts};

const DEFAULT_CLAUDE_BIN: &str = "";
const DEFAULT_AGY_BIN: &str = "";
const DEFAULT_CLI_VERSION_POLICY: &str = "auto";
const DEFAULT_CLI_TIMEOUT_SECS: u64 = 600;
const MAX_CLI_TIMEOUT_SECS: u64 = 6 * 60 * 60;
const DEFAULT_BIND: &str = "127.0.0.1:3690";
const DEFAULT_ALLOWED_HOSTS: [&str; 2] = ["localhost", "127.0.0.1"];
const DEFAULT_REPOS_ROOT: &str = "/repos";
const DEFAULT_SCAN_DEPTH: u32 = 3;
const MAX_SCAN_DEPTH: u32 = 10;
const DEFAULT_POLL_INTERVAL_SECS: u64 = 2;
const MAX_POLL_INTERVAL_SECS: u64 = 3600;
const DEFAULT_MAX_CONCURRENT_REVIEWS: usize = 2;
const MAX_CONCURRENT_REVIEWS: usize = 16;
const DEFAULT_LOCAL_CASE_CAP: usize = 20;
const MAX_LOCAL_CASE_CAP: usize = 500;
const DEFAULT_LEARN_REFRESH_DAYS: u32 = 7;
const MAX_LEARN_REFRESH_DAYS: u32 = 90;
const DEFAULT_BASE_MAX_PARTS: usize = 12;
const MAX_BASE_MAX_PARTS: usize = 50;
const DEFAULT_REMOTE: &str = "origin";
const LIST_SEPARATOR: char = ',';
const DEFAULT_DRAIN_TIMEOUT_SECS: u64 = 600;
const MIN_DRAIN_TIMEOUT_SECS: u64 = 10;
const MAX_DRAIN_TIMEOUT_SECS: u64 = 24 * 60 * 60;
const DEFAULT_RESTART_COOLDOWN_SECS: u64 = 30;
const MAX_RESTART_COOLDOWN_SECS: u64 = 60 * 60;

pub const ENV_BIND: &str = "QGATE_BIND";
pub const ENV_REPOS_ROOT: &str = "QGATE_REPOS_ROOT";
pub const ENV_REPOS_AUTO_SCAN: &str = "QGATE_REPOS_AUTO_SCAN";
pub const ENV_WEBHOOK_URL: &str = "QGATE_WEBHOOK_URL";
pub const ENV_CLAUDE_BIN: &str = "QGATE_CLAUDE_BIN";
pub const ENV_AGY_BIN: &str = "QGATE_AGY_BIN";
pub const ENV_CLAUDE_VERSION: &str = "QGATE_CLAUDE_VERSION";
pub const ENV_AGY_VERSION: &str = "QGATE_AGY_VERSION";
pub const ENV_CLI_TIMEOUT_SECS: &str = "QGATE_CLI_TIMEOUT_SECS";
pub const ENV_JIRA_BASE_URL: &str = "JIRA_BASE_URL";
pub const ENV_JIRA_ENABLED: &str = "QGATE_JIRA_ENABLED";
pub const ENV_OUTPUT_DIR: &str = "QGATE_OUTPUT_DIR";
pub const ENV_FIGMA_API_BASE_URL: &str = "QGATE_FIGMA_API_BASE_URL";
pub const ENV_FIGMA_MCP_URL: &str = "QGATE_FIGMA_MCP_URL";
pub const ENV_RUN_REPO_CHECKS: &str = "QGATE_RUN_REPO_CHECKS";
pub const ENV_WATCH_BASE_BRANCH: &str = "QGATE_WATCH_BASE_BRANCH";
pub const ENV_QUALITY_ENABLED: &str = "QGATE_QUALITY_ENABLED";
pub const ENV_REGRESSION_ENABLED: &str = "QGATE_REGRESSION_ENABLED";
pub const ENV_REDTEAM_ALLOWED_TARGETS: &str = "QGATE_REDTEAM_ALLOWED_TARGETS";
pub const ENV_REDTEAM_ISOLATED_TARGETS: &str = "QGATE_REDTEAM_ISOLATED_TARGETS";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DashboardConfig {
    pub bind: String,
    pub allowed_hosts: Vec<String>,
}

impl Default for DashboardConfig {
    fn default() -> Self {
        Self { bind: DEFAULT_BIND.into(), allowed_hosts: DEFAULT_ALLOWED_HOSTS.iter().map(|h| h.to_string()).collect() }
    }
}

impl DashboardConfig {
    pub fn bind_addr(&self) -> Result<SocketAddr, ValidationError> {
        self.bind.parse().map_err(|_| {
            ValidationError::new("dashboard.bind", format!("must be an IP:port address, got '{}'", self.bind))
        })
    }

    fn validate(&self) -> ValidationResult {
        self.bind_addr()?;
        if self.allowed_hosts.is_empty() {
            return Err(ValidationError::new("dashboard.allowed_hosts", "must list at least one host"));
        }
        if self.allowed_hosts.iter().any(|h| h.trim().is_empty() || h.contains(char::is_whitespace)) {
            return Err(ValidationError::new(
                "dashboard.allowed_hosts",
                "hosts must be non-empty and contain no spaces",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReposConfig {
    pub roots: Vec<String>,
    pub scan_depth: u32,
    pub auto_scan: bool,
}

impl Default for ReposConfig {
    fn default() -> Self {
        Self { roots: vec![DEFAULT_REPOS_ROOT.into()], scan_depth: DEFAULT_SCAN_DEPTH, auto_scan: false }
    }
}

impl ReposConfig {
    pub fn scanned_roots(&self) -> &[String] {
        if self.auto_scan { &self.roots } else { &[] }
    }

    fn validate(&self) -> ValidationResult {
        if self.roots.is_empty() {
            return Err(ValidationError::new("repos.roots", "must list at least one directory"));
        }
        if let Some(root) = self.roots.iter().find(|r| !Path::new(r).is_absolute()) {
            return Err(ValidationError::new("repos.roots", format!("must be absolute paths, got '{root}'")));
        }
        require_range("repos.scan_depth", self.scan_depth, 1, MAX_SCAN_DEPTH)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotifyConfig {
    pub webhook_url: String,
}

impl NotifyConfig {
    fn validate(&self) -> ValidationResult {
        if self.webhook_url.is_empty() {
            return Ok(());
        }
        require_http_url("notify.webhook_url", &self.webhook_url)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerWatchConfig {
    pub enabled: bool,
    pub review_on_push: bool,
    pub poll_interval_secs: u64,
    pub max_concurrent_reviews: usize,
    pub run_repo_checks: bool,
    pub remote: String,
    pub base_branch: String,
}

impl Default for ServerWatchConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            review_on_push: true,
            poll_interval_secs: DEFAULT_POLL_INTERVAL_SECS,
            max_concurrent_reviews: DEFAULT_MAX_CONCURRENT_REVIEWS,
            run_repo_checks: true,
            remote: DEFAULT_REMOTE.into(),
            base_branch: String::new(),
        }
    }
}

impl ServerWatchConfig {
    fn validate(&self) -> ValidationResult {
        require_range("watch.poll_interval_secs", self.poll_interval_secs, 1, MAX_POLL_INTERVAL_SECS)?;
        require_range("watch.max_concurrent_reviews", self.max_concurrent_reviews, 1, MAX_CONCURRENT_REVIEWS)?;
        require_ref_token("watch.remote", &self.remote, false)?;
        require_ref_token("watch.base_branch", &self.base_branch, true)
    }
}

pub(super) fn require_ref_token(field: &str, value: &str, allow_empty: bool) -> ValidationResult {
    if value.is_empty() {
        return if allow_empty { Ok(()) } else { Err(ValidationError::new(field, "must not be empty")) };
    }
    if value.starts_with('-') || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ValidationError::new(field, "must not start with '-' or contain whitespace or control characters"));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChangeoverConfig {
    pub drain_timeout_secs: u64,
    pub restart_cooldown_secs: u64,
}

impl Default for ChangeoverConfig {
    fn default() -> Self {
        Self { drain_timeout_secs: DEFAULT_DRAIN_TIMEOUT_SECS, restart_cooldown_secs: DEFAULT_RESTART_COOLDOWN_SECS }
    }
}

impl ChangeoverConfig {
    fn validate(&self) -> ValidationResult {
        require_range(
            "changeover.drain_timeout_secs",
            self.drain_timeout_secs,
            MIN_DRAIN_TIMEOUT_SECS,
            MAX_DRAIN_TIMEOUT_SECS,
        )?;
        require_range("changeover.restart_cooldown_secs", self.restart_cooldown_secs, 0, MAX_RESTART_COOLDOWN_SECS)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QualityConfig {
    pub enabled: bool,
}

impl Default for QualityConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LearnConfig {
    pub refresh_days: u32,
    pub auto_cases: bool,
}

impl Default for LearnConfig {
    fn default() -> Self {
        Self { refresh_days: DEFAULT_LEARN_REFRESH_DAYS, auto_cases: false }
    }
}

impl LearnConfig {
    fn validate(&self) -> ValidationResult {
        require_range("learn.refresh_days", self.refresh_days, 1, MAX_LEARN_REFRESH_DAYS)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EvalConfig {
    pub auto_import: bool,
    pub local_case_cap: usize,
    #[serde(default, skip_serializing, rename = "base_auto_build")]
    pub(crate) legacy_base_auto_build: Option<bool>,
    #[serde(default, skip_serializing, rename = "base_refresh_days")]
    legacy_base_refresh_days: LegacyField,
    pub base_max_parts: usize,
}

impl Default for EvalConfig {
    fn default() -> Self {
        Self {
            auto_import: true,
            local_case_cap: DEFAULT_LOCAL_CASE_CAP,
            legacy_base_auto_build: None,
            legacy_base_refresh_days: LegacyField,
            base_max_parts: DEFAULT_BASE_MAX_PARTS,
        }
    }
}

impl EvalConfig {
    fn validate(&self) -> ValidationResult {
        require_range("eval.local_case_cap", self.local_case_cap, 1, MAX_LOCAL_CASE_CAP)?;
        require_range("eval.base_max_parts", self.base_max_parts, 1, MAX_BASE_MAX_PARTS)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RegressionConfig {
    pub enabled: bool,
}

impl Default for RegressionConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

fn deserialize_legacy_bin<'de, D>(deserializer: D, legacy_default: &str) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    if raw.trim() == legacy_default { Ok(String::new()) } else { Ok(raw) }
}

fn deserialize_claude_bin<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_legacy_bin(deserializer, "claude")
}

fn deserialize_agy_bin<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_legacy_bin(deserializer, "agy")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerLlmConfig {
    pub provider: LlmProvider,
    #[serde(default, deserialize_with = "deserialize_claude_bin")]
    pub claude_bin: String,
    #[serde(default, deserialize_with = "deserialize_agy_bin")]
    pub agy_bin: String,
    pub claude_version: String,
    pub agy_version: String,
    pub timeout_secs: u64,
    pub model: String,
    pub agy_model: String,
    pub effort: Effort,
    pub concurrency: usize,
    pub audit_findings: bool,
    pub audit_model: String,
    #[serde(with = "inherited_effort")]
    pub audit_effort: Option<Effort>,
    #[serde(default, skip_serializing, rename = "base_url")]
    legacy_base_url: LegacyField,
}

impl Default for ServerLlmConfig {
    fn default() -> Self {
        let review = LlmConfig::default();
        Self {
            provider: review.provider,
            claude_bin: DEFAULT_CLAUDE_BIN.into(),
            agy_bin: DEFAULT_AGY_BIN.into(),
            claude_version: DEFAULT_CLI_VERSION_POLICY.into(),
            agy_version: DEFAULT_CLI_VERSION_POLICY.into(),
            timeout_secs: DEFAULT_CLI_TIMEOUT_SECS,
            model: review.model,
            agy_model: review.agy_model,
            effort: review.effort,
            concurrency: review.concurrency,
            audit_findings: review.audit_findings,
            audit_model: review.audit_model,
            audit_effort: review.audit_effort,
            legacy_base_url: LegacyField,
        }
    }
}

impl ServerLlmConfig {
    fn validate(&self) -> ValidationResult {
        validate_claude_version_policy(&self.claude_version)?;
        validate_agy_version_policy(&self.agy_version)?;
        require_range("llm.timeout_secs", self.timeout_secs, 1, MAX_CLI_TIMEOUT_SECS)
    }
}

fn validate_claude_version_policy(raw: &str) -> ValidationResult {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return Ok(());
    }
    let (core, pre) = match trimmed.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (trimmed, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    let valid_core = parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let valid_pre = pre.is_none_or(|p| {
        !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') && !p.contains("..")
    });
    if trimmed.len() <= 64 && valid_core && valid_pre {
        return Ok(());
    }
    Err(ValidationError::new("llm.claude_version", "must be 'auto' or a semver version (e.g. 2.1.114)"))
}

fn validate_agy_version_policy(raw: &str) -> ValidationResult {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("auto")
        || trimmed.eq_ignore_ascii_case("frozen")
        || trimmed.eq_ignore_ascii_case("pinned")
    {
        return Ok(());
    }
    Err(ValidationError::new(
        "llm.agy_version",
        "must be 'auto' or 'frozen' (upstream manifest has no checksums for older versions)",
    ))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RunnerConfig {
    pub allowed_hosts: Vec<String>,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self { allowed_hosts: DEFAULT_RUNNER_HOSTS.iter().map(|h| h.to_string()).collect() }
    }
}

impl RunnerConfig {
    fn validate(&self) -> ValidationResult {
        validate_allowed_hosts(&self.allowed_hosts).map_err(|e| ValidationError::new("runner.allowed_hosts", e))
    }
}

const DEFAULT_REDTEAM_ALLOWED_TARGETS: [&str; 3] = ["127.0.0.1", "localhost", "::1"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RedteamConfig {
    pub allowed_targets: Vec<String>,
    pub isolated_targets: Vec<String>,
}

impl Default for RedteamConfig {
    fn default() -> Self {
        Self {
            allowed_targets: DEFAULT_REDTEAM_ALLOWED_TARGETS.iter().map(|h| h.to_string()).collect(),
            isolated_targets: Vec::new(),
        }
    }
}

impl RedteamConfig {
    fn validate(&self) -> ValidationResult {
        if self.allowed_targets.iter().any(|h| h.trim().is_empty() || h.contains(char::is_whitespace)) {
            return Err(ValidationError::new(
                "redteam.allowed_targets",
                "hosts must be non-empty and contain no spaces",
            ));
        }
        if self.isolated_targets.iter().any(|h| h.trim().is_empty() || h.contains(char::is_whitespace)) {
            return Err(ValidationError::new(
                "redteam.isolated_targets",
                "hosts must be non-empty and contain no spaces",
            ));
        }
        Ok(())
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct LearnConfigWire {
    refresh_days: Option<u32>,
    auto_cases: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ServerConfigWire {
    dashboard: DashboardConfig,
    repos: ReposConfig,
    notify: NotifyConfig,
    watch: ServerWatchConfig,
    quality: QualityConfig,
    regression: RegressionConfig,
    llm: ServerLlmConfig,
    jira: JiraConfig,
    agents: AgentsConfig,
    figma: FigmaConfig,
    output: OutputConfig,
    redteam: RedteamConfig,
    runner: RunnerConfig,
    eval: EvalConfig,
    learn: LearnConfigWire,
    changeover: ChangeoverConfig,
    gate: GateConfig,
    report: ReportConfig,
    review: ReviewConfig,
    checks: Vec<CheckConfig>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "ServerConfigWire")]
pub struct ServerConfig {
    pub dashboard: DashboardConfig,
    pub repos: ReposConfig,
    pub notify: NotifyConfig,
    pub watch: ServerWatchConfig,
    pub quality: QualityConfig,
    pub regression: RegressionConfig,
    pub llm: ServerLlmConfig,
    pub jira: JiraConfig,
    pub agents: AgentsConfig,
    pub figma: FigmaConfig,
    pub output: OutputConfig,
    pub redteam: RedteamConfig,
    pub runner: RunnerConfig,
    pub eval: EvalConfig,
    pub learn: LearnConfig,
    pub changeover: ChangeoverConfig,
    pub gate: GateConfig,
    pub report: ReportConfig,
    pub review: ReviewConfig,
    pub checks: Vec<CheckConfig>,
}

impl From<ServerConfigWire> for ServerConfig {
    fn from(mut wire: ServerConfigWire) -> Self {
        let legacy_refresh = wire.agents.architecture.legacy_rulebook_refresh_days.take();
        let legacy_auto_cases = wire.eval.legacy_base_auto_build.take();
        let defaults = LearnConfig::default();
        let learn = LearnConfig {
            refresh_days: wire.learn.refresh_days.or(legacy_refresh).unwrap_or(defaults.refresh_days),
            auto_cases: wire.learn.auto_cases.or(legacy_auto_cases).unwrap_or(defaults.auto_cases),
        };
        Self {
            dashboard: wire.dashboard,
            repos: wire.repos,
            notify: wire.notify,
            watch: wire.watch,
            quality: wire.quality,
            regression: wire.regression,
            llm: wire.llm,
            jira: wire.jira,
            agents: wire.agents,
            figma: wire.figma,
            output: wire.output,
            redteam: wire.redteam,
            runner: wire.runner,
            eval: wire.eval,
            learn,
            changeover: wire.changeover,
            gate: wire.gate,
            report: wire.report,
            review: wire.review,
            checks: wire.checks,
        }
    }
}

impl ServerConfig {
    pub fn review_config(&self) -> Config {
        let mut llm = LlmConfig::default();
        llm.provider = self.llm.provider;
        llm.model.clone_from(&self.llm.model);
        llm.agy_model.clone_from(&self.llm.agy_model);
        llm.effort = self.llm.effort;
        llm.concurrency = self.llm.concurrency;
        llm.audit_findings = self.llm.audit_findings;
        llm.audit_model.clone_from(&self.llm.audit_model);
        llm.audit_effort = self.llm.audit_effort;
        Config {
            llm,
            gate: self.gate.clone(),
            report: self.report.clone(),
            review: self.review.clone(),
            checks: self.checks.clone(),
            jira: JiraOverride {
                enabled: Some(self.jira.enabled),
                ac_field: Some(self.jira.ac_field.clone()),
                key_pattern_projects: Some(self.jira.key_pattern_projects.clone()),
            },
            watch: WatchConfig {
                enabled: self.watch.enabled,
                review_on_push: self.watch.review_on_push,
                base_branch: self.watch.base_branch.clone(),
            },
        }
    }

    pub fn validate(&self) -> ValidationResult {
        self.review_config().validate()?;
        self.dashboard.validate()?;
        self.repos.validate()?;
        self.notify.validate()?;
        self.watch.validate()?;
        self.llm.validate()?;
        self.jira.validate("jira")?;
        self.agents.validate()?;
        self.figma.validate()?;
        self.output.validate()?;
        self.redteam.validate()?;
        self.runner.validate()?;
        self.eval.validate()?;
        self.learn.validate()?;
        self.changeover.validate()
    }

    pub fn with_env_overrides(mut self, env: impl Fn(&str) -> Option<String>) -> Self {
        for (entry, value) in active_env_overrides(&env) {
            (entry.apply)(&mut self, &value);
        }
        self
    }
}

#[derive(Clone, Copy)]
pub struct EnvOverride {
    pub env_var: &'static str,
    pub field: &'static str,
    apply: fn(&mut ServerConfig, &str),
}

impl std::fmt::Debug for EnvOverride {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvOverride").field("env_var", &self.env_var).field("field", &self.field).finish()
    }
}

pub const ENV_OVERRIDES: [EnvOverride; 20] = [
    EnvOverride { env_var: ENV_BIND, field: "dashboard.bind", apply: |c, v| c.dashboard.bind = v.into() },
    EnvOverride { env_var: ENV_REPOS_ROOT, field: "repos.roots", apply: |c, v| c.repos.roots = split_list(v) },
    EnvOverride {
        env_var: ENV_REPOS_AUTO_SCAN,
        field: "repos.auto_scan",
        apply: |c, v| c.repos.auto_scan = parse_flag(v),
    },
    EnvOverride {
        env_var: ENV_WEBHOOK_URL,
        field: "notify.webhook_url",
        apply: |c, v| c.notify.webhook_url = v.into(),
    },
    EnvOverride { env_var: ENV_CLAUDE_BIN, field: "llm.claude_bin", apply: |c, v| c.llm.claude_bin = v.into() },
    EnvOverride { env_var: ENV_AGY_BIN, field: "llm.agy_bin", apply: |c, v| c.llm.agy_bin = v.into() },
    EnvOverride {
        env_var: ENV_CLAUDE_VERSION,
        field: "llm.claude_version",
        apply: |c, v| c.llm.claude_version = v.into(),
    },
    EnvOverride { env_var: ENV_AGY_VERSION, field: "llm.agy_version", apply: |c, v| c.llm.agy_version = v.into() },
    EnvOverride {
        env_var: ENV_CLI_TIMEOUT_SECS,
        field: "llm.timeout_secs",
        apply: |c, v| c.llm.timeout_secs = v.trim().parse().unwrap_or(c.llm.timeout_secs),
    },
    EnvOverride { env_var: ENV_JIRA_BASE_URL, field: "jira.base_url", apply: |c, v| c.jira.base_url = v.into() },
    EnvOverride { env_var: ENV_JIRA_ENABLED, field: "jira.enabled", apply: |c, v| c.jira.enabled = parse_flag(v) },
    EnvOverride { env_var: ENV_OUTPUT_DIR, field: "output.dir", apply: |c, v| c.output.dir = v.into() },
    EnvOverride {
        env_var: ENV_FIGMA_API_BASE_URL,
        field: "figma.api_base_url",
        apply: |c, v| c.figma.api_base_url = v.into(),
    },
    EnvOverride { env_var: ENV_FIGMA_MCP_URL, field: "figma.mcp_url", apply: |c, v| c.figma.mcp_url = v.into() },
    EnvOverride {
        env_var: ENV_RUN_REPO_CHECKS,
        field: "watch.run_repo_checks",
        apply: |c, v| c.watch.run_repo_checks = parse_flag(v),
    },
    EnvOverride {
        env_var: ENV_WATCH_BASE_BRANCH,
        field: "watch.base_branch",
        apply: |c, v| c.watch.base_branch = v.into(),
    },
    EnvOverride {
        env_var: ENV_QUALITY_ENABLED,
        field: "quality.enabled",
        apply: |c, v| c.quality.enabled = parse_flag(v),
    },
    EnvOverride {
        env_var: ENV_REGRESSION_ENABLED,
        field: "regression.enabled",
        apply: |c, v| c.regression.enabled = parse_flag(v),
    },
    EnvOverride {
        env_var: ENV_REDTEAM_ALLOWED_TARGETS,
        field: "redteam.allowed_targets",
        apply: |c, v| c.redteam.allowed_targets = split_list(v),
    },
    EnvOverride {
        env_var: ENV_REDTEAM_ISOLATED_TARGETS,
        field: "redteam.isolated_targets",
        apply: |c, v| c.redteam.isolated_targets = split_list(v),
    },
];

pub const ADMIN_ONLY_FIELDS: [&str; 12] = [
    "repos.auto_scan",
    "llm.claude_bin",
    "llm.agy_bin",
    "llm.claude_version",
    "llm.agy_version",
    "llm.timeout_secs",
    "jira.base_url",
    "figma.api_base_url",
    "figma.mcp_url",
    "watch.base_branch",
    "redteam.allowed_targets",
    "redteam.isolated_targets",
];
pub const WEBHOOK_URL_FIELD: &str = "notify.webhook_url";
pub const RUN_REPO_CHECKS_FIELD: &str = "watch.run_repo_checks";

pub fn admin_env_var(field: &str) -> Option<&'static str> {
    ENV_OVERRIDES.iter().find(|entry| entry.field == field).map(|entry| entry.env_var)
}

pub const RESTART_REQUIRED_FIELDS: [&str; 6] = [
    "repos.roots",
    "repos.scan_depth",
    "watch.poll_interval_secs",
    "watch.max_concurrent_reviews",
    "watch.remote",
    "watch.base_branch",
];

pub const CONTAINER_RESTART_FIELDS: [&str; 2] = ["dashboard.bind", "dashboard.allowed_hosts"];

pub fn active_env_overrides(env: &impl Fn(&str) -> Option<String>) -> Vec<(EnvOverride, String)> {
    ENV_OVERRIDES
        .iter()
        .filter_map(|entry| {
            let value = env(entry.env_var).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())?;
            Some((*entry, value))
        })
        .collect()
}

fn parse_flag(value: &str) -> bool {
    matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

fn split_list(value: &str) -> Vec<String> {
    value.split(LIST_SEPARATOR).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn defaults_are_valid() {
        let config = ServerConfig::default();
        assert!(config.validate().is_ok());
        assert_eq!(config.dashboard.bind_addr().map(|a| a.port()), Ok(3690));
        assert_eq!(config.repos.roots, vec!["/repos".to_string()]);
        assert_eq!(config.watch.max_concurrent_reviews, 2);
        assert_eq!(config.watch.remote, "origin");
        assert_eq!(config.watch.base_branch, "");
        assert_eq!((config.llm.claude_bin.as_str(), config.llm.timeout_secs), ("", 600));
        assert_eq!((config.llm.claude_version.as_str(), config.llm.agy_version.as_str()), ("auto", "auto"));
    }

    #[test]
    fn cli_version_policy_validation_differs_between_claude_and_agy() {
        let mut config = ServerConfig::default();
        config.llm.claude_version = "2.1.114".into();
        config.llm.agy_version = "frozen".into();
        assert!(config.validate().is_ok());

        config.llm.claude_version = "frozen".into();
        assert_eq!(config.validate().unwrap_err().field, "llm.claude_version");

        config.llm.claude_version = "auto".into();
        config.llm.agy_version = "1.2.3".into();
        assert_eq!(config.validate().unwrap_err().field, "llm.agy_version");
    }

    #[test]
    fn legacy_bare_cli_defaults_normalize_to_empty_on_load_but_env_override_stays_explicit() {
        let from_json: ServerConfig =
            serde_json::from_str(r#"{"llm":{"claude_bin":"claude","agy_bin":"agy"}}"#).unwrap();
        assert_eq!(from_json.llm.claude_bin, "");
        assert_eq!(from_json.llm.agy_bin, "");

        let from_toml: ServerConfig = toml::from_str("[llm]\nclaude_bin = \"claude\"\nagy_bin = \"agy\"\n").unwrap();
        assert_eq!(from_toml.llm.claude_bin, "");
        assert_eq!(from_toml.llm.agy_bin, "");

        let custom: ServerConfig =
            serde_json::from_str(r#"{"llm":{"claude_bin":"/opt/claude","agy_bin":"/opt/agy"}}"#).unwrap();
        assert_eq!(custom.llm.claude_bin, "/opt/claude");
        assert_eq!(custom.llm.agy_bin, "/opt/agy");

        let with_env = from_json.with_env_overrides(env(&[(ENV_CLAUDE_BIN, "claude"), (ENV_AGY_BIN, "agy")]));
        assert_eq!(with_env.llm.claude_bin, "claude");
        assert_eq!(with_env.llm.agy_bin, "agy");
    }

    #[test]
    fn settings_saved_with_the_removed_base_url_still_load() {
        let config: ServerConfig = toml::from_str("[llm]\nbase_url = \"https://api.anthropic.com\"\n").unwrap();
        assert_eq!(config, ServerConfig::default());
        let written: toml::Value = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert!(written["llm"].get("base_url").is_none());
        let json: ServerConfig = serde_json::from_str(r#"{"llm":{"base_url":"http://127.0.0.1:4000"}}"#).unwrap();
        assert_eq!(json.llm.claude_bin, "");
    }

    #[test]
    fn runner_hosts_default_to_package_registries_may_be_empty_and_must_be_host_names() {
        let mut config = ServerConfig::default();
        assert!(config.runner.allowed_hosts.iter().any(|h| h == "proxy.golang.org"));
        config.runner.allowed_hosts.clear();
        assert!(config.validate().is_ok(), "an empty list is an offline runner");
        config.runner.allowed_hosts = vec!["https://github.com".into()];
        assert_eq!(config.validate().unwrap_err().field, "runner.allowed_hosts");
    }

    #[test]
    fn the_auditor_settings_reach_the_review_and_are_validated() {
        let mut config: ServerConfig =
            toml::from_str("[llm]\naudit_model = \"claude-fable-5-2\"\naudit_effort = \"max\"\n").unwrap();
        assert!(config.validate().is_ok());
        assert_eq!(config.review_config().llm.auditor(), ("claude-fable-5-2", Effort::Max));
        assert_eq!(config.review_config().llm.model, ServerConfig::default().llm.model);
        config.llm.audit_model = "opus".into();
        assert_eq!(config.validate().unwrap_err().field, "llm.audit_model");
    }

    #[test]
    fn an_unparsable_timeout_env_keeps_the_configured_value() {
        let config = ServerConfig::default().with_env_overrides(env(&[(ENV_CLI_TIMEOUT_SECS, "soon")]));
        assert_eq!(config.llm.timeout_secs, 600);
    }

    #[test]
    fn env_overrides_replace_common_fields() {
        let config = ServerConfig::default().with_env_overrides(env(&[
            (ENV_BIND, "0.0.0.0:9000"),
            (ENV_REPOS_ROOT, "/repos/a, /repos/b,,"),
            (ENV_WEBHOOK_URL, "http://ntfy/qgate"),
            (ENV_CLAUDE_BIN, "/opt/claude/bin/claude"),
            (ENV_CLI_TIMEOUT_SECS, "900"),
            (ENV_JIRA_BASE_URL, "https://acme.atlassian.net"),
            (ENV_OUTPUT_DIR, "/data/reviews"),
        ]));
        assert_eq!(config.dashboard.bind, "0.0.0.0:9000");
        assert_eq!(config.repos.roots, vec!["/repos/a".to_string(), "/repos/b".to_string()]);
        assert_eq!(config.notify.webhook_url, "http://ntfy/qgate");
        assert_eq!((config.llm.claude_bin.as_str(), config.llm.timeout_secs), ("/opt/claude/bin/claude", 900));
        assert_eq!(config.jira.base_url, "https://acme.atlassian.net");
        assert_eq!(config.output.dir, "/data/reviews");
        assert!(config.validate().is_ok());
    }

    #[test]
    fn quality_and_regression_default_on_and_env_overrides_turn_them_off() {
        let defaults = ServerConfig::default();
        assert!(defaults.quality.enabled && defaults.regression.enabled);
        let off = ServerConfig::default()
            .with_env_overrides(env(&[(ENV_QUALITY_ENABLED, "false"), (ENV_REGRESSION_ENABLED, "0")]));
        assert!(!off.quality.enabled && !off.regression.enabled);
        let on = off.with_env_overrides(env(&[(ENV_QUALITY_ENABLED, "true")]));
        assert!(on.quality.enabled && !on.regression.enabled);
    }

    #[test]
    fn empty_env_values_are_ignored() {
        let config = ServerConfig::default().with_env_overrides(env(&[(ENV_BIND, "  ")]));
        assert_eq!(config, ServerConfig::default());
    }

    #[test]
    fn invalid_values_are_rejected_with_field_path() {
        let base = ServerConfig::default();
        let mut cases = Vec::new();
        let mut c = base.clone();
        c.dashboard.bind = "localhost".into();
        cases.push((c, "dashboard.bind"));
        let mut c = base.clone();
        c.dashboard.allowed_hosts = vec![];
        cases.push((c, "dashboard.allowed_hosts"));
        let mut c = base.clone();
        c.dashboard.allowed_hosts = vec!["a b".into()];
        cases.push((c, "dashboard.allowed_hosts"));
        let mut c = base.clone();
        c.repos.roots = vec![];
        cases.push((c, "repos.roots"));
        let mut c = base.clone();
        c.repos.roots = vec!["relative/dir".into()];
        cases.push((c, "repos.roots"));
        let mut c = base.clone();
        c.repos.scan_depth = 0;
        cases.push((c, "repos.scan_depth"));
        let mut c = base.clone();
        c.notify.webhook_url = "not-a-url".into();
        cases.push((c, "notify.webhook_url"));
        let mut c = base.clone();
        c.watch.poll_interval_secs = 0;
        cases.push((c, "watch.poll_interval_secs"));
        let mut c = base.clone();
        c.watch.max_concurrent_reviews = 17;
        cases.push((c, "watch.max_concurrent_reviews"));
        let mut c = base.clone();
        c.watch.remote = String::new();
        cases.push((c, "watch.remote"));
        let mut c = base.clone();
        c.watch.base_branch = "bad branch".into();
        cases.push((c, "watch.base_branch"));
        let mut c = base.clone();
        c.llm.claude_version = "not-a-semver".into();
        cases.push((c, "llm.claude_version"));
        let mut c = base.clone();
        c.llm.timeout_secs = 0;
        cases.push((c, "llm.timeout_secs"));
        let mut c = base.clone();
        c.jira.base_url = "http://jira.example.com".into();
        cases.push((c, "jira.base_url"));
        let mut c = base.clone();
        c.eval.local_case_cap = 0;
        cases.push((c, "eval.local_case_cap"));
        let mut c = base.clone();
        c.eval.local_case_cap = MAX_LOCAL_CASE_CAP + 1;
        cases.push((c, "eval.local_case_cap"));
        let mut c = base.clone();
        c.learn.refresh_days = 0;
        cases.push((c, "learn.refresh_days"));
        let mut c = base.clone();
        c.learn.refresh_days = MAX_LEARN_REFRESH_DAYS + 1;
        cases.push((c, "learn.refresh_days"));
        let mut c = base.clone();
        c.eval.base_max_parts = MAX_BASE_MAX_PARTS + 1;
        cases.push((c, "eval.base_max_parts"));
        let mut c = base;
        c.output.path_template = "{repo}/{nope}.md".into();
        cases.push((c, "output.path_template"));
        for (config, field) in cases {
            assert_eq!(config.validate().unwrap_err().field, field);
        }
    }

    #[test]
    fn jira_can_be_enabled_from_env() {
        let enabled = ServerConfig::default().with_env_overrides(env(&[(ENV_JIRA_ENABLED, "TRUE")]));
        assert!(enabled.jira.enabled);
        let disabled = enabled.with_env_overrides(env(&[(ENV_JIRA_ENABLED, "0")]));
        assert!(!disabled.jira.enabled);
    }

    #[test]
    fn active_overrides_name_their_field_and_skip_blank_values() {
        let active = active_env_overrides(&env(&[(ENV_JIRA_BASE_URL, " https://a.atlassian.net "), (ENV_BIND, " ")]));
        assert_eq!(active.len(), 1);
        assert_eq!(
            (active[0].0.field, active[0].0.env_var, active[0].1.as_str()),
            ("jira.base_url", ENV_JIRA_BASE_URL, "https://a.atlassian.net")
        );
        assert!(format!("{:?}", active[0].0).contains("jira.base_url"));
        assert_eq!(ENV_OVERRIDES.len(), 20);
    }

    #[test]
    fn admin_only_fields_are_settable_from_env() {
        let config = ServerConfig::default().with_env_overrides(env(&[
            (ENV_FIGMA_API_BASE_URL, "https://figma.proxy.example"),
            (ENV_FIGMA_MCP_URL, "https://mcp.proxy.example/mcp"),
            (ENV_RUN_REPO_CHECKS, "off"),
            (ENV_WATCH_BASE_BRANCH, "develop"),
            (ENV_REPOS_AUTO_SCAN, "true"),
        ]));
        assert_eq!(config.figma.api_base_url, "https://figma.proxy.example");
        assert_eq!(config.figma.mcp_url, "https://mcp.proxy.example/mcp");
        assert!(!config.watch.run_repo_checks);
        assert_eq!(config.watch.base_branch, "develop");
        assert!(config.repos.auto_scan);
        assert!(config.validate().is_ok());
        for field in ADMIN_ONLY_FIELDS.iter().chain([&WEBHOOK_URL_FIELD, &RUN_REPO_CHECKS_FIELD]) {
            assert!(admin_env_var(field).is_some(), "{field} needs an env override");
        }
        assert_eq!(admin_env_var("agents.model"), None);
    }

    #[test]
    fn scanning_is_off_by_default_so_no_root_is_scanned() {
        let config = ReposConfig::default();
        assert!(!config.auto_scan);
        assert!(config.scanned_roots().is_empty());
        let scanning = ReposConfig { auto_scan: true, ..config };
        assert_eq!(scanning.scanned_roots(), [DEFAULT_REPOS_ROOT.to_string()]);
    }

    #[test]
    fn migrates_legacy_build_and_rulebook_refresh_fields_into_learn_config() {
        let old_json = r#"{
            "agents": { "architecture": { "rulebook_refresh_days": 14 } },
            "eval": { "base_auto_build": true, "base_refresh_days": 21, "base_max_parts": 15 }
        }"#;
        let migrated: ServerConfig = serde_json::from_str(old_json).unwrap();
        assert_eq!(migrated.learn.refresh_days, 14);
        assert!(migrated.learn.auto_cases);
        assert_eq!(migrated.eval.base_max_parts, 15);
        let serialized = serde_json::to_string(&migrated).unwrap();
        assert!(!serialized.contains("rulebook_refresh_days"), "{serialized}");
        assert!(!serialized.contains("base_auto_build"), "{serialized}");
        assert!(!serialized.contains("base_refresh_days"), "{serialized}");

        let both_toml = r#"
[agents.architecture]
rulebook_refresh_days = 30

[eval]
base_auto_build = true
base_refresh_days = 45

[learn]
refresh_days = 7
auto_cases = false
"#;
        let both: ServerConfig = toml::from_str(both_toml).unwrap();
        assert_eq!(both.learn.refresh_days, 7);
        assert!(!both.learn.auto_cases);
    }
}

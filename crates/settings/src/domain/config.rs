use serde::{Deserialize, Serialize};

use super::jira::{JiraConfig, JiraOverride, require_command};
use super::legacy::LegacyField;
use super::server::require_ref_token;
use super::validation::{ValidationError, ValidationResult, require_non_empty, require_range};
use qgate_llm::is_pinned_model_id;
use qgate_review::application::{Category, CheckSpec, Confidence, GatePolicy, Severity, UnverifiablePolicy};
use qgate_review::domain::checks::{MAX_WHEN_FILE_CHARS, MAX_WHEN_FILES};

const DEFAULT_MODEL: &str = "claude-opus-5-5";
pub(super) const DEFAULT_AGY_MODEL: &str = "gemini-4-neon-medium";
const MODEL_NOT_PINNED: &str = "must be a full, pinned model id such as claude-opus-5-5 (aliases like opus, sonnet, haiku, default, best, -latest and [1m] variants are not allowed)";
const DEFAULT_CONCURRENCY: usize = 4;
const MIN_CONCURRENCY: usize = 1;
const MAX_CONCURRENCY: usize = 16;
const DEFAULT_MAX_FILE_KB: u64 = 300;
const MAX_FILE_KB_LIMIT: u64 = 10 * 1024;
const BYTES_PER_KB: u64 = 1024;
const DEFAULT_CHECK_TIMEOUT_SECS: u64 = 600;
const MAX_CHECK_TIMEOUT_SECS: u64 = 6 * 60 * 60;
const DEFAULT_GUIDELINE_FILES: [&str; 4] = ["CLAUDE.md", "AGENTS.md", "CONTRIBUTING.md", ".qgate/guidelines.md"];

pub const BUILTIN_IGNORE_PATTERNS: &[&str] = &[
    "**/package-lock.json",
    "**/npm-shrinkwrap.json",
    "**/yarn.lock",
    "**/pnpm-lock.yaml",
    "**/bun.lockb",
    "**/Cargo.lock",
    "**/go.sum",
    "**/poetry.lock",
    "**/Pipfile.lock",
    "**/uv.lock",
    "**/composer.lock",
    "**/Gemfile.lock",
    "**/gradle.lockfile",
    "**/packages.lock.json",
    "**/vendor/**",
    "**/node_modules/**",
    "**/dist/**",
    "**/build/**",
    "**/target/**",
    "**/*.min.js",
    "**/*.min.mjs",
    "**/*.min.cjs",
    "**/*.min.css",
    "**/*.map",
    "**/*.pb.go",
    "**/*.pb.gw.go",
    "**/*_pb2.py",
    "**/*_pb2_grpc.py",
    "**/*.pb.h",
    "**/*.pb.cc",
    "**/*.pb.ts",
    "**/*_pb.js",
    "**/*_pb.d.ts",
    "**/*.generated.*",
    "**/*.snap",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    #[default]
    High,
    Xhigh,
    Max,
}

impl std::str::FromStr for Effort {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        [Self::Low, Self::Medium, Self::High, Self::Xhigh, Self::Max]
            .into_iter()
            .find(|effort| effort.as_str() == value)
            .ok_or_else(|| format!("`{value}` is not one of low, medium, high, xhigh, max"))
    }
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

pub(super) mod inherited_effort {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    use super::Effort;

    pub fn serialize<S: Serializer>(effort: &Option<Effort>, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(effort.map_or("", Effort::as_str))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Effort>, D::Error> {
        let value = String::deserialize(deserializer)?;
        if value.is_empty() { Ok(None) } else { value.parse().map(Some).map_err(D::Error::custom) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LlmProvider {
    #[default]
    Claude,
    Agy,
}

impl LlmProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Agy => "agy",
        }
    }
}

impl std::str::FromStr for LlmProvider {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "claude" => Ok(Self::Claude),
            "agy" => Ok(Self::Agy),
            _ => Err(format!("`{value}` is not one of claude, agy")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmConfig {
    pub provider: LlmProvider,
    pub model: String,
    pub agy_model: String,
    pub effort: Effort,
    pub concurrency: usize,
    pub audit_findings: bool,
    pub audit_model: String,
    #[serde(with = "inherited_effort")]
    pub audit_effort: Option<Effort>,
    #[serde(default, skip_serializing, rename = "max_tokens")]
    legacy_max_tokens: LegacyField,
    #[serde(default, skip_serializing, rename = "fallbacks")]
    legacy_fallbacks: LegacyField,
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            provider: LlmProvider::default(),
            model: DEFAULT_MODEL.into(),
            agy_model: DEFAULT_AGY_MODEL.into(),
            effort: Effort::default(),
            concurrency: DEFAULT_CONCURRENCY,
            audit_findings: true,
            audit_model: String::new(),
            audit_effort: None,
            legacy_max_tokens: LegacyField,
            legacy_fallbacks: LegacyField,
        }
    }
}

impl LlmConfig {
    pub fn active_model(&self) -> &str {
        match self.provider {
            LlmProvider::Claude => self.model.as_str(),
            LlmProvider::Agy => self.agy_model.as_str(),
        }
    }

    pub fn auditor(&self) -> (&str, Effort) {
        let model = if self.audit_model.is_empty() { self.active_model() } else { self.audit_model.as_str() };
        (model, self.audit_effort.unwrap_or(self.effort))
    }

    fn validate(&self) -> ValidationResult {
        require_non_empty("llm.model", &self.model)?;
        if !is_pinned_model_id(&self.model) {
            return Err(ValidationError::new("llm.model", MODEL_NOT_PINNED));
        }
        require_non_empty("llm.agy_model", &self.agy_model)?;
        if !is_pinned_model_id(&self.agy_model) {
            return Err(ValidationError::new("llm.agy_model", MODEL_NOT_PINNED));
        }
        if !self.audit_model.is_empty() && !is_pinned_model_id(&self.audit_model) {
            return Err(ValidationError::new("llm.audit_model", MODEL_NOT_PINNED));
        }
        require_range("llm.concurrency", self.concurrency, MIN_CONCURRENCY, MAX_CONCURRENCY)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GateConfig {
    pub fail_on: Severity,
    pub categories: Vec<Category>,
    pub min_confidence: Confidence,
    pub fail_on_unmet_criteria: bool,
    pub fail_on_incomplete: bool,
    pub require_reproduce_for_critical: bool,
    pub unverifiable: UnverifiablePolicy,
}

impl Default for GateConfig {
    fn default() -> Self {
        let policy = GatePolicy::default();
        Self {
            fail_on: policy.fail_on,
            categories: policy.categories,
            min_confidence: policy.min_confidence,
            fail_on_unmet_criteria: policy.fail_on_unmet_criteria,
            fail_on_incomplete: policy.fail_on_incomplete,
            require_reproduce_for_critical: policy.require_reproduce_for_critical,
            unverifiable: policy.unverifiable,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReportConfig {
    pub min_severity: Severity,
    pub min_confidence: Confidence,
}

impl Default for ReportConfig {
    fn default() -> Self {
        Self { min_severity: Severity::Minor, min_confidence: Confidence::Medium }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewConfig {
    pub ignore: Vec<String>,
    pub guidelines: String,
    pub guideline_files: Vec<String>,
    pub max_file_kb: u64,
}

impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            ignore: Vec::new(),
            guidelines: String::new(),
            guideline_files: DEFAULT_GUIDELINE_FILES.iter().map(|s| s.to_string()).collect(),
            max_file_kb: DEFAULT_MAX_FILE_KB,
        }
    }
}

impl ReviewConfig {
    fn validate(&self) -> ValidationResult {
        require_range("review.max_file_kb", self.max_file_kb, 1, MAX_FILE_KB_LIMIT)?;
        if self.ignore.iter().any(|p| p.trim().is_empty()) {
            return Err(ValidationError::new("review.ignore", "patterns must not be empty"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CheckConfig {
    pub name: String,
    pub command: Vec<String>,
    pub required: bool,
    pub timeout_secs: u64,
    pub when_files: Vec<String>,
}

impl Default for CheckConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            command: Vec::new(),
            required: true,
            timeout_secs: DEFAULT_CHECK_TIMEOUT_SECS,
            when_files: Vec::new(),
        }
    }
}

impl CheckConfig {
    fn validate(&self, index: usize) -> ValidationResult {
        let field = |name: &str| format!("checks[{index}].{name}");
        require_non_empty(&field("name"), &self.name)?;
        require_command(&field("command"), &self.command)?;
        require_range(&field("timeout_secs"), self.timeout_secs, 1, MAX_CHECK_TIMEOUT_SECS)?;
        self.validate_when_files(&field("when_files"))
    }

    fn validate_when_files(&self, field: &str) -> ValidationResult {
        if self.when_files.len() > MAX_WHEN_FILES {
            return Err(ValidationError::new(field, format!("at most {MAX_WHEN_FILES} paths are allowed")));
        }
        if self.when_files.iter().any(|path| path.chars().count() > MAX_WHEN_FILE_CHARS) {
            return Err(ValidationError::new(field, format!("paths are limited to {MAX_WHEN_FILE_CHARS} characters")));
        }
        for path in &self.when_files {
            let escapes = path.starts_with('/') || path.split('/').any(|part| part == "..");
            if path.trim().is_empty() || escapes || path.contains('\0') {
                return Err(ValidationError::new(
                    field,
                    format!("'{path}' must be a relative path inside the repository"),
                ));
            }
        }
        Ok(())
    }

    fn to_spec(&self) -> CheckSpec {
        CheckSpec {
            name: self.name.clone(),
            command: self.command.clone(),
            required: self.required,
            timeout_secs: self.timeout_secs,
            when_files: self.when_files.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WatchConfig {
    pub enabled: bool,
    #[serde(alias = "review_on_commit")]
    pub review_on_push: bool,
    pub base_branch: String,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self { enabled: true, review_on_push: true, base_branch: String::new() }
    }
}

impl WatchConfig {
    fn validate(&self) -> ValidationResult {
        require_ref_token("watch.base_branch", &self.base_branch, true)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub llm: LlmConfig,
    pub gate: GateConfig,
    pub report: ReportConfig,
    pub review: ReviewConfig,
    pub checks: Vec<CheckConfig>,
    pub jira: JiraOverride,
    pub watch: WatchConfig,
}

impl Config {
    pub fn validate(&self) -> ValidationResult {
        self.llm.validate()?;
        self.review.validate()?;
        for (index, check) in self.checks.iter().enumerate() {
            check.validate(index)?;
        }
        self.validate_unique_check_names()?;
        self.watch.validate()?;
        self.jira.validate("jira")
    }

    fn validate_unique_check_names(&self) -> ValidationResult {
        for (index, check) in self.checks.iter().enumerate() {
            if self.checks[..index].iter().any(|earlier| earlier.name == check.name) {
                return Err(ValidationError::new(
                    format!("checks[{index}].name"),
                    format!("duplicate check name '{}'", check.name),
                ));
            }
        }
        Ok(())
    }

    pub fn gate_policy(&self) -> GatePolicy {
        GatePolicy {
            fail_on: self.gate.fail_on,
            categories: self.gate.categories.clone(),
            min_confidence: self.gate.min_confidence,
            fail_on_unmet_criteria: self.gate.fail_on_unmet_criteria,
            fail_on_incomplete: self.gate.fail_on_incomplete,
            require_reproduce_for_critical: self.gate.require_reproduce_for_critical,
            unverifiable: self.gate.unverifiable,
            ..GatePolicy::default()
        }
    }

    pub fn check_specs(&self) -> Vec<CheckSpec> {
        self.checks.iter().map(CheckConfig::to_spec).collect()
    }

    pub fn ignore_patterns(&self) -> Vec<String> {
        let mut patterns: Vec<String> = BUILTIN_IGNORE_PATTERNS.iter().map(|p| p.to_string()).collect();
        for pattern in &self.review.ignore {
            if !patterns.contains(pattern) {
                patterns.push(pattern.clone());
            }
        }
        patterns
    }

    pub fn max_file_bytes(&self) -> usize {
        usize::try_from(self.review.max_file_kb.saturating_mul(BYTES_PER_KB)).unwrap_or(usize::MAX)
    }

    pub fn jira(&self, defaults: &JiraConfig) -> JiraConfig {
        self.jira.apply_to(defaults)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: &str) -> CheckConfig {
        CheckConfig { name: name.into(), command: vec!["go".into(), "test".into()], ..CheckConfig::default() }
    }

    #[test]
    fn defaults_are_valid_and_match_documented_values() {
        let config = Config::default();
        assert!(config.validate().is_ok());
        assert_eq!(config.llm.model, "claude-opus-5-5");
        assert_eq!(config.llm.effort, Effort::High);
        assert_eq!(config.report.min_severity, Severity::Minor);
        assert_eq!(config.review.guideline_files.len(), 4);
        assert!(config.watch.enabled && config.watch.review_on_push);
        assert_eq!(config.gate_policy(), GatePolicy::default());
    }

    #[test]
    fn model_aliases_are_rejected_with_a_pointer_to_full_ids() {
        for alias in ["opus", "sonnet", "haiku", "default", "claude-opus-latest", "opus[1m]"] {
            let mut config = Config::default();
            config.llm.model = alias.into();
            let err = config.validate().unwrap_err();
            assert_eq!(err.field, "llm.model", "{alias}");
            assert!(err.message.contains("claude-opus-5-5"), "{alias}");
        }
        let toml_alias: Config = toml::from_str("[llm]\nmodel = \"haiku\"\n").unwrap();
        assert!(toml_alias.validate().is_err());
    }

    #[test]
    fn the_auditor_inherits_the_reviewer_model_and_effort_until_they_are_set() {
        let mut llm = LlmConfig { model: "claude-sonnet-5-5".into(), effort: Effort::Medium, ..LlmConfig::default() };
        assert_eq!(llm.auditor(), ("claude-sonnet-5-5", Effort::Medium));
        llm.audit_model = "claude-opus-5-5".into();
        assert_eq!(llm.auditor(), ("claude-opus-5-5", Effort::Medium));
        llm.audit_effort = Some(Effort::Max);
        assert_eq!(llm.auditor(), ("claude-opus-5-5", Effort::Max));
        assert_eq!((llm.model.as_str(), llm.effort), ("claude-sonnet-5-5", Effort::Medium));
    }

    #[test]
    fn an_auditor_model_alias_is_rejected() {
        let mut config = Config::default();
        config.llm.audit_model = "opus".into();
        assert_eq!(config.validate().unwrap_err().field, "llm.audit_model");
    }

    #[test]
    fn the_auditor_effort_is_stored_as_text_and_empty_means_inherited() {
        let config: Config = toml::from_str("[llm]\naudit_effort = \"xhigh\"\n").unwrap();
        assert_eq!(config.llm.audit_effort, Some(Effort::Xhigh));
        let inherited: Config = toml::from_str("[llm]\naudit_effort = \"\"\n").unwrap();
        assert_eq!(inherited, Config::default());
        assert_eq!(serde_json::to_value(&config.llm).unwrap()["audit_effort"], "xhigh");
        assert_eq!(serde_json::to_value(&inherited.llm).unwrap()["audit_effort"], "");
        assert!(toml::from_str::<Config>("[llm]\naudit_effort = \"huge\"\n").is_err());
    }

    #[test]
    fn repository_can_turn_off_the_reproduce_requirement() {
        assert!(GatePolicy::default().require_reproduce_for_critical);
        let config: Config = toml::from_str("[gate]\nrequire_reproduce_for_critical = false\n").unwrap();
        assert!(!config.gate_policy().require_reproduce_for_critical);
        assert_eq!(config.gate_policy().unverifiable, UnverifiablePolicy::Strict);
        let advisory: Config = toml::from_str("[gate]\nunverifiable = \"advisory\"\n").unwrap();
        assert_eq!(advisory.gate_policy().unverifiable, UnverifiablePolicy::Advisory);
        assert!(toml::from_str::<Config>("[gate]\nunverifiable = \"loose\"\n").is_err());
    }

    #[test]
    fn legacy_api_client_fields_are_tolerated_and_not_written_back() {
        let config: Config = toml::from_str("[llm]\nmax_tokens = 16000\nfallbacks = true\n").unwrap();
        assert_eq!(config.llm.model, LlmConfig::default().model);
        let written = toml::to_string(&config).unwrap();
        assert!(!written.contains("max_tokens") && !written.contains("fallbacks"), "{written}");
    }

    #[test]
    fn llm_values_are_range_checked() {
        let cases = [
            (LlmConfig { model: " ".into(), ..LlmConfig::default() }, "llm.model"),
            (LlmConfig { concurrency: 0, ..LlmConfig::default() }, "llm.concurrency"),
            (LlmConfig { concurrency: 17, ..LlmConfig::default() }, "llm.concurrency"),
        ];
        for (llm, field) in cases {
            let config = Config { llm, ..Config::default() };
            assert_eq!(config.validate().unwrap_err().field, field);
        }
    }

    #[test]
    fn review_values_are_checked() {
        let config = Config { review: ReviewConfig { max_file_kb: 0, ..ReviewConfig::default() }, ..Config::default() };
        assert_eq!(config.validate().unwrap_err().field, "review.max_file_kb");
        let config = Config {
            review: ReviewConfig { ignore: vec![" ".into()], ..ReviewConfig::default() },
            ..Config::default()
        };
        assert_eq!(config.validate().unwrap_err().field, "review.ignore");
    }

    #[test]
    fn checks_are_validated() {
        let cases = [
            (CheckConfig { name: String::new(), ..check("a") }, "checks[0].name"),
            (CheckConfig { command: vec![], ..check("a") }, "checks[0].command"),
            (CheckConfig { command: vec![String::new()], ..check("a") }, "checks[0].command"),
            (CheckConfig { timeout_secs: 0, ..check("a") }, "checks[0].timeout_secs"),
        ];
        for (c, field) in cases {
            let config = Config { checks: vec![c], ..Config::default() };
            assert_eq!(config.validate().unwrap_err().field, field);
        }
        let duplicate = Config { checks: vec![check("unit"), check("lint"), check("unit")], ..Config::default() };
        let err = duplicate.validate().unwrap_err();
        assert_eq!(err.field, "checks[2].name");
        assert!(err.message.contains("duplicate"));
    }

    #[test]
    fn check_specs_mirror_config() {
        let config = Config {
            checks: vec![CheckConfig { required: false, timeout_secs: 5, ..check("unit") }],
            ..Config::default()
        };
        let specs = config.check_specs();
        assert_eq!(
            specs,
            vec![CheckSpec {
                name: "unit".into(),
                command: vec!["go".into(), "test".into()],
                required: false,
                timeout_secs: 5,
                when_files: Vec::new(),
            }]
        );
    }

    #[test]
    fn builtin_patterns_ignore_minified_modules() {
        assert!(BUILTIN_IGNORE_PATTERNS.contains(&"**/*.min.mjs"));
        assert!(BUILTIN_IGNORE_PATTERNS.contains(&"**/*.min.cjs"));
    }

    #[test]
    fn ignore_patterns_merge_builtins_without_duplicates() {
        let review = ReviewConfig { ignore: vec!["docs/**".into(), "**/yarn.lock".into()], ..ReviewConfig::default() };
        let patterns = Config { review, ..Config::default() }.ignore_patterns();
        assert_eq!(patterns.len(), BUILTIN_IGNORE_PATTERNS.len() + 1);
        assert_eq!(patterns.last().map(String::as_str), Some("docs/**"));
    }

    #[test]
    fn max_file_bytes_converts_kilobytes() {
        assert_eq!(Config::default().max_file_bytes(), 300 * 1024);
    }

    #[test]
    fn jira_merges_repo_overrides_onto_server_defaults() {
        let server = JiraConfig { base_url: "https://acme.atlassian.net".into(), ..JiraConfig::default() };
        let config =
            Config { jira: JiraOverride { enabled: Some(true), ..JiraOverride::default() }, ..Config::default() };
        let merged = config.jira(&server);
        assert!(merged.enabled);
        assert_eq!(merged.base_url, "https://acme.atlassian.net");
        let bad = Config {
            jira: JiraOverride { ac_field: Some("summary".into()), ..JiraOverride::default() },
            ..Config::default()
        };
        assert_eq!(bad.validate().unwrap_err().field, "jira.ac_field");
    }

    #[test]
    fn watch_review_on_push_accepts_the_legacy_key() {
        let own: Config = toml::from_str("[watch]\nbase_branch = \"develop\"\n").unwrap();
        assert_eq!(own.watch.base_branch, "develop");
        assert!(own.validate().is_ok());
        assert_eq!(Config::default().watch.base_branch, "", "unset means: use the server setting");
        let bad: Config = toml::from_str("[watch]\nbase_branch = \"--evil\"\n").unwrap();
        assert_eq!(bad.validate().unwrap_err().field, "watch.base_branch");
        let legacy: Config = toml::from_str("[watch]\nreview_on_commit = false\n").unwrap();
        assert!(!legacy.watch.review_on_push);
        let current: Config = toml::from_str("[watch]\nreview_on_push = false\n").unwrap();
        assert!(!current.watch.review_on_push);
    }

    #[test]
    fn effort_names_are_lowercase() {
        assert_eq!(Effort::Xhigh.as_str(), "xhigh");
        assert_eq!(Effort::Low.as_str(), "low");
        assert_eq!(Effort::Medium.as_str(), "medium");
        assert_eq!(Effort::Max.as_str(), "max");
        assert_eq!(Effort::High.as_str(), "high");
    }

    #[test]
    fn provider_defaults_to_claude_and_validates_agy_model() {
        let default = Config::default();
        assert_eq!(default.llm.provider, LlmProvider::Claude);
        assert_eq!(default.llm.active_model(), default.llm.model.as_str());
        assert_eq!(default.llm.agy_model, "gemini-4-neon-medium");

        let agy: Config =
            toml::from_str("[llm]\nprovider = \"agy\"\nagy_model = \"gemini-4-carbon-medium\"\n").unwrap();
        assert_eq!(agy.llm.provider, LlmProvider::Agy);
        assert_eq!(agy.llm.active_model(), "gemini-4-carbon-medium");
        assert!(agy.validate().is_ok());

        let bad: Config = toml::from_str("[llm]\nagy_model = \"neon\"\n").unwrap();
        assert_eq!(bad.validate().unwrap_err().field, "llm.agy_model");
    }
}

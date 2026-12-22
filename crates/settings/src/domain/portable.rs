use serde::{Deserialize, Serialize};

use super::config::{
    CheckConfig, DEFAULT_AGY_MODEL, Effort, GateConfig, LlmProvider, ReportConfig, ReviewConfig, inherited_effort,
};
use super::server::{LearnConfig, ServerConfig};
use super::validation::ValidationResult;

fn default_agy_model() -> String {
    DEFAULT_AGY_MODEL.into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableLlm {
    #[serde(default)]
    pub provider: LlmProvider,
    pub model: String,
    #[serde(default = "default_agy_model")]
    pub agy_model: String,
    pub effort: Effort,
    pub concurrency: usize,
    pub audit_findings: bool,
    #[serde(default)]
    pub audit_model: String,
    #[serde(default, with = "inherited_effort")]
    pub audit_effort: Option<Effort>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableJira {
    pub enabled: bool,
    pub ac_field: String,
    pub key_pattern_projects: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableWatch {
    pub enabled: bool,
    pub review_on_push: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableSettings {
    pub llm: PortableLlm,
    pub gate: GateConfig,
    pub report: ReportConfig,
    pub review: ReviewConfig,
    pub checks: Vec<CheckConfig>,
    pub jira: PortableJira,
    pub watch: PortableWatch,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub learn: Option<LearnConfig>,
}

impl PortableSettings {
    pub fn from_server(server: &ServerConfig) -> Self {
        Self {
            llm: PortableLlm {
                provider: server.llm.provider,
                model: server.llm.model.clone(),
                agy_model: server.llm.agy_model.clone(),
                effort: server.llm.effort,
                concurrency: server.llm.concurrency,
                audit_findings: server.llm.audit_findings,
                audit_model: server.llm.audit_model.clone(),
                audit_effort: server.llm.audit_effort,
            },
            gate: server.gate.clone(),
            report: server.report.clone(),
            review: server.review.clone(),
            checks: server.checks.clone(),
            jira: PortableJira {
                enabled: server.jira.enabled,
                ac_field: server.jira.ac_field.clone(),
                key_pattern_projects: server.jira.key_pattern_projects.clone(),
            },
            watch: PortableWatch { enabled: server.watch.enabled, review_on_push: server.watch.review_on_push },
            learn: Some(server.learn.clone()),
        }
    }

    pub fn applied_to(&self, base: &ServerConfig) -> ServerConfig {
        let mut next = base.clone();
        next.llm.provider = self.llm.provider;
        next.llm.model.clone_from(&self.llm.model);
        next.llm.agy_model.clone_from(&self.llm.agy_model);
        next.llm.effort = self.llm.effort;
        next.llm.concurrency = self.llm.concurrency;
        next.llm.audit_findings = self.llm.audit_findings;
        next.llm.audit_model.clone_from(&self.llm.audit_model);
        next.llm.audit_effort = self.llm.audit_effort;
        next.gate = self.gate.clone();
        next.report = self.report.clone();
        next.review = self.review.clone();
        next.checks = self.checks.clone();
        next.jira.enabled = self.jira.enabled;
        next.jira.ac_field.clone_from(&self.jira.ac_field);
        next.jira.key_pattern_projects.clone_from(&self.jira.key_pattern_projects);
        next.watch.enabled = self.watch.enabled;
        next.watch.review_on_push = self.watch.review_on_push;
        if let Some(learn) = &self.learn {
            next.learn.clone_from(learn);
        }
        next
    }

    pub fn validate(&self) -> ValidationResult {
        self.applied_to(&ServerConfig::default()).validate()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qgate_review::application::Severity;

    #[test]
    fn a_server_config_survives_the_portable_round_trip_untouched_outside_the_portable_keys() {
        let mut server = ServerConfig::default();
        server.dashboard.bind = "0.0.0.0:9999".into();
        server.llm.claude_bin = "/opt/claude".into();
        let mut portable = PortableSettings::from_server(&server);
        portable.gate.fail_on = Severity::Major;
        portable.llm.model = "claude-opus-5-5".into();
        portable.llm.audit_model = "claude-fable-5-2".into();
        portable.llm.audit_effort = Some(Effort::Max);
        let applied = portable.applied_to(&server);
        assert_eq!(applied.gate.fail_on, Severity::Major);
        assert_eq!(applied.dashboard.bind, "0.0.0.0:9999");
        assert_eq!(applied.llm.claude_bin, "/opt/claude");
        assert_eq!(PortableSettings::from_server(&applied), portable);
    }

    #[test]
    fn the_serialised_form_carries_no_machine_specific_or_secret_keys() {
        let text = serde_json::to_string(&PortableSettings::from_server(&ServerConfig::default())).unwrap();
        for forbidden in ["claude_bin", "bind", "roots", "webhook", "base_url", "allowed_hosts"] {
            assert!(!text.contains(forbidden), "{forbidden} leaked into {text}");
        }
    }

    #[test]
    fn exports_written_before_the_auditor_settings_still_load() {
        let current = PortableSettings::from_server(&ServerConfig::default());
        let mut value = serde_json::to_value(&current).unwrap();
        let llm = value["llm"].as_object_mut().unwrap();
        assert!(llm.remove("audit_model").is_some() && llm.remove("audit_effort").is_some());
        assert_eq!(serde_json::from_value::<PortableSettings>(value).unwrap(), current);
    }

    #[test]
    fn unknown_keys_are_rejected_and_values_are_validated() {
        let mut value = serde_json::to_value(PortableSettings::from_server(&ServerConfig::default())).unwrap();
        value["dashboard"] = serde_json::json!({});
        assert!(serde_json::from_value::<PortableSettings>(value).is_err());
        let mut bad = PortableSettings::from_server(&ServerConfig::default());
        bad.llm.model = "opus".into();
        assert_eq!(bad.validate().unwrap_err().field, "llm.model");
    }
}

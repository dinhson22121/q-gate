use serde::Serialize;
use serde_json::Value;

use super::fields::WEBHOOK_FIELD;
use super::proposal::{ProposalContent, RuleAction};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    Context,
    Added,
    Removed,
    Note,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffLine {
    pub kind: LineKind,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PreviewSection {
    pub title: String,
    pub lines: Vec<DiffLine>,
}

fn line(kind: LineKind, text: impl Into<String>) -> DiffLine {
    DiffLine { kind, text: text.into() }
}

fn display(value: &Value) -> String {
    value.to_string()
}

pub fn render_preview(content: &ProposalContent, repo: Option<&str>, webhook_configured: bool) -> Vec<PreviewSection> {
    let mut sections = Vec::new();
    if !content.settings.is_empty() {
        sections.push(settings_section(content, webhook_configured));
    }
    if !content.rules.is_empty() {
        sections.push(rules_section(content, repo));
    }
    sections
}

fn settings_section(content: &ProposalContent, webhook_configured: bool) -> PreviewSection {
    let mut lines = Vec::new();
    for change in &content.settings {
        let old = if change.path == WEBHOOK_FIELD {
            (if webhook_configured { "(configured, hidden)" } else { "(not set)" }).to_string()
        } else {
            display(&change.old)
        };
        lines.push(line(LineKind::Removed, format!("- {} = {old}", change.path)));
        lines.push(line(LineKind::Added, format!("+ {} = {}", change.path, display(&change.new))));
        for sensitivity in &change.sensitivity {
            lines.push(line(LineKind::Note, format!("  ⚠ {}", sensitivity.warning())));
        }
        if change.restart_required {
            lines.push(line(LineKind::Note, "  needs Save & restart on the Settings page to take effect"));
        }
    }
    PreviewSection { title: "Global settings (new settings version)".into(), lines }
}

fn rules_section(content: &ProposalContent, repo: Option<&str>) -> PreviewSection {
    let mut lines = Vec::new();
    for rule in &content.rules {
        if let (RuleAction::Edit, Some((id, title))) = (rule.action, &rule.replaces) {
            lines.push(line(LineKind::Removed, format!("- {id} {title}")));
        }
        let scope = if rule.scope_globs.is_empty() { "all files".to_string() } else { rule.scope_globs.join(", ") };
        lines.push(line(LineKind::Added, format!("+ [team] {} (scope: {scope})", rule.title)));
        lines.push(line(LineKind::Context, format!("  {}", rule.description)));
    }
    lines
        .push(line(LineKind::Note, "New rules are judged by the model on future commits; history cannot replay them."));
    let title = repo.map_or_else(|| "Global rules (every repository)".to_string(), |repo| format!("Rules ({repo})"));
    PreviewSection { title, lines }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::domain::fields::Sensitivity;
    use crate::domain::proposal::{RuleChange, SettingChange};

    fn content() -> ProposalContent {
        ProposalContent {
            settings: vec![
                SettingChange {
                    path: "agents.tests.on_fail".into(),
                    old: json!("block"),
                    new: json!("warn"),
                    reason: String::new(),
                    sensitivity: vec![Sensitivity::GateLoosening],
                    restart_required: false,
                },
                SettingChange {
                    path: WEBHOOK_FIELD.into(),
                    old: Value::Null,
                    new: json!("https://hooks.example/x"),
                    reason: String::new(),
                    sensitivity: vec![Sensitivity::Webhook],
                    restart_required: true,
                },
            ],
            rules: vec![
                RuleChange {
                    action: RuleAction::Add,
                    replaces: None,
                    title: "No SQL in handlers".into(),
                    description: "Use repositories.".into(),
                    scope_globs: vec![],
                    reason: String::new(),
                },
                RuleChange {
                    action: RuleAction::Edit,
                    replaces: Some(("R2".into(), "Old".into())),
                    title: "New".into(),
                    description: "d".into(),
                    scope_globs: vec!["src/**".into()],
                    reason: String::new(),
                },
            ],
            ..ProposalContent::default()
        }
    }

    fn texts(section: &PreviewSection) -> Vec<&str> {
        section.lines.iter().map(|l| l.text.as_str()).collect()
    }

    #[test]
    fn renders_settings_and_rules_as_diff() {
        let sections = render_preview(&content(), Some("/repos/app"), true);
        assert_eq!(sections.len(), 2);
        let settings = texts(&sections[0]);
        assert!(settings.contains(&"- agents.tests.on_fail = \"block\""));
        assert!(settings.contains(&"+ agents.tests.on_fail = \"warn\""));
        assert!(settings.contains(&"- notify.webhook_url = (configured, hidden)"));
        assert!(settings.iter().any(|t| t.contains("loosens the gate")));
        assert!(settings.iter().any(|t| t.contains("restart")));
        let rules = texts(&sections[1]);
        assert_eq!(sections[1].title, "Rules (/repos/app)");
        assert!(rules.contains(&"+ [team] No SQL in handlers (scope: all files)"));
        assert!(rules.contains(&"- R2 Old"));
        assert_eq!(sections[1].lines.last().unwrap().kind, LineKind::Note);
    }

    #[test]
    fn empty_parts_render_nothing() {
        let mut only_settings = content();
        only_settings.rules.clear();
        let sections = render_preview(&only_settings, None, false);
        assert_eq!(sections.len(), 1);
        assert!(texts(&sections[0]).contains(&"- notify.webhook_url = (not set)"));
    }

    #[test]
    fn rules_without_a_repository_are_shown_as_global() {
        let sections = render_preview(&content(), None, false);
        assert_eq!(sections[1].title, "Global rules (every repository)");
    }
}

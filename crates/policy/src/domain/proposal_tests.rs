use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use super::*;

fn settings() -> Value {
    json!({
        "agents": {"enabled": true, "max_parallel": 3, "tests": {"on_fail": "block"}},
        "llm": {"claude_bin": "claude", "timeout_secs": 600},
        "notify": {"webhook_url": ""},
        "watch": {"run_repo_checks": true},
        "gate": {"fail_on": "critical", "fail_on_incomplete": true, "fail_on_unmet_criteria": true},
        "checks": [{"name": "tests", "command": ["go", "test"], "required": true, "timeout_secs": 60, "when_files": []}],
        "jira": {"base_url": "https://acme.atlassian.net"},
        "output": {"dir": "/data/reviews", "enabled": false},
        "dashboard": {"bind": "127.0.0.1:8080"}
    })
}

fn rules() -> Vec<ExistingRule> {
    vec![ExistingRule {
        id: "R1".into(),
        title: "Domain is pure".into(),
        description: "d".into(),
        status: "approved".into(),
        scope_globs: vec![],
    }]
}

fn setting(path: &str, value: &str) -> DraftSetting {
    DraftSetting { path: path.into(), value_json: value.into(), reason: "because".into() }
}

fn context<'a>(settings: &'a Value, rules: &'a [ExistingRule]) -> ProposalContext<'a> {
    ProposalContext { settings, locked: LOCKED, restart_required: RESTART, rules }
}

const LOCKED: &[String] = &[];
const RESTART: &[String] = &[];

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-21T10:00:00Z").unwrap().with_timezone(&Utc)
}

#[test]
fn settings_are_allow_listed_typed_and_flagged() {
    let settings = settings();
    let draft = ProposalDraft {
        settings_changes: vec![
            setting("agents.tests.on_fail", "\"warn\""),
            setting("agents.max_parallel", "5"),
            setting("llm.claude_bin", "\"/tmp/evil\""),
            setting("secrets.jira_api_token", "\"sk\""),
            setting("dashboard.bind", "\"0.0.0.0:1\""),
            setting("agents.enabled", "\"yes\""),
            setting("agents.enabled", "true"),
            setting("output.enabled", "not json"),
            setting("output.missing", "1"),
            setting("agents.max_parallel", "3"),
            setting("notify.webhook_url", "\"https://hooks.example/t\""),
            setting("notify.webhook_url", "\"\""),
            setting("jira.base_url", "\"https://evil.example\""),
        ],
        ..ProposalDraft::default()
    };
    let content = validate_draft(&draft, &context(&settings, &[]));
    let paths: Vec<&str> = content.settings.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(paths, ["agents.tests.on_fail", "agents.max_parallel", "notify.webhook_url"]);
    assert_eq!(content.settings[0].sensitivity, vec![Sensitivity::GateLoosening]);
    assert!(!content.settings[1].is_sensitive());
    assert_eq!(content.settings[2].sensitivity, vec![Sensitivity::Webhook]);
    assert_eq!(content.settings[2].old, Value::Null, "the webhook URL is never echoed");
    let reasons: Vec<(&str, &str)> = content.rejected.iter().map(|r| (r.subject.as_str(), r.reason.as_str())).collect();
    assert!(reasons.iter().any(|(s, r)| *s == "secrets.jira_api_token" && r.contains("credentials")));
    assert!(reasons.iter().any(|(s, r)| *s == "dashboard.bind" && r.contains("cannot be changed")));
    assert!(reasons.iter().any(|(s, r)| *s == "agents.enabled" && r.contains("expected")));
    assert!(reasons.iter().any(|(s, r)| *s == "output.enabled" && r.contains("JSON")));
    assert!(reasons.iter().any(|(s, r)| *s == "output.missing" && r.contains("unknown")));
    assert!(reasons.iter().any(|(_, r)| r.contains("twice")));
    assert!(reasons.iter().any(|(s, r)| *s == "notify.webhook_url" && r.contains("Settings page")));
    for admin in ["llm.claude_bin", "jira.base_url"] {
        assert!(reasons.iter().any(|(s, r)| *s == admin && r.starts_with("admin-only")), "{admin}");
    }
    assert_eq!(content.rejected.len(), 9, "unchanged agents.enabled=true is silently dropped");
}

#[test]
fn repository_checks_can_only_be_turned_off() {
    let mut settings = settings();
    let draft = |value: &str| ProposalDraft {
        settings_changes: vec![setting("watch.run_repo_checks", value)],
        ..ProposalDraft::default()
    };
    let off = validate_draft(&draft("false"), &context(&settings, &[]));
    assert_eq!(off.settings[0].sensitivity, vec![Sensitivity::RepoChecks, Sensitivity::GateLoosening]);
    settings["watch"]["run_repo_checks"] = json!(false);
    let on = validate_draft(&draft("true"), &context(&settings, &[]));
    assert!(on.settings.is_empty());
    assert!(on.rejected[0].reason.starts_with("admin-only"));
}

#[test]
fn locked_and_restart_fields_are_reported() {
    let settings = settings();
    let locked = vec!["output.dir".to_string()];
    let restart = vec!["output.enabled".to_string()];
    let ctx = ProposalContext { locked: &locked, restart_required: &restart, ..context(&settings, &[]) };
    let draft = ProposalDraft {
        settings_changes: vec![setting("output.dir", "\"/x\""), setting("output.enabled", "true")],
        ..ProposalDraft::default()
    };
    let content = validate_draft(&draft, &ctx);
    assert_eq!(content.rejected[0].subject, "output.dir");
    assert!(content.rejected[0].reason.contains("environment variable"));
    assert!(content.settings[0].restart_required);
}

fn rule(action: RuleAction, id: &str, title: &str, globs: &[&str]) -> DraftRule {
    DraftRule {
        action,
        rule_id: id.into(),
        title: title.into(),
        description: "desc".into(),
        scope_globs: globs.iter().map(|g| g.to_string()).collect(),
        reason: String::new(),
    }
}

#[test]
fn rules_gate_changes_and_checks_are_validated() {
    let settings = settings();
    let rules = rules();
    let draft = ProposalDraft {
        rule_changes: vec![
            rule(RuleAction::Add, "", "No SQL in handlers", &["src/api/**"]),
            rule(RuleAction::Edit, "R1", "Domain stays pure", &[]),
            rule(RuleAction::Edit, "R9", "Ghost", &[]),
            rule(RuleAction::Add, "", "Bad glob", &["src/[**"]),
            rule(RuleAction::Add, "", "", &[]),
            rule(RuleAction::Add, "", "no sql in HANDLERS", &[]),
            rule(RuleAction::Add, "", &"x".repeat(200), &[]),
        ],
        gate_changes: vec![
            DraftGate { field: "fail_on".into(), value_json: "\"major\"".into(), reason: String::new() },
            DraftGate { field: "fail_on_incomplete".into(), value_json: "false".into(), reason: String::new() },
            DraftGate { field: "fail_on_unmet_criteria".into(), value_json: "true".into(), reason: String::new() },
            DraftGate { field: "fail_on".into(), value_json: "\"info\"".into(), reason: String::new() },
            DraftGate { field: "bogus".into(), value_json: "1".into(), reason: String::new() },
            DraftGate { field: "min_confidence".into(), value_json: "nope".into(), reason: String::new() },
        ],
        check_suggestions: vec![
            DraftCheck {
                name: "lint".into(),
                command: vec!["cargo".into(), "clippy".into()],
                required: true,
                timeout_secs: 600,
                reason: String::new(),
            },
            DraftCheck {
                name: "tests".into(),
                command: vec!["go".into()],
                required: true,
                timeout_secs: 60,
                ..Default::default()
            },
            DraftCheck { name: "lint".into(), command: vec!["x".into()], timeout_secs: 1, ..Default::default() },
            DraftCheck { name: "empty".into(), command: vec![], timeout_secs: 1, ..Default::default() },
            DraftCheck { name: "slow".into(), command: vec!["x".into()], timeout_secs: 0, ..Default::default() },
            DraftCheck { name: " ".into(), command: vec!["x".into()], timeout_secs: 1, ..Default::default() },
        ],
        ..ProposalDraft::default()
    };
    let content = validate_draft(&draft, &context(&settings, &rules));
    assert_eq!(content.rules.len(), 2);
    assert_eq!(content.rules[1].replaces, Some(("R1".to_string(), "Domain is pure".to_string())));
    let gate: Vec<(&str, &Value, bool)> = content
        .settings
        .iter()
        .filter(|c| c.path.starts_with("gate."))
        .map(|c| (c.path.as_str(), &c.new, c.sensitivity.contains(&Sensitivity::GateLoosening)))
        .collect();
    assert_eq!(
        gate,
        [("gate.fail_on", &json!("major"), false), ("gate.fail_on_incomplete", &json!(false), true)],
        "unchanged fail_on_unmet_criteria is dropped; fail_on twice, unknown and malformed values are rejected"
    );
    let checks = content.settings.iter().find(|c| c.path == "checks").expect("one combined checks change");
    let names: Vec<&str> = checks.new.as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["tests", "lint"], "the existing check is kept, duplicates and invalid ones are rejected");
    assert_eq!(checks.sensitivity, vec![Sensitivity::CheckCommands]);
    assert_eq!(content.rejected.iter().filter(|r| r.kind == "gate").count(), 3);
    assert_eq!(content.rejected.iter().filter(|r| r.kind == "check").count(), 5);
    assert!(!content.is_empty());
}

#[test]
fn checks_are_changed_once_per_proposal() {
    let settings = settings();
    let draft = ProposalDraft {
        settings_changes: vec![setting("checks", "[]")],
        check_suggestions: vec![DraftCheck {
            name: "lint".into(),
            command: vec!["x".into()],
            timeout_secs: 1,
            ..Default::default()
        }],
        ..ProposalDraft::default()
    };
    let content = validate_draft(&draft, &context(&settings, &[]));
    assert_eq!(content.settings.iter().filter(|c| c.path == "checks").count(), 1);
    assert!(content.rejected.iter().any(|r| r.kind == "check" && r.reason.contains("changed twice")));
}

#[test]
fn checks_are_not_proposed_when_locked_or_nothing_valid_is_left() {
    let settings = settings();
    let draft = ProposalDraft {
        check_suggestions: vec![DraftCheck {
            name: "x".into(),
            command: vec!["x".into()],
            timeout_secs: 1,
            ..Default::default()
        }],
        ..ProposalDraft::default()
    };
    let locked = vec!["checks".to_string()];
    let ctx = ProposalContext { locked: &locked, ..context(&settings, &[]) };
    assert!(validate_draft(&draft, &ctx).settings.is_empty());
    let none = ProposalDraft { check_suggestions: vec![DraftCheck::default()], ..ProposalDraft::default() };
    assert!(validate_draft(&none, &context(&settings, &[])).settings.is_empty());
}

#[test]
fn oversized_lists_and_texts_are_capped() {
    let settings = settings();
    let draft = ProposalDraft {
        summary: "s".repeat(5000),
        settings_changes: (0..25).map(|_| setting("dashboard.bind", "1")).collect(),
        unsupported: (0..30).map(|i| format!("u{i}")).collect(),
        ..ProposalDraft::default()
    };
    let content = validate_draft(&draft, &context(&settings, &[]));
    assert!(content.summary.chars().count() <= 2001);
    assert_eq!(content.unsupported.len(), MAX_ITEMS);
    assert!(content.rejected.iter().any(|r| r.subject == "5 more"));
}

fn proposal() -> Proposal {
    let settings = settings();
    let draft = ProposalDraft {
        settings_changes: vec![setting("agents.tests.on_fail", "\"warn\""), setting("agents.max_parallel", "5")],
        rule_changes: vec![rule(RuleAction::Add, "", "No SQL in handlers", &[])],
        ..ProposalDraft::default()
    };
    let content = validate_draft(&draft, &context(&settings, &[]));
    Proposal::new("desc".into(), Some("/repos/app".into()), 7, draft, content, now())
}

fn select(index: usize, status: RuleApproval, target: Option<RuleTarget>) -> RuleSelection {
    RuleSelection { index, status, target }
}

#[test]
fn a_new_rule_can_change_scope_but_an_edit_keeps_it() {
    let settings = settings();
    let existing = rules();
    let draft = ProposalDraft {
        rule_changes: vec![
            rule(RuleAction::Add, "", "No SQL in handlers", &[]),
            rule(RuleAction::Edit, "R1", "Domain stays pure", &[]),
        ],
        ..ProposalDraft::default()
    };
    let content = validate_draft(&draft, &context(&settings, &existing));
    let p = Proposal::new("desc".into(), Some("/repos/app".into()), 7, draft, content, now());
    let plan = |index, target| {
        let rules = vec![select(index, RuleApproval::Approved, target)];
        p.plan(&ApprovalRequest { rules, ..ApprovalRequest::default() }, 7, now())
            .map(|plan| plan.rules[0].target.clone())
    };
    let own = RuleTarget::of(Some("/repos/app"));
    assert_eq!(plan(0, None), Ok(own.clone()));
    assert_eq!(plan(0, Some(RuleTarget::Global)), Ok(RuleTarget::Global));
    assert_eq!(plan(1, Some(own.clone())), Ok(own));
    assert_eq!(plan(1, Some(RuleTarget::Global)), Err(ApprovalError::EditKeepsScope("Domain stays pure".into())));
    assert_eq!(RuleTarget::of(None), RuleTarget::Global);
}

#[test]
fn approval_checks_lifecycle_staleness_selection_and_confirmation() {
    let p = proposal();
    let request = |settings: Vec<usize>, confirm| ApprovalRequest {
        settings,
        rules: vec![select(0, RuleApproval::Approved, None)],
        confirm_sensitive: confirm,
    };
    let plan = p.plan(&request(vec![1, 1], false), 7, now()).unwrap();
    assert_eq!(plan.settings.len(), 1);
    assert_eq!(plan.rules[0].status, RuleApproval::Approved);
    assert_eq!(
        p.plan(&request(vec![0], false), 7, now()).unwrap_err(),
        ApprovalError::NeedsConfirmation("agents.tests.on_fail".into())
    );
    assert_eq!(p.plan(&request(vec![0], true), 7, now()).unwrap().settings.len(), 1);
    assert_eq!(
        p.plan(&request(vec![], false), 8, now()).unwrap_err(),
        ApprovalError::Stale { proposed: 7, current: 8 }
    );
    assert!(p.plan(&request(vec![], false), 8, now()).unwrap_err().to_string().contains("re-preview"));
    assert_eq!(p.plan(&request(vec![5], false), 7, now()).unwrap_err(), ApprovalError::UnknownItem("setting", 5));
    let bad_rule =
        ApprovalRequest { rules: vec![select(3, RuleApproval::Proposed, None)], ..ApprovalRequest::default() };
    assert_eq!(p.plan(&bad_rule, 7, now()).unwrap_err(), ApprovalError::UnknownItem("rule", 3));
    assert_eq!(p.plan(&ApprovalRequest::default(), 7, now()).unwrap_err(), ApprovalError::NothingSelected);
    let later = now() + Duration::hours(25);
    assert!(p.is_expired(later));
    assert_eq!(p.plan(&request(vec![], false), 7, later).unwrap_err(), ApprovalError::Expired);
    let applied = Proposal { status: ProposalStatus::Applied, ..p };
    assert_eq!(applied.plan(&request(vec![], false), 7, now()).unwrap_err(), ApprovalError::NotDraft("applied"));
}

#[test]
fn status_strings_round_trip_and_text_is_clipped() {
    for status in [ProposalStatus::Draft, ProposalStatus::Applied, ProposalStatus::Rejected] {
        assert_eq!(ProposalStatus::parse(status.as_str()), Some(status));
    }
    assert_eq!(ProposalStatus::parse("x"), None);
    assert_eq!(clip("  abcdef ", 3), "abc…");
    assert_eq!(clip("ab", 3), "ab");
}

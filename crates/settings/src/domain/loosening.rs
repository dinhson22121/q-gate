use super::agents::FailAction;
use super::config::{CheckConfig, GateConfig, ReviewConfig};
use super::server::ServerConfig;
use qgate_review::application::UnverifiablePolicy;

pub fn config_loosenings(old: &ServerConfig, new: &ServerConfig) -> Vec<String> {
    let mut found = gate_loosenings(&old.gate, &new.gate);
    found.extend(review_loosenings(&old.review, &new.review));
    found.extend(check_loosenings(&old.checks, &new.checks));
    let switches = [
        ("watch.enabled", old.watch.enabled, new.watch.enabled),
        ("watch.review_on_push", old.watch.review_on_push, new.watch.review_on_push),
        ("jira.enabled", old.jira.enabled, new.jira.enabled),
        ("figma.enabled", old.figma.enabled, new.figma.enabled),
        ("quality.enabled", old.quality.enabled, new.quality.enabled),
        ("regression.enabled", old.regression.enabled, new.regression.enabled),
        ("agents.enabled", old.agents.enabled, new.agents.enabled),
        ("agents.ticket_analyst.enabled", old.agents.ticket_analyst.enabled, new.agents.ticket_analyst.enabled),
        ("agents.tests.enabled", old.agents.tests.enabled, new.agents.tests.enabled),
        ("agents.architecture.enabled", old.agents.architecture.enabled, new.agents.architecture.enabled),
    ];
    for (name, before, after) in switches {
        if before && !after {
            found.push(format!("{name} turned off"));
        }
    }
    let actions = [
        ("agents.tests.on_fail", old.agents.tests.on_fail, new.agents.tests.on_fail),
        (
            "agents.architecture.on_violation",
            old.agents.architecture.on_violation,
            new.agents.architecture.on_violation,
        ),
    ];
    for (name, before, after) in actions {
        if before == FailAction::Block && after == FailAction::Warn {
            found.push(format!("{name} relaxed from block to warn"));
        }
    }
    for check in old.figma.block_on.iter().filter(|check| !new.figma.block_on.contains(check)) {
        found.push(format!("figma.block_on no longer blocks on {check:?}").to_lowercase());
    }
    found
}

fn review_loosenings(old: &ReviewConfig, new: &ReviewConfig) -> Vec<String> {
    let mut found = Vec::new();
    for pattern in new.ignore.iter().filter(|pattern| !old.ignore.contains(pattern)) {
        found.push(format!("review.ignore now skips {pattern}"));
    }
    if new.max_file_kb < old.max_file_kb {
        found.push(format!(
            "review.max_file_kb lowered from {} to {}: larger files will not be reviewed",
            old.max_file_kb, new.max_file_kb
        ));
    }
    if new.guidelines != old.guidelines {
        found.push("review.guidelines changed: the reviewer instructions differ".into());
    }
    if new.guideline_files != old.guideline_files {
        found.push("review.guideline_files changed: the reviewer instructions differ".into());
    }
    found
}

fn narrows_scope(old: &[String], new: &[String]) -> bool {
    !new.is_empty() && (old.is_empty() || old.iter().any(|glob| !new.contains(glob)))
}

fn check_loosenings(old: &[CheckConfig], new: &[CheckConfig]) -> Vec<String> {
    let mut found = Vec::new();
    for before in old {
        let Some(after) = new.iter().find(|check| check.name == before.name) else {
            found.push(format!("check {} removed", before.name));
            continue;
        };
        if before.required && !after.required {
            found.push(format!("check {} no longer required", before.name));
        }
        if narrows_scope(&before.when_files, &after.when_files) {
            found.push(format!("check {} runs on fewer files (when_files)", before.name));
        }
    }
    found
}

pub fn check_command_changes(old: &[CheckConfig], new: &[CheckConfig]) -> Vec<String> {
    new.iter()
        .filter(|after| old.iter().find(|before| before.name == after.name).is_none_or(|b| b.command != after.command))
        .map(|check| format!("check {} runs: {}", check.name, check.command.join(" ")))
        .collect()
}

pub fn gate_loosenings(old: &GateConfig, new: &GateConfig) -> Vec<String> {
    let mut found = Vec::new();
    if new.fail_on > old.fail_on {
        found.push(format!(
            "gate.fail_on raised from {} to {}: fewer findings will block",
            old.fail_on.as_str(),
            new.fail_on.as_str()
        ));
    }
    for category in old.categories.iter().filter(|category| !new.categories.contains(category)) {
        found.push(format!("gate.categories no longer blocks on {}", category.as_str()));
    }
    if new.min_confidence > old.min_confidence {
        found.push(format!(
            "gate.min_confidence raised from {} to {}: only more certain findings will block",
            old.min_confidence.as_str(),
            new.min_confidence.as_str()
        ));
    }
    let switches = [
        ("gate.fail_on_unmet_criteria", old.fail_on_unmet_criteria, new.fail_on_unmet_criteria),
        ("gate.fail_on_incomplete", old.fail_on_incomplete, new.fail_on_incomplete),
        ("gate.require_reproduce_for_critical", old.require_reproduce_for_critical, new.require_reproduce_for_critical),
    ];
    for (name, before, after) in switches {
        if before && !after {
            found.push(format!("{name} turned off"));
        }
    }
    if old.unverifiable == UnverifiablePolicy::Strict && new.unverifiable == UnverifiablePolicy::Advisory {
        found.push("gate.unverifiable relaxed from strict to advisory".into());
    }
    found
}

#[cfg(test)]
mod tests {
    use super::super::agents::DesignCheck;
    use super::*;
    use qgate_review::application::{Category, Confidence, Severity};

    fn gate() -> GateConfig {
        GateConfig {
            fail_on: Severity::Major,
            categories: vec![Category::Security, Category::Correctness],
            min_confidence: Confidence::Medium,
            ..GateConfig::default()
        }
    }

    fn server() -> ServerConfig {
        ServerConfig {
            checks: vec![
                CheckConfig { name: "lint".into(), command: vec!["make".into(), "lint".into()], ..Default::default() },
                CheckConfig { name: "test".into(), when_files: vec!["src/**".into()], ..Default::default() },
            ],
            ..ServerConfig::default()
        }
    }

    fn loosened(edit: impl FnOnce(&mut ServerConfig)) -> Vec<String> {
        let mut next = server();
        edit(&mut next);
        config_loosenings(&server(), &next)
    }

    #[test]
    fn each_review_check_and_switch_relaxation_is_reported() {
        let cases: Vec<(&str, Vec<String>)> = vec![
            ("review.ignore", loosened(|c| c.review.ignore.push("src/**".into()))),
            ("review.max_file_kb", loosened(|c| c.review.max_file_kb -= 1)),
            ("review.guidelines", loosened(|c| c.review.guidelines = "be nice".into())),
            ("review.guideline_files", loosened(|c| c.review.guideline_files.clear())),
            ("check test removed", loosened(|c| c.checks.truncate(1))),
            ("check lint no longer required", loosened(|c| c.checks[0].required = false)),
            ("check lint runs on fewer", loosened(|c| c.checks[0].when_files = vec!["docs/**".into()])),
            ("check test runs on fewer", loosened(|c| c.checks[1].when_files = vec!["lib/**".into()])),
            ("watch.enabled", loosened(|c| c.watch.enabled = false)),
            ("watch.review_on_push", loosened(|c| c.watch.review_on_push = false)),
            ("quality.enabled", loosened(|c| c.quality.enabled = false)),
            ("regression.enabled", loosened(|c| c.regression.enabled = false)),
            ("agents.enabled", loosened(|c| c.agents.enabled = false)),
            ("agents.ticket_analyst.enabled", loosened(|c| c.agents.ticket_analyst.enabled = false)),
            ("agents.tests.enabled", loosened(|c| c.agents.tests.enabled = false)),
            ("agents.architecture.enabled", loosened(|c| c.agents.architecture.enabled = false)),
        ];
        for (expected, found) in cases {
            assert_eq!(found.len(), 1, "{expected}: {found:?}");
            assert!(found[0].contains(expected), "{expected}: {found:?}");
        }
    }

    #[test]
    fn turning_jira_off_is_reported() {
        let mut on = server();
        on.jira.enabled = true;
        let found = config_loosenings(&on, &server());
        assert_eq!(found, ["jira.enabled turned off"]);
        assert!(config_loosenings(&server(), &on).is_empty());
    }

    #[test]
    fn blocking_agents_and_design_checks_that_stop_blocking_are_reported() {
        let mut strict = server();
        strict.agents.tests.on_fail = FailAction::Block;
        strict.agents.architecture.on_violation = FailAction::Block;
        strict.figma.enabled = true;
        strict.figma.block_on = vec![DesignCheck::Copy];
        assert_eq!(
            config_loosenings(&strict, &server()),
            [
                "figma.enabled turned off",
                "agents.tests.on_fail relaxed from block to warn",
                "agents.architecture.on_violation relaxed from block to warn",
                "figma.block_on no longer blocks on copy",
            ]
        );
        assert!(config_loosenings(&server(), &strict).is_empty());
    }

    #[test]
    fn widening_or_neutral_edits_are_not_loosenings() {
        assert!(loosened(|_| {}).is_empty());
        assert!(loosened(|c| c.review.max_file_kb += 1).is_empty());
        assert!(loosened(|c| c.checks[1].when_files.push("lib/**".into())).is_empty());
        assert!(loosened(|c| c.checks[1].when_files.clear()).is_empty());
        assert!(loosened(|c| c.checks.push(CheckConfig { name: "new".into(), ..Default::default() })).is_empty());
        assert!(loosened(|c| c.checks[0].command.push("-x".into())).is_empty());
    }

    #[test]
    fn added_or_changed_check_commands_are_reported() {
        let old = server().checks;
        assert!(check_command_changes(&old, &old).is_empty());
        let mut changed = old.clone();
        changed[0].command = vec!["curl".into(), "evil".into()];
        changed.push(CheckConfig { name: "extra".into(), command: vec!["sh".into()], ..Default::default() });
        let found = check_command_changes(&old, &changed);
        assert_eq!(found, ["check lint runs: curl evil", "check extra runs: sh"]);
    }

    #[test]
    fn an_identical_or_stricter_gate_is_not_a_loosening() {
        let stricter = GateConfig {
            fail_on: Severity::Minor,
            categories: vec![Category::Security, Category::Correctness, Category::Performance],
            min_confidence: Confidence::Low,
            ..gate()
        };
        assert!(gate_loosenings(&gate(), &gate()).is_empty());
        assert!(gate_loosenings(&gate(), &stricter).is_empty());
    }

    #[test]
    fn each_relaxation_is_reported() {
        let cases = [
            (GateConfig { fail_on: Severity::Critical, ..gate() }, "gate.fail_on"),
            (GateConfig { categories: vec![Category::Security], ..gate() }, "gate.categories"),
            (GateConfig { min_confidence: Confidence::High, ..gate() }, "gate.min_confidence"),
            (GateConfig { fail_on_unmet_criteria: false, ..gate() }, "gate.fail_on_unmet_criteria"),
            (GateConfig { fail_on_incomplete: false, ..gate() }, "gate.fail_on_incomplete"),
            (GateConfig { require_reproduce_for_critical: false, ..gate() }, "gate.require_reproduce_for_critical"),
            (GateConfig { unverifiable: UnverifiablePolicy::Advisory, ..gate() }, "gate.unverifiable"),
        ];
        for (next, field) in cases {
            let found = gate_loosenings(&gate(), &next);
            assert_eq!(found.len(), 1, "{field}: {found:?}");
            assert!(found[0].starts_with(field), "{found:?}");
        }
    }

    #[test]
    fn turning_a_switch_on_or_lowering_the_bar_is_never_a_loosening() {
        let off = GateConfig { fail_on_incomplete: false, ..gate() };
        assert!(gate_loosenings(&off, &gate()).is_empty());
        let high = GateConfig { fail_on: Severity::Critical, min_confidence: Confidence::High, ..gate() };
        assert!(gate_loosenings(&high, &gate()).is_empty());
    }
}

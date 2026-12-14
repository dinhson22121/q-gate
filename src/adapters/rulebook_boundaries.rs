use std::fmt::Display;

use qgate_conventions::application::{Rule, RuleStatus, Rulebook};
use qgate_quality::{ImportBoundary, parse_boundary_directives};

pub fn rulebook_boundaries<E: Display>(
    lookup: Result<Option<Rulebook>, E>,
    use_inferred_rules: bool,
) -> Vec<ImportBoundary> {
    match lookup {
        Ok(Some(rulebook)) => boundaries_from_rulebook(&rulebook, use_inferred_rules),
        Ok(None) => Vec::new(),
        Err(e) => {
            eprintln!("qgate: warning: cannot read the rulebook for architecture boundaries: {e}");
            Vec::new()
        }
    }
}

fn boundaries_from_rulebook(rulebook: &Rulebook, use_inferred_rules: bool) -> Vec<ImportBoundary> {
    rulebook.rules.iter().filter(|rule| rule.is_usable(use_inferred_rules)).flat_map(rule_boundaries).collect()
}

fn rule_boundaries(rule: &Rule) -> Vec<ImportBoundary> {
    let mut texts = vec![rule.description.as_str()];
    texts.extend(rule.lint_suggestion.as_deref());
    parse_boundary_directives(&rule.id, &rule.title, rule.status == RuleStatus::Approved, &texts)
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use qgate_conventions::application::RuleKind;

    fn rule(id: &str, status: RuleStatus, description: &str, lint: Option<&str>) -> Rule {
        Rule {
            id: id.into(),
            title: format!("rule {id}"),
            description: description.into(),
            kind: RuleKind::Explicit,
            status,
            scope_globs: vec![],
            examples: vec![],
            lint_suggestion: lint.map(String::from),
        }
    }

    #[test]
    fn boundaries_come_from_usable_rules_with_directives() {
        let directive = "qgate:go-import-deny scope=internal/domain/** deny=net/http";
        let rulebook = Rulebook {
            repo: "r".into(),
            fingerprint: "f".into(),
            created_at: Utc::now(),
            rules: vec![
                rule("R1", RuleStatus::Approved, directive, None),
                rule("R2", RuleStatus::Proposed, "plain prose", Some(directive)),
                rule("R3", RuleStatus::Rejected, directive, None),
            ],
        };
        let strict = boundaries_from_rulebook(&rulebook, false);
        assert_eq!(strict.len(), 1);
        assert!((strict[0].id.as_str(), strict[0].approved) == ("R1", true));
        let with_inferred = boundaries_from_rulebook(&rulebook, true);
        assert_eq!(
            with_inferred.iter().map(|b| (b.id.as_str(), b.approved)).collect::<Vec<_>>(),
            [("R1", true), ("R2", false)]
        );
    }

    #[test]
    fn a_missing_or_unreadable_rulebook_yields_no_boundaries() {
        assert!(rulebook_boundaries(Ok::<_, String>(None), true).is_empty());
        assert!(rulebook_boundaries(Err::<Option<Rulebook>, _>("locked"), true).is_empty());
    }
}

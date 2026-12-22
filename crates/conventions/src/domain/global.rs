use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::rulebook::{Rule, RuleStatus, Rulebook, TeamRule, TeamRuleError, apply_team_rules, normalize_title};

pub const GLOBAL_ID_PREFIX: char = 'G';

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalRules {
    pub rules: Vec<Rule>,
}

impl GlobalRules {
    pub fn rule(&self, id: &str) -> Option<&Rule> {
        self.rules.iter().find(|r| r.id == id)
    }

    pub fn with_rules(&self, writes: &[TeamRule]) -> Result<Self, TeamRuleError> {
        let (rules, _) = apply_team_rules(&self.rules, writes, GLOBAL_ID_PREFIX)?;
        Ok(Self { rules })
    }

    pub fn with_shared(&self, rule: &Rule) -> Result<Self, TeamRuleError> {
        let title = normalize_title(&rule.title);
        let same_title = self.rules.iter().find(|r| normalize_title(&r.title) == title);
        if same_title.is_some_and(|r| r.description != rule.description || r.scope_globs != rule.scope_globs) {
            return Err(TeamRuleError::AlreadyGlobal(rule.title.clone()));
        }
        self.with_rules(&[TeamRule {
            replaces: None,
            title: rule.title.clone(),
            description: rule.description.clone(),
            scope_globs: rule.scope_globs.clone(),
            status: RuleStatus::Approved,
        }])
    }

    pub fn replaced_by(&self, writes: &[TeamRule]) -> Result<Self, TeamRuleError> {
        let titles: HashSet<String> = writes.iter().map(|w| normalize_title(&w.title)).collect();
        let kept = self.rules.iter().filter(|r| titles.contains(&normalize_title(&r.title))).cloned().collect();
        Self { rules: kept }.with_rules(writes)
    }

    pub fn without_rule(&self, id: &str) -> Option<Self> {
        self.rule(id)?;
        Some(Self { rules: self.rules.iter().filter(|r| r.id != id).cloned().collect() })
    }

    pub fn applied_to(&self, book: Rulebook, turned_off: &HashSet<String>) -> Rulebook {
        let active: Vec<Rule> = self
            .rules
            .iter()
            .filter(|r| r.status != RuleStatus::Rejected && !turned_off.contains(&r.id))
            .cloned()
            .collect();
        let titles: HashSet<String> = active.iter().map(|r| normalize_title(&r.title)).collect();
        let own = book.rules.iter().filter(|r| !titles.contains(&normalize_title(&r.title))).cloned();
        let rules = active.iter().cloned().chain(own).collect();
        Rulebook { rules, ..book }
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::domain::rulebook::{RuleKind, RuleRef};

    fn write(title: &str) -> TeamRule {
        TeamRule {
            replaces: None,
            title: title.into(),
            description: format!("{title}."),
            scope_globs: Vec::new(),
            status: RuleStatus::Approved,
        }
    }

    fn global(titles: &[&str]) -> GlobalRules {
        titles.iter().fold(GlobalRules::default(), |rules, title| rules.with_rules(&[write(title)]).unwrap())
    }

    fn book(titles: &[&str]) -> Rulebook {
        let writes: Vec<TeamRule> = titles.iter().map(|t| write(t)).collect();
        Rulebook::empty("/repos/a".into(), Utc::now()).with_team_rules(&writes).unwrap().0
    }

    fn reference(id: &str, title: &str) -> RuleRef {
        RuleRef { id: id.into(), title: title.into() }
    }

    fn ids(book: &Rulebook) -> Vec<&str> {
        book.rules.iter().map(|r| r.id.as_str()).collect()
    }

    #[test]
    fn rules_get_global_ids_and_keep_them_when_edited() {
        let rules = global(&["Domain is pure", "No comments"]);
        let edit = TeamRule {
            replaces: Some(RuleRef { id: "G1".into(), title: "Domain is pure".into() }),
            ..write("Domain stays pure")
        };
        let edited = rules.with_rules(&[edit]).unwrap();
        assert_eq!(edited.rule("G1").unwrap().title, "Domain stays pure");
        assert_eq!(edited.rule("G1").unwrap().kind, RuleKind::Team);
        assert_eq!(edited.rules.len(), 2);
    }

    #[test]
    fn replacing_keeps_the_ids_of_rules_that_stay() {
        let rules = global(&["Domain is pure", "No comments"]);
        let replaced = rules.replaced_by(&[write("Money is decimal"), write("no COMMENTS")]).unwrap();
        let found: Vec<(&str, &str)> = replaced.rules.iter().map(|r| (r.id.as_str(), r.title.as_str())).collect();
        assert_eq!(found, [("G2", "no COMMENTS"), ("G3", "Money is decimal")]);
        assert!(rules.replaced_by(&[]).unwrap().rules.is_empty());
    }

    #[test]
    fn a_shared_repository_rule_becomes_an_approved_global_rule() {
        let (rule, _) = book(&["No comments"]).without_rule(&reference("R1", "no comments")).unwrap();
        let shared = global(&["Domain is pure"]).with_shared(&Rule { status: RuleStatus::Proposed, ..rule }).unwrap();
        let added = shared.rule("G2").unwrap();
        assert_eq!(
            (added.title.as_str(), added.status, added.kind),
            ("No comments", RuleStatus::Approved, RuleKind::Team)
        );
    }

    #[test]
    fn sharing_reuses_an_identical_global_rule_and_never_overwrites_a_different_one() {
        let rules = global(&["No comments"]);
        let same = rules.rules[0].clone();
        assert_eq!(rules.with_shared(&same).unwrap(), rules);
        let other = Rule { description: "Only in tests.".into(), ..same };
        assert_eq!(rules.with_shared(&other), Err(TeamRuleError::AlreadyGlobal("No comments".into())));
    }

    #[test]
    fn taking_a_rule_out_of_a_repository_needs_the_current_id_and_title() {
        let rules = book(&["No comments", "Money is decimal"]);
        let (taken, rest) = rules.without_rule(&reference("R1", "No comments")).unwrap();
        assert_eq!(taken.title, "No comments");
        assert_eq!(ids(&rest), ["R2"]);
        let stale = rules.without_rule(&reference("R1", "Money is decimal"));
        assert_eq!(stale.unwrap_err(), TeamRuleError::StaleReference("R1".into()));
    }

    #[test]
    fn removing_needs_a_known_rule() {
        let rules = global(&["Domain is pure"]);
        assert!(rules.without_rule("G1").unwrap().rules.is_empty());
        assert_eq!(rules.without_rule("G9"), None);
    }

    #[test]
    fn global_rules_come_first_and_replace_repository_rules_with_the_same_title() {
        let merged = global(&["No comments"]).applied_to(book(&["no  COMMENTS", "Money is decimal"]), &HashSet::new());
        assert_eq!(ids(&merged), ["G1", "R2"]);
        assert_eq!(merged.repo, "/repos/a");
    }

    #[test]
    fn a_global_rule_turned_off_or_rejected_leaves_the_repository_rule_in_place() {
        let off = HashSet::from(["G1".to_string()]);
        let merged = global(&["No comments", "Domain is pure"]).applied_to(book(&["No comments"]), &off);
        assert_eq!(ids(&merged), ["G2", "R1"]);

        let rejected = GlobalRules::default()
            .with_rules(&[TeamRule { status: RuleStatus::Rejected, ..write("No comments") }])
            .unwrap();
        assert_eq!(ids(&rejected.applied_to(book(&["No comments"]), &HashSet::new())), ["R1"]);
    }
}

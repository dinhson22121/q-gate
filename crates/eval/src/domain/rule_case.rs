use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use globset::{Glob, GlobSetBuilder};
use serde::{Deserialize, Serialize};

use super::case::{
    CaseRule, CaseRuleScope, ExpectedFinding, ForbiddenFinding, GoldenCase, is_safe_relative_path, language_of,
    validate_case,
};
use super::eval_base::{CodeFile, slug};
use qgate_review::application::Category;

pub const MAX_CASE_LINES: usize = 80;
const VIOLATION_TOLERANCE: u32 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnedRule {
    pub scope: CaseRuleScope,
    pub title: String,
    pub description: String,
    pub scope_globs: Vec<String>,
    pub example_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleCaseDraft {
    pub rule_number: usize,
    pub breaking: CodeFile,
    pub quote: String,
    pub following: CodeFile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearnedCase {
    pub case_id: String,
    pub scope: CaseRuleScope,
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub scope_globs: Vec<String>,
}

impl LearnedCase {
    pub fn new(case_id: String, rule: &LearnedRule) -> Self {
        Self {
            case_id,
            scope: rule.scope,
            title: rule.title.clone(),
            description: rule.description.clone(),
            scope_globs: rule.scope_globs.clone(),
        }
    }

    fn tests(&self, rule: &LearnedRule) -> bool {
        self.scope == rule.scope
            && self.title == rule.title
            && self.description == rule.description
            && self.scope_globs == rule.scope_globs
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LearnedCases {
    pub repo_path: String,
    pub learned_at: Option<DateTime<Utc>>,
    pub rules_cost_usd: f64,
    pub cases_cost_usd: f64,
    pub cases: Vec<LearnedCase>,
    pub without_case: Vec<String>,
}

impl LearnedCases {
    pub fn is_outdated(&self, rules_built_at: DateTime<Utc>) -> bool {
        self.learned_at.is_none_or(|at| at < rules_built_at)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct CasePlan {
    pub kept: Vec<LearnedCase>,
    pub outdated: Vec<LearnedCase>,
    pub missing: Vec<LearnedRule>,
}

pub fn plan_cases(existing: Vec<LearnedCase>, rules: &[LearnedRule]) -> CasePlan {
    let (kept, outdated): (Vec<_>, Vec<_>) =
        existing.into_iter().partition(|case| rules.iter().any(|rule| case.tests(rule)));
    let missing = rules.iter().filter(|rule| !kept.iter().any(|case| case.tests(rule))).cloned().collect();
    CasePlan { kept, outdated, missing }
}

pub fn rule_case_id(repo_name: &str, title: &str, taken: &BTreeSet<String>) -> String {
    let wanted = format!("{}-rule-{}", slug(repo_name), slug(title));
    if !taken.contains(&wanted) {
        return wanted;
    }
    (2..).map(|n| format!("{wanted}-{n}")).find(|id| !taken.contains(id)).unwrap_or(wanted)
}

fn in_scope(rule: &LearnedRule, path: &str) -> bool {
    let globs: Vec<Glob> = rule.scope_globs.iter().filter_map(|pattern| Glob::new(pattern).ok()).collect();
    if globs.is_empty() {
        return true;
    }
    let mut set = GlobSetBuilder::new();
    globs.into_iter().for_each(|glob| {
        set.add(glob);
    });
    set.build().is_ok_and(|set| set.is_match(path))
}

fn is_usable(rule: &LearnedRule, file: &CodeFile) -> bool {
    let plain = file.path.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\'));
    let lines = file.content.lines().count();
    plain && is_safe_relative_path(&file.path) && (1..=MAX_CASE_LINES).contains(&lines) && in_scope(rule, &file.path)
}

fn only_line_with(content: &str, quote: &str) -> Option<u32> {
    let quote = quote.trim();
    if quote.is_empty() {
        return None;
    }
    let mut found = (1u32..).zip(content.lines()).filter(|(_, line)| line.contains(quote)).map(|(number, _)| number);
    let line = found.next()?;
    found.next().is_none().then_some(line)
}

pub fn rule_case(id: String, repo_path: &str, rule: &LearnedRule, draft: &RuleCaseDraft) -> Option<GoldenCase> {
    let (breaking, following) = (&draft.breaking, &draft.following);
    if breaking.path == following.path || !is_usable(rule, breaking) || !is_usable(rule, following) {
        return None;
    }
    let line = only_line_with(&breaking.content, &draft.quote)?;
    let middle = (following.content.lines().count() as u32).div_ceil(2);
    let case = GoldenCase {
        id,
        description: format!("One file breaks the rule and one follows it: {}", rule.title),
        language: language_of(&[breaking.path.clone(), following.path.clone()]),
        ticket: None,
        rule: Some(CaseRule {
            scope: rule.scope,
            title: rule.title.clone(),
            repo: (rule.scope == CaseRuleScope::Repository).then(|| repo_path.to_string()),
        }),
        criteria: Vec::new(),
        expected: vec![ExpectedFinding {
            file: breaking.path.clone(),
            line,
            line_tolerance: VIOLATION_TOLERANCE,
            category: Category::Architecture,
            min_severity: None,
        }],
        forbidden: vec![ForbiddenFinding {
            file: following.path.clone(),
            line: middle,
            line_tolerance: middle,
            category: Some(Category::Architecture),
            min_severity: None,
        }],
    };
    validate_case(&case).ok().map(|()| case)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn rule(title: &str) -> LearnedRule {
        LearnedRule {
            scope: CaseRuleScope::Repository,
            title: title.into(),
            description: "d".into(),
            scope_globs: vec!["src/**".into()],
            example_files: Vec::new(),
        }
    }

    fn file(path: &str, content: &str) -> CodeFile {
        CodeFile { path: path.into(), content: content.into() }
    }

    fn draft() -> RuleCaseDraft {
        RuleCaseDraft {
            rule_number: 1,
            breaking: file("src/orders.rs", "fn a() {\n    query(\"SELECT 1\");\n}\n"),
            quote: "query(\"SELECT 1\")".into(),
            following: file("src/users.rs", "fn b() {\n    repository.all();\n}\n"),
        }
    }

    #[test]
    fn a_case_expects_the_breaking_line_and_forbids_the_following_file() {
        let case = rule_case("shop-rule-no-sql".into(), "/repos/shop", &rule("No SQL"), &draft()).unwrap();

        assert_eq!((case.expected[0].file.as_str(), case.expected[0].line), ("src/orders.rs", 2));
        assert_eq!((case.forbidden[0].file.as_str(), case.forbidden[0].line), ("src/users.rs", 2));
        assert_eq!(case.rule.as_ref().unwrap().repo.as_deref(), Some("/repos/shop"));

        let global = LearnedRule { scope: CaseRuleScope::Global, ..rule("No SQL") };
        assert_eq!(rule_case("a".into(), "/repos/shop", &global, &draft()).unwrap().rule.unwrap().repo, None);
    }

    #[test]
    fn drafts_that_cannot_be_trusted_are_dropped() {
        let build = |draft: RuleCaseDraft| rule_case("a".into(), "/repos/shop", &rule("No SQL"), &draft);
        let long = "x\n".repeat(MAX_CASE_LINES + 1);

        assert!(build(RuleCaseDraft { quote: "missing".into(), ..draft() }).is_none());
        assert!(build(RuleCaseDraft { quote: " ".into(), ..draft() }).is_none());
        assert!(build(RuleCaseDraft { breaking: file("src/a.rs", "q\nq\n"), quote: "q".into(), ..draft() }).is_none());
        assert!(build(RuleCaseDraft { breaking: file("../a.rs", "q\n"), quote: "q".into(), ..draft() }).is_none());
        assert!(build(RuleCaseDraft { following: file("docs/a.rs", "ok\n"), ..draft() }).is_none());
        assert!(build(RuleCaseDraft { following: file("src/b.rs", &long), ..draft() }).is_none());
        assert!(build(RuleCaseDraft { following: draft().breaking, ..draft() }).is_none());
    }

    #[test]
    fn only_new_or_reworded_rules_need_a_case() {
        let kept = LearnedCase::new("a".into(), &rule("Same"));
        let gone = LearnedCase::new("b".into(), &rule("Gone"));
        let reworded = LearnedRule { description: "new".into(), ..rule("Reworded") };
        let old = LearnedCase::new("c".into(), &rule("Reworded"));

        let plan = plan_cases(vec![kept.clone(), gone.clone(), old.clone()], &[rule("Same"), reworded.clone()]);

        assert_eq!(plan, CasePlan { kept: vec![kept], outdated: vec![gone, old], missing: vec![reworded] });
    }

    #[test]
    fn case_ids_stay_unique() {
        let taken = BTreeSet::from(["shop-rule-no-sql".to_string()]);
        assert_eq!(rule_case_id("Shop", "No SQL", &BTreeSet::new()), "shop-rule-no-sql");
        assert_eq!(rule_case_id("Shop", "No SQL!", &taken), "shop-rule-no-sql-2");
    }

    #[test]
    fn cases_are_outdated_until_they_cover_the_latest_rules() {
        let at = |day| Utc.with_ymd_and_hms(2026, 12, day, 0, 0, 0).unwrap();
        let learned = |learned_at| LearnedCases { learned_at, ..LearnedCases::default() };
        assert!(learned(None).is_outdated(at(1)));
        assert!(learned(Some(at(1))).is_outdated(at(2)));
        assert!(!learned(Some(at(2))).is_outdated(at(1)));
    }
}

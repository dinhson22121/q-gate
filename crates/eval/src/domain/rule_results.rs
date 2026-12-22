use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::case::{CaseRule, CaseRuleScope};
use super::run::EvalRun;
use qgate_review::application::Category;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CatchCount {
    pub caught: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct BaselineResults {
    pub bugs: CatchCount,
    pub security: CatchCount,
    pub false_alarms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleResult {
    pub scope: CaseRuleScope,
    pub title: String,
    pub caught: u32,
    pub total: u32,
    pub run_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastRunInfo {
    pub id: i64,
    pub created_at: DateTime<Utc>,
    pub model: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RuleResultsSummary {
    pub rules: Vec<RuleResult>,
    pub baseline: Option<BaselineResults>,
    pub last_run: Option<LastRunInfo>,
}

fn normalize_title(title: &str) -> String {
    title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_shown(rule: &CaseRule, repo: Option<&str>) -> bool {
    rule.scope == CaseRuleScope::Global || (repo.is_some() && rule.repo.as_deref() == repo)
}

fn scores_of(run: &EvalRun, repo: Option<&str>) -> BTreeMap<(CaseRuleScope, String), RuleResult> {
    let mut results: BTreeMap<(CaseRuleScope, String), RuleResult> = BTreeMap::new();
    for score in &run.results {
        let Some(rule) = score.rule.as_ref().filter(|rule| is_shown(rule, repo)) else { continue };
        let entry = results.entry((rule.scope, normalize_title(&rule.title))).or_insert_with(|| RuleResult {
            scope: rule.scope,
            title: rule.title.clone(),
            caught: 0,
            total: 0,
            run_id: run.id,
        });
        entry.total += score.expected.len() as u32;
        entry.caught += score.expected.iter().filter(|expected| expected.caught).count() as u32;
    }
    results
}

fn baseline_of(run: &EvalRun) -> BaselineResults {
    let mut baseline = BaselineResults::default();
    for score in run.results.iter().filter(|score| score.rule.is_none()) {
        for expected in &score.expected {
            let count =
                if expected.category == Category::Security { &mut baseline.security } else { &mut baseline.bugs };
            count.total += 1;
            count.caught += u32::from(expected.caught);
        }
        baseline.false_alarms += score.forbidden_hits.len() as u32;
    }
    baseline
}

pub fn summarize_rule_results(newest_first: &[EvalRun], repo: Option<&str>) -> RuleResultsSummary {
    let mut rules = BTreeMap::new();
    for run in newest_first {
        for (key, result) in scores_of(run, repo) {
            rules.entry(key).or_insert(result);
        }
    }
    let last_full = newest_first.iter().find(|run| !run.partial);
    RuleResultsSummary {
        rules: rules.into_values().filter(|result| result.total > 0).collect(),
        baseline: last_full.map(baseline_of),
        last_run: last_full.map(|run| LastRunInfo {
            id: run.id,
            created_at: run.created_at,
            model: run.provenance.model.clone(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::domain::scoring::{CaseScore, CaseSource, ExpectedOutcome, ObservedFinding};
    use qgate_history::application::RunProvenance;
    use qgate_review::application::Severity;

    fn at(day: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, day, 0, 0, 0).unwrap()
    }

    fn prov(model: &str) -> RunProvenance {
        RunProvenance {
            cli: "claude".into(),
            cli_version: "1.0.0".into(),
            model: model.into(),
            prompt_hash: "p".into(),
        }
    }

    fn expected(category: Category, caught: bool) -> ExpectedOutcome {
        ExpectedOutcome { label: "a.rs:1".into(), category, caught, matched_line: caught.then_some(1) }
    }

    fn false_alarm() -> ObservedFinding {
        ObservedFinding {
            file: "a.rs".into(),
            line: 5,
            category: Category::Correctness,
            severity: Severity::Minor,
            title: "fp".into(),
            explanation: String::new(),
        }
    }

    fn case_score(
        case_id: &str,
        rule: Option<CaseRule>,
        expected: Vec<ExpectedOutcome>,
        forbidden_hits: Vec<ObservedFinding>,
    ) -> CaseScore {
        CaseScore {
            case_id: case_id.into(),
            repetition: 0,
            content_hash: String::new(),
            source: CaseSource::Shipped,
            expected,
            forbidden_hits,
            unlabeled: Vec::new(),
            criteria: Vec::new(),
            duration_ms: 10,
            cost_usd: 0.01,
            tests: None,
            rule,
        }
    }

    fn make_run(id: i64, day: u32, model: &str, partial: bool, results: Vec<CaseScore>) -> EvalRun {
        let mut run = EvalRun::new(at(day), prov(model), 1, false, results).with_partial(partial);
        run.id = id;
        run
    }

    fn rule(title: &str, repo: Option<&str>) -> Option<CaseRule> {
        let scope = if repo.is_some() { CaseRuleScope::Repository } else { CaseRuleScope::Global };
        Some(CaseRule { scope, title: title.into(), repo: repo.map(String::from) })
    }

    fn scored(id: &str, rule: Option<CaseRule>, caught: bool) -> CaseScore {
        case_score(id, rule, vec![expected(Category::Architecture, caught)], vec![])
    }

    fn shown(summary: &RuleResultsSummary) -> Vec<(&str, u32, u32, i64)> {
        summary.rules.iter().map(|r| (r.title.as_str(), r.caught, r.total, r.run_id)).collect()
    }

    #[test]
    fn nothing_is_known_before_the_first_run() {
        assert_eq!(summarize_rule_results(&[], None), RuleResultsSummary::default());
    }

    #[test]
    fn a_rule_shows_its_newest_run_even_when_that_run_covered_one_repository() {
        let shop = Some("/repos/shop");
        let newest = make_run(2, 2, "m", true, vec![scored("new-id", rule("Use Decimal!", shop), true)]);
        let full = make_run(
            1,
            1,
            "m",
            false,
            vec![
                scored("old-id", rule("Use decimal", shop), false),
                scored("g1", rule("No unwrap", None), true),
                scored("g2", rule("No unwrap", None), false),
                scored("other", rule("Other repo", Some("/repos/other")), true),
                case_score("none", rule("Nothing expected", None), vec![], vec![]),
            ],
        );
        let runs = [newest, full];

        let for_shop = summarize_rule_results(&runs, shop);
        assert_eq!(shown(&for_shop), [("No unwrap", 1, 2, 1), ("Use Decimal!", 1, 1, 2)]);
        assert_eq!(shown(&summarize_rule_results(&runs, None)), [("No unwrap", 1, 2, 1)]);
        assert_eq!(for_shop.last_run.unwrap().id, 1);
    }

    #[test]
    fn the_baseline_is_the_newest_full_run_without_rule_cases() {
        let base = |id: i64, partial: bool, caught: bool| {
            let expected = vec![expected(Category::Security, caught), expected(Category::Performance, true)];
            let results =
                vec![case_score("b", None, expected, vec![false_alarm()]), scored("g", rule("R", None), true)];
            make_run(id, id as u32, "m", partial, results)
        };
        let summary = summarize_rule_results(&[base(3, true, true), base(2, false, false), base(1, false, true)], None);
        let expected = BaselineResults {
            bugs: CatchCount { caught: 1, total: 1 },
            security: CatchCount { caught: 0, total: 1 },
            false_alarms: 1,
        };
        assert_eq!(summary.baseline, Some(expected));
        assert_eq!(summary.last_run.unwrap().id, 2);
    }
}

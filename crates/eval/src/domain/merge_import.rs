use std::collections::HashMap;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeStyle {
    Merge,
    Rebase,
    Squash,
}

impl MergeStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Rebase => "rebase",
            Self::Squash => "squash",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeEvidence {
    pub base_commit: String,
    pub style: MergeStyle,
    pub changed_paths: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CriterionOutcome {
    Met,
    NotMet,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFacts {
    pub gate_passed: bool,
    pub incomplete: bool,
    pub criteria: Vec<(String, CriterionOutcome)>,
    pub tests: Vec<(String, bool)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ineligible {
    GateFailed,
    Incomplete,
    NoCriteria,
    CriterionNotMet(String),
    TestNotPassed(String),
}

impl fmt::Display for Ineligible {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GateFailed => f.write_str("the gate did not pass"),
            Self::Incomplete => f.write_str("the review was incomplete"),
            Self::NoCriteria => f.write_str("the run has no acceptance criteria"),
            Self::CriterionNotMet(id) => write!(f, "criterion {id} was not met"),
            Self::TestNotPassed(id) => write!(f, "test {id} did not pass"),
        }
    }
}

pub fn eligibility(facts: &RunFacts) -> Result<(), Ineligible> {
    if !facts.gate_passed {
        return Err(Ineligible::GateFailed);
    }
    if facts.incomplete {
        return Err(Ineligible::Incomplete);
    }
    if facts.criteria.is_empty() {
        return Err(Ineligible::NoCriteria);
    }
    if let Some((id, _)) = facts.criteria.iter().find(|(_, outcome)| *outcome != CriterionOutcome::Met) {
        return Err(Ineligible::CriterionNotMet(id.clone()));
    }
    if let Some((id, _)) = facts.tests.iter().find(|(_, passed)| !passed) {
        return Err(Ineligible::TestNotPassed(id.clone()));
    }
    Ok(())
}

pub fn latest_per_branch<T>(runs: Vec<(String, i64, T)>) -> Vec<(String, i64, T)> {
    let mut latest: HashMap<String, (i64, T)> = HashMap::new();
    for (branch, run_id, item) in runs {
        match latest.get(&branch) {
            Some((kept, _)) if *kept >= run_id => {}
            _ => {
                latest.insert(branch, (run_id, item));
            }
        }
    }
    let mut out: Vec<(String, i64, T)> = latest.into_iter().map(|(b, (id, item))| (b, id, item)).collect();
    out.sort_by_key(|(_, id, _)| *id);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passing() -> RunFacts {
        RunFacts {
            gate_passed: true,
            incomplete: false,
            criteria: vec![("AC-1".into(), CriterionOutcome::Met), ("AC-2".into(), CriterionOutcome::Met)],
            tests: vec![("S1".into(), true)],
        }
    }

    #[test]
    fn a_passed_run_with_every_criterion_met_and_every_test_passed_is_eligible() {
        assert_eq!(eligibility(&passing()), Ok(()));
    }

    #[test]
    fn a_run_without_tests_is_eligible_when_its_criteria_are_met() {
        let facts = RunFacts { tests: vec![], ..passing() };
        assert_eq!(eligibility(&facts), Ok(()));
    }

    #[test]
    fn each_failed_condition_is_reported() {
        assert_eq!(eligibility(&RunFacts { gate_passed: false, ..passing() }), Err(Ineligible::GateFailed));
        assert_eq!(eligibility(&RunFacts { incomplete: true, ..passing() }), Err(Ineligible::Incomplete));
        assert_eq!(eligibility(&RunFacts { criteria: vec![], ..passing() }), Err(Ineligible::NoCriteria));
        let unmet = RunFacts {
            criteria: vec![("AC-1".into(), CriterionOutcome::Met), ("AC-2".into(), CriterionOutcome::NotMet)],
            ..passing()
        };
        assert_eq!(eligibility(&unmet), Err(Ineligible::CriterionNotMet("AC-2".into())));
        let failing = RunFacts { tests: vec![("S1".into(), true), ("S2".into(), false)], ..passing() };
        assert_eq!(eligibility(&failing), Err(Ineligible::TestNotPassed("S2".into())));
    }

    #[test]
    fn reasons_read_as_sentences() {
        assert_eq!(Ineligible::CriterionNotMet("AC-4".into()).to_string(), "criterion AC-4 was not met");
        assert_eq!(Ineligible::TestNotPassed("S4".into()).to_string(), "test S4 did not pass");
        assert_eq!(MergeStyle::Squash.as_str(), "squash");
    }

    #[test]
    fn only_the_latest_run_of_each_branch_is_kept() {
        let runs = vec![
            ("feature/a".to_string(), 3, "a3"),
            ("feature/b".to_string(), 4, "b4"),
            ("feature/a".to_string(), 7, "a7"),
            ("feature/a".to_string(), 5, "a5"),
        ];

        let latest = latest_per_branch(runs);

        assert_eq!(latest, vec![("feature/b".to_string(), 4, "b4"), ("feature/a".to_string(), 7, "a7")]);
    }
}

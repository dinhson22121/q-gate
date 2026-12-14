use super::agent_results::{AgentReport, TestEvidence, TestResult, TestVerdict};
use super::requirements::{CriterionAssessment, CriterionStatus, RequirementsReport};
use super::unverifiable::UnverifiableReason;

const NO_TESTS_RAN_MARKERS: [&str; 4] = ["no tests to run", "running 0 tests", "Tests run: 0", "no test files"];

/// A failed assessment needs a re-run, and an ambiguous criterion an answer: tests settle neither.
fn can_ask(reason: Option<UnverifiableReason>) -> bool {
    matches!(
        reason,
        None | Some(
            UnverifiableReason::NeedsContext | UnverifiableReason::NoEvidence | UnverifiableReason::NotAssessed
        )
    )
}

fn really_ran(evidence: &TestEvidence) -> bool {
    !evidence.test_source.trim().is_empty()
        && !evidence.command.is_empty()
        && evidence.exit_code == Some(0)
        && !evidence.code_under_test.is_empty()
        && !NO_TESTS_RAN_MARKERS.iter().any(|marker| evidence.output.contains(marker))
}

fn passed(test: &TestResult) -> bool {
    test.verdict == TestVerdict::Passed && test.evidence.as_ref().is_some_and(really_ran)
}

fn passing_tests<'a>(agents: &'a AgentReport, criterion_id: &str) -> Option<Vec<&'a TestResult>> {
    let brief = agents.brief.as_ref()?;
    let scenarios: Vec<&str> = brief
        .scenarios
        .iter()
        .filter(|s| s.criterion_ids.iter().any(|id| id == criterion_id))
        .map(|s| s.id.as_str())
        .collect();
    if scenarios.is_empty() {
        return None;
    }
    let mut passing = Vec::with_capacity(scenarios.len());
    for scenario in scenarios {
        let result = agents.tests.iter().find(|t| t.scenario_id == scenario)?;
        if !passed(result) {
            return None;
        }
        passing.push(result);
    }
    Some(passing)
}

fn ask_to_confirm(mut assessment: CriterionAssessment, tests: &[&TestResult]) -> CriterionAssessment {
    let ids: Vec<&str> = tests.iter().map(|t| t.scenario_id.as_str()).collect();
    assessment.reason = Some(UnverifiableReason::NeedsConfirmation);
    assessment.explanation = format!(
        "{} Generated test{} {} passed, but a person has to confirm that this proves the criterion.",
        assessment.explanation.trim(),
        if ids.len() == 1 { "" } else { "s" },
        ids.join(", ")
    )
    .trim_start()
    .to_string();
    for test in tests {
        if let Some(evidence) = &test.evidence {
            assessment.evidence.extend(evidence.code_under_test.iter().cloned());
        }
    }
    assessment
}

/// Passing generated tests never satisfy a criterion: the model that may have misread it also wrote the test.
pub fn ask_to_confirm_tested_criteria(
    mut report: RequirementsReport,
    agents: Option<&AgentReport>,
) -> RequirementsReport {
    let Some(agents) = agents else { return report };
    report.assessments = report
        .assessments
        .into_iter()
        .map(|assessment| {
            if assessment.status != CriterionStatus::Unclear
                || assessment.human.is_some()
                || !can_ask(assessment.reason)
            {
                return assessment;
            }
            match passing_tests(agents, &assessment.criterion_id) {
                Some(tests) => ask_to_confirm(assessment, &tests),
                None => assessment,
            }
        })
        .collect();
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::agent_results::{TestScenario, TicketBrief};
    use crate::domain::requirements::{EvidenceRef, HumanMark, Requirements};
    use crate::domain::unverifiable::UnverifiableReason;

    fn evidence(criterion: &str, exit_code: Option<i32>) -> TestEvidence {
        TestEvidence {
            criterion_ids: vec![criterion.into()],
            criterion_texts: vec!["text".into()],
            scenario: TestScenario {
                id: "S1".into(),
                criterion_ids: vec![criterion.into()],
                title: "t".into(),
                given: "g".into(),
                when: "w".into(),
                then: "th".into(),
            },
            test_file: "health_qgate_test.go".into(),
            test_source: "func TestX(t *testing.T) {}".into(),
            command: vec!["go".into(), "test".into()],
            exit_code,
            output: "ok".into(),
            code_under_test: vec![EvidenceRef { file: "health.go".into(), line: 6, quote: "writeJSON".into() }],
            commit: "abc".into(),
            reproduce: "go test".into(),
        }
    }

    fn test(id: &str, criterion: &str, verdict: TestVerdict) -> TestResult {
        let exit_code = if verdict == TestVerdict::Passed { Some(0) } else { Some(1) };
        TestResult {
            scenario_id: id.into(),
            language: "go".into(),
            verdict,
            evidence: Some(evidence(criterion, exit_code)),
            note: String::new(),
            reason: None,
        }
    }

    fn scenario(id: &str, criterion: &str) -> TestScenario {
        TestScenario {
            id: id.into(),
            criterion_ids: vec![criterion.into()],
            title: "t".into(),
            given: "g".into(),
            when: "w".into(),
            then: "th".into(),
        }
    }

    fn agents(tests: Vec<TestResult>) -> AgentReport {
        let scenarios = tests
            .iter()
            .map(|t| {
                scenario(
                    &t.scenario_id,
                    &t.evidence.as_ref().map_or("KAN-1/AC-1".into(), |e| e.criterion_ids[0].clone()),
                )
            })
            .collect();
        AgentReport {
            brief: Some(TicketBrief { scenarios, ..TicketBrief::default() }),
            tests,
            ..AgentReport::default()
        }
    }

    fn report(status: CriterionStatus) -> RequirementsReport {
        RequirementsReport {
            requirements: Requirements { key: "KAN-1".into(), title: String::new(), url: None, criteria: Vec::new() },
            assessments: vec![CriterionAssessment {
                criterion_id: "KAN-1/AC-1".into(),
                status,
                explanation: "writeJSON is outside the change.".into(),
                evidence: Vec::new(),
                reason: (status == CriterionStatus::Unclear).then_some(UnverifiableReason::NeedsContext),
                retried: false,
                human: None,
            }],
        }
    }

    #[test]
    fn an_unclear_criterion_with_passing_tests_stays_unclear_and_asks_a_person() {
        let agents = agents(vec![test("S1", "KAN-1/AC-1", TestVerdict::Passed)]);

        let out = ask_to_confirm_tested_criteria(report(CriterionStatus::Unclear), Some(&agents));

        let assessment = &out.assessments[0];
        assert_eq!(assessment.status, CriterionStatus::Unclear);
        assert_eq!(assessment.reason, Some(UnverifiableReason::NeedsConfirmation));
        assert_eq!(out.unsatisfied(), ["KAN-1/AC-1"], "the gate still sees it as open");
        assert_eq!(
            assessment.explanation,
            "writeJSON is outside the change. Generated test S1 passed, but a person has to confirm that this proves the criterion."
        );
        assert_eq!(assessment.evidence[0].file, "health.go");
    }

    #[test]
    fn a_failing_or_inconclusive_test_for_the_criterion_keeps_it_unclear() {
        for verdict in [TestVerdict::FailedAssertion, TestVerdict::Inconclusive] {
            let agents = agents(vec![test("S1", "KAN-1/AC-1", TestVerdict::Passed), test("S2", "KAN-1/AC-1", verdict)]);

            let out = ask_to_confirm_tested_criteria(report(CriterionStatus::Unclear), Some(&agents));

            assert_eq!(out, report(CriterionStatus::Unclear), "{verdict:?}");
        }
    }

    #[test]
    fn a_judged_criterion_is_never_changed_by_a_test() {
        let agents = agents(vec![test("S1", "KAN-1/AC-1", TestVerdict::Passed)]);

        for status in [CriterionStatus::Met, CriterionStatus::NotMet] {
            assert_eq!(ask_to_confirm_tested_criteria(report(status), Some(&agents)), report(status));
        }
    }

    #[test]
    fn a_passing_test_that_did_not_really_run_is_not_mentioned() {
        let mut no_source = test("S2", "KAN-1/AC-1", TestVerdict::Passed);
        no_source.evidence.as_mut().unwrap().test_source.clear();
        let mut no_code = test("S3", "KAN-1/AC-1", TestVerdict::Passed);
        no_code.evidence.as_mut().unwrap().code_under_test.clear();
        let mut nothing_ran = test("S4", "KAN-1/AC-1", TestVerdict::Passed);
        nothing_ran.evidence.as_mut().unwrap().output = "ok  \tshop-api\t0.1s [no tests to run]".into();
        for broken in [no_source, no_code, nothing_ran] {
            let agents = agents(vec![test("S1", "KAN-1/AC-2", TestVerdict::Passed), broken]);

            let out = ask_to_confirm_tested_criteria(report(CriterionStatus::Unclear), Some(&agents));

            assert_eq!(out, report(CriterionStatus::Unclear));
        }
    }

    #[test]
    fn a_planned_scenario_without_a_result_or_evidence_leaves_the_criterion_alone() {
        let mut inconclusive = test("S2", "KAN-1/AC-1", TestVerdict::Inconclusive);
        inconclusive.evidence = None;
        let mut with_gap = agents(vec![test("S1", "KAN-1/AC-1", TestVerdict::Passed)]);
        with_gap.brief.as_mut().unwrap().scenarios.push(scenario("S2", "KAN-1/AC-1"));
        let mut with_unrun = with_gap.clone();
        with_unrun.tests.push(inconclusive);

        for agents in [with_gap, with_unrun] {
            let out = ask_to_confirm_tested_criteria(report(CriterionStatus::Unclear), Some(&agents));

            assert_eq!(out, report(CriterionStatus::Unclear));
        }
    }

    #[test]
    fn without_a_brief_or_when_tests_cannot_settle_the_reason_nothing_changes() {
        let mut no_brief = agents(vec![test("S1", "KAN-1/AC-1", TestVerdict::Passed)]);
        no_brief.brief = None;
        let with_brief = agents(vec![test("S1", "KAN-1/AC-1", TestVerdict::Passed)]);

        let unbriefed = ask_to_confirm_tested_criteria(report(CriterionStatus::Unclear), Some(&no_brief));
        assert_eq!(unbriefed, report(CriterionStatus::Unclear));
        for reason in [UnverifiableReason::AmbiguousRequirement, UnverifiableReason::ToolError] {
            let mut open = report(CriterionStatus::Unclear);
            open.assessments[0].reason = Some(reason);
            assert_eq!(ask_to_confirm_tested_criteria(open.clone(), Some(&with_brief)), open);
        }
    }

    #[test]
    fn a_test_for_another_criterion_changes_nothing() {
        let agents = agents(vec![test("S1", "KAN-1/AC-2", TestVerdict::Passed)]);

        let out = ask_to_confirm_tested_criteria(report(CriterionStatus::Unclear), Some(&agents));

        assert_eq!(out, report(CriterionStatus::Unclear));
    }

    #[test]
    fn a_human_marked_criterion_and_a_run_without_agents_are_left_alone() {
        let agents = agents(vec![test("S1", "KAN-1/AC-1", TestVerdict::Passed)]);
        let mut marked = report(CriterionStatus::Unclear);
        marked.assessments[0].human = Some(HumanMark::NotApplicable);

        let human = ask_to_confirm_tested_criteria(marked.clone(), Some(&agents));
        let none = ask_to_confirm_tested_criteria(report(CriterionStatus::Unclear), None);

        assert_eq!(human, marked);
        assert_eq!(none, report(CriterionStatus::Unclear));
    }
}

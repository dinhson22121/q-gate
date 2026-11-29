use super::agent_results::{AgentReport, TestEvidence, TestResult, TestVerdict};
use super::requirements::{CriterionAssessment, CriterionStatus, RequirementsReport};
use super::unverifiable::UnverifiableReason;

const NO_TESTS_RAN_MARKERS: [&str; 4] = ["no tests to run", "running 0 tests", "Tests run: 0", "no test files"];

fn promotable(reason: Option<UnverifiableReason>) -> bool {
    matches!(
        reason,
        None | Some(
            UnverifiableReason::NeedsContext
                | UnverifiableReason::NoEvidence
                | UnverifiableReason::NotAssessed
                | UnverifiableReason::ToolError
                | UnverifiableReason::ReviewFailed
        )
    )
}

fn is_runnable_proof(evidence: &TestEvidence) -> bool {
    !evidence.test_source.trim().is_empty()
        && !evidence.command.is_empty()
        && evidence.exit_code == Some(0)
        && !evidence.code_under_test.is_empty()
        && !NO_TESTS_RAN_MARKERS.iter().any(|marker| evidence.output.contains(marker))
}

fn proves(test: &TestResult) -> bool {
    test.verdict == TestVerdict::Passed && test.evidence.as_ref().is_some_and(is_runnable_proof)
}

fn proving_tests<'a>(agents: &'a AgentReport, criterion_id: &str) -> Option<Vec<&'a TestResult>> {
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
    let mut proving = Vec::with_capacity(scenarios.len());
    for scenario in scenarios {
        let result = agents.tests.iter().find(|t| t.scenario_id == scenario)?;
        if !proves(result) {
            return None;
        }
        proving.push(result);
    }
    Some(proving)
}

fn corroborate(mut assessment: CriterionAssessment, tests: &[&TestResult]) -> CriterionAssessment {
    let ids: Vec<&str> = tests.iter().map(|t| t.scenario_id.as_str()).collect();
    assessment.status = CriterionStatus::Met;
    assessment.reason = None;
    assessment.explanation = format!(
        "{} Verified by the passing generated test{} {}.",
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

pub fn corroborate_with_tests(mut report: RequirementsReport, agents: Option<&AgentReport>) -> RequirementsReport {
    let Some(agents) = agents else { return report };
    report.assessments = report
        .assessments
        .into_iter()
        .map(|assessment| {
            if assessment.status != CriterionStatus::Unclear
                || assessment.human.is_some()
                || !promotable(assessment.reason)
            {
                return assessment;
            }
            match proving_tests(agents, &assessment.criterion_id) {
                Some(tests) => corroborate(assessment, &tests),
                None => assessment,
            }
        })
        .collect();
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::domain::agent_results::{TestScenario, TicketBrief};
    use crate::review::domain::requirements::{EvidenceRef, HumanMark, Requirements};
    use crate::review::domain::unverifiable::UnverifiableReason;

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
    fn an_unclear_criterion_proven_by_a_passing_test_becomes_met() {
        let agents = agents(vec![test("S1", "KAN-1/AC-1", TestVerdict::Passed)]);

        let out = corroborate_with_tests(report(CriterionStatus::Unclear), Some(&agents));

        let assessment = &out.assessments[0];
        assert_eq!(assessment.status, CriterionStatus::Met);
        assert_eq!(assessment.reason, None);
        assert_eq!(
            assessment.explanation,
            "writeJSON is outside the change. Verified by the passing generated test S1."
        );
        assert_eq!(assessment.evidence[0].file, "health.go");
    }

    #[test]
    fn a_failing_or_inconclusive_test_for_the_criterion_keeps_it_unclear() {
        for verdict in [TestVerdict::FailedAssertion, TestVerdict::Inconclusive] {
            let agents = agents(vec![test("S1", "KAN-1/AC-1", TestVerdict::Passed), test("S2", "KAN-1/AC-1", verdict)]);

            let out = corroborate_with_tests(report(CriterionStatus::Unclear), Some(&agents));

            assert_eq!(out.assessments[0].status, CriterionStatus::Unclear, "{verdict:?}");
        }
    }

    #[test]
    fn a_not_met_criterion_is_never_overruled_by_a_test() {
        let agents = agents(vec![test("S1", "KAN-1/AC-1", TestVerdict::Passed)]);

        let out = corroborate_with_tests(report(CriterionStatus::NotMet), Some(&agents));

        assert_eq!(out.assessments[0].status, CriterionStatus::NotMet);
    }

    #[test]
    fn a_passing_test_without_runnable_proof_proves_nothing() {
        let mut no_source = test("S2", "KAN-1/AC-1", TestVerdict::Passed);
        no_source.evidence.as_mut().unwrap().test_source.clear();
        let mut no_code = test("S3", "KAN-1/AC-1", TestVerdict::Passed);
        no_code.evidence.as_mut().unwrap().code_under_test.clear();
        let mut nothing_ran = test("S4", "KAN-1/AC-1", TestVerdict::Passed);
        nothing_ran.evidence.as_mut().unwrap().output = "ok  \tshop-api\t0.1s [no tests to run]".into();
        for broken in [no_source, no_code, nothing_ran] {
            let agents = agents(vec![test("S1", "KAN-1/AC-2", TestVerdict::Passed), broken]);

            let out = corroborate_with_tests(report(CriterionStatus::Unclear), Some(&agents));

            assert_eq!(out.assessments[0].status, CriterionStatus::Unclear);
        }
    }

    #[test]
    fn a_planned_scenario_without_a_result_or_evidence_vetoes_the_criterion() {
        let mut inconclusive = test("S2", "KAN-1/AC-1", TestVerdict::Inconclusive);
        inconclusive.evidence = None;
        let mut with_gap = agents(vec![test("S1", "KAN-1/AC-1", TestVerdict::Passed)]);
        with_gap.brief.as_mut().unwrap().scenarios.push(scenario("S2", "KAN-1/AC-1"));
        let mut with_unrun = with_gap.clone();
        with_unrun.tests.push(inconclusive);

        for agents in [with_gap, with_unrun] {
            let out = corroborate_with_tests(report(CriterionStatus::Unclear), Some(&agents));

            assert_eq!(out.assessments[0].status, CriterionStatus::Unclear);
        }
    }

    #[test]
    fn without_a_brief_or_for_an_ambiguous_requirement_nothing_is_promoted() {
        let mut no_brief = agents(vec![test("S1", "KAN-1/AC-1", TestVerdict::Passed)]);
        no_brief.brief = None;
        let with_brief = agents(vec![test("S1", "KAN-1/AC-1", TestVerdict::Passed)]);
        let mut ambiguous = report(CriterionStatus::Unclear);
        ambiguous.assessments[0].reason = Some(UnverifiableReason::AmbiguousRequirement);

        let unbriefed = corroborate_with_tests(report(CriterionStatus::Unclear), Some(&no_brief));
        let unclear_ask = corroborate_with_tests(ambiguous, Some(&with_brief));

        assert_eq!(unbriefed.assessments[0].status, CriterionStatus::Unclear);
        assert_eq!(unclear_ask.assessments[0].status, CriterionStatus::Unclear);
    }

    #[test]
    fn a_test_for_another_criterion_proves_nothing() {
        let agents = agents(vec![test("S1", "KAN-1/AC-2", TestVerdict::Passed)]);

        let out = corroborate_with_tests(report(CriterionStatus::Unclear), Some(&agents));

        assert_eq!(out.assessments[0].status, CriterionStatus::Unclear);
    }

    #[test]
    fn a_human_marked_criterion_and_a_run_without_agents_are_left_alone() {
        let agents = agents(vec![test("S1", "KAN-1/AC-1", TestVerdict::Passed)]);
        let mut marked = report(CriterionStatus::Unclear);
        marked.assessments[0].human = Some(HumanMark::NotApplicable);

        let human = corroborate_with_tests(marked, Some(&agents));
        let none = corroborate_with_tests(report(CriterionStatus::Unclear), None);

        assert_eq!(human.assessments[0].status, CriterionStatus::Unclear);
        assert_eq!(none.assessments[0].status, CriterionStatus::Unclear);
    }
}

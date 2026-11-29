use super::agent_results::{AgentReport, TestEvidence, TestResult, TestVerdict};
use super::requirements::{CriterionAssessment, CriterionStatus, RequirementsReport};

fn covers(test: &TestResult, criterion_id: &str) -> bool {
    test.evidence.as_ref().is_some_and(|e| e.criterion_ids.iter().any(|id| id == criterion_id))
}

fn is_runnable_proof(evidence: &TestEvidence) -> bool {
    !evidence.test_source.trim().is_empty() && !evidence.command.is_empty() && evidence.exit_code == Some(0)
}

fn proving_tests<'a>(agents: &'a AgentReport, criterion_id: &str) -> Option<Vec<&'a TestResult>> {
    let covering: Vec<&TestResult> = agents.tests.iter().filter(|t| covers(t, criterion_id)).collect();
    if covering.iter().any(|t| t.verdict != TestVerdict::Passed) {
        return None;
    }
    let proving: Vec<&TestResult> =
        covering.into_iter().filter(|t| t.evidence.as_ref().is_some_and(is_runnable_proof)).collect();
    (!proving.is_empty()).then_some(proving)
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
            if assessment.status != CriterionStatus::Unclear || assessment.human.is_some() {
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
    use crate::review::domain::agent_results::TestScenario;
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

    fn agents(tests: Vec<TestResult>) -> AgentReport {
        AgentReport { tests, ..AgentReport::default() }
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
    fn tests_for_other_criteria_or_without_runnable_evidence_prove_nothing() {
        let mut no_source = test("S2", "KAN-1/AC-1", TestVerdict::Passed);
        no_source.evidence.as_mut().unwrap().test_source.clear();
        let mut no_evidence = test("S3", "KAN-1/AC-1", TestVerdict::Passed);
        no_evidence.evidence = None;
        let agents = agents(vec![test("S1", "KAN-1/AC-2", TestVerdict::Passed), no_source, no_evidence]);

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

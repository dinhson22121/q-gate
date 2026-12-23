use qgate_review::application::{
    EvidenceRef, Requirements, TestEvidence, TestResult, TestScenario, TestVerdict, UnverifiableReason,
};

use super::classify::{RawRun, RunClass};
use super::language::TestLanguage;
use super::paths::join;
use super::profile::TestTarget;
use super::proof::Proof;
use super::race::{RUNTIME_RACE_NOTE, is_go_runtime_race};

const PROOF_INTERRUPTED_NOTE: &str = "the test passed; the check that it depends on the cited code was interrupted";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRecord {
    pub class: RunClass,
    pub raw: RawRun,
    pub source: String,
}

#[derive(Debug, Clone)]
pub struct ScenarioOutcome<'a> {
    pub scenario: &'a TestScenario,
    pub language: TestLanguage,
    pub criterion_texts: Vec<String>,
    pub commit: &'a str,
    pub repo_root: &'a str,
    pub target: Option<&'a TestTarget>,
    pub runs: &'a [RunRecord],
    pub max_repair_rounds: u32,
    pub proof: Option<Proof>,
    pub code_under_test: Vec<EvidenceRef>,
    pub advisory: Option<TestVerdict>,
    pub explanation: String,
    pub remarks: Vec<String>,
}

pub fn inconclusive(
    scenario_id: &str,
    language: &str,
    reason: UnverifiableReason,
    note: impl Into<String>,
) -> TestResult {
    TestResult {
        scenario_id: scenario_id.to_string(),
        language: language.to_string(),
        verdict: TestVerdict::Inconclusive,
        evidence: None,
        note: note.into(),
        reason: Some(reason),
    }
}

pub fn decide(outcome: ScenarioOutcome<'_>) -> TestResult {
    let language = outcome.language.as_str();
    let id = outcome.scenario.id.as_str();
    let (Some(target), Some(last)) = (outcome.target, outcome.runs.last()) else {
        let note = with_remarks(with_explanation("the test was never run".into(), &outcome), &outcome);
        return inconclusive(id, language, UnverifiableReason::ToolError, note);
    };
    let evidence = assemble_evidence(&outcome, target, last);
    let (verdict, reason, text) = classify_run(&outcome, last, &evidence);
    let mut note = text;
    if let Some(advisory) = outcome.advisory.filter(|a| *a != verdict) {
        note.push_str(&format!("; the agent reported {} (advisory only)", verdict_name(advisory)));
    }
    let note = with_explanation(note, &outcome);
    TestResult {
        scenario_id: id.to_string(),
        language: language.to_string(),
        verdict,
        evidence: Some(evidence),
        note: with_remarks(note, &outcome),
        reason,
    }
}

fn classify_run(
    outcome: &ScenarioOutcome<'_>,
    last: &RunRecord,
    evidence: &TestEvidence,
) -> (TestVerdict, Option<UnverifiableReason>, String) {
    use UnverifiableReason::{TestEvidenceMissing, TestNotRunnable, TestTimeout, TestUnrepairable};
    let inconclusive = |reason, text: String| (TestVerdict::Inconclusive, Some(reason), text);
    match last.class {
        RunClass::Passed => passed_verdict(outcome.proof.as_ref()),
        RunClass::FailedAssertion => match evidence.missing_parts() {
            missing if missing.is_empty() => (TestVerdict::FailedAssertion, None, failure_text(outcome, last)),
            missing => inconclusive(
                TestEvidenceMissing,
                format!("assertion failed but evidence is missing: {}", missing.join(", ")),
            ),
        },
        RunClass::NeedsRepair => inconclusive(
            TestUnrepairable,
            format!(
                "the test did not compile or failed without an assertion (repair rounds used: {} of {})",
                outcome.runs.len().saturating_sub(1),
                outcome.max_repair_rounds
            ),
        ),
        RunClass::TimedOut => inconclusive(TestTimeout, "the test run timed out".to_string()),
        RunClass::ToolchainMissing => inconclusive(
            TestNotRunnable,
            format!("toolchain missing: install {} via QGATE_TOOLCHAINS", outcome.language.toolchain()),
        ),
        RunClass::SetupFailed => inconclusive(TestNotRunnable, setup_failure(&last.raw)),
    }
}

fn passed_verdict(proof: Option<&Proof>) -> (TestVerdict, Option<UnverifiableReason>, String) {
    let inconclusive =
        |text: &str| (TestVerdict::Inconclusive, Some(UnverifiableReason::TestProvesNothing), text.to_string());
    match proof {
        None | Some(Proof::Proven) => (TestVerdict::Passed, None, "the test passed".to_string()),
        Some(Proof::NotCheckable) => (
            TestVerdict::Passed,
            None,
            "the test passed; qgate could not check that it depends on the cited code".to_string(),
        ),
        Some(Proof::Interrupted) => (TestVerdict::Passed, None, PROOF_INTERRUPTED_NOTE.to_string()),
        Some(Proof::NothingCited) => inconclusive("the test passed but cites no production code"),
        Some(Proof::NeverReached) => {
            inconclusive("the test passed but never runs the code it cites: it still passes when that code crashes")
        }
        Some(Proof::ResultUnchecked) => inconclusive(
            "the test passed but does not check the result: it still passes when the cited logic is inverted",
        ),
    }
}

pub fn proof_was_interrupted(result: &TestResult) -> bool {
    result.note.starts_with(PROOF_INTERRUPTED_NOTE)
}

fn failure_text(outcome: &ScenarioOutcome<'_>, last: &RunRecord) -> String {
    if outcome.language == TestLanguage::Go && is_go_runtime_race(&last.raw.output) {
        RUNTIME_RACE_NOTE.to_string()
    } else {
        "an assertion failed".to_string()
    }
}

fn setup_failure(run: &RawRun) -> String {
    match run.spawn_error.as_deref() {
        Some(reason) => format!("the test command could not be started: {reason}"),
        None => "the test command could not be started".to_string(),
    }
}

fn with_explanation(mut note: String, outcome: &ScenarioOutcome<'_>) -> String {
    let explanation = outcome.explanation.trim();
    if !explanation.is_empty() {
        note.push_str(&format!("; agent: {explanation}"));
    }
    note
}

fn with_remarks(mut note: String, outcome: &ScenarioOutcome<'_>) -> String {
    for remark in &outcome.remarks {
        note.push_str("; ");
        note.push_str(remark);
    }
    note
}

fn verdict_name(verdict: TestVerdict) -> &'static str {
    match verdict {
        TestVerdict::Passed => "passed",
        TestVerdict::FailedAssertion => "failed_assertion",
        TestVerdict::Inconclusive => "inconclusive",
    }
}

fn assemble_evidence(outcome: &ScenarioOutcome<'_>, target: &TestTarget, last: &RunRecord) -> TestEvidence {
    TestEvidence {
        criterion_ids: outcome.scenario.criterion_ids.clone(),
        criterion_texts: outcome.criterion_texts.clone(),
        scenario: outcome.scenario.clone(),
        test_file: target.test_file.clone(),
        test_source: last.source.clone(),
        command: target.command.clone(),
        exit_code: last.raw.exit_code,
        output: last.raw.output.clone(),
        code_under_test: outcome.code_under_test.clone(),
        commit: outcome.commit.to_string(),
        reproduce: reproduce_command(outcome.repo_root, target),
    }
}

pub fn criterion_texts(requirements: Option<&Requirements>, ids: &[String]) -> Vec<String> {
    let Some(requirements) = requirements else {
        return Vec::new();
    };
    ids.iter()
        .filter_map(|id| {
            requirements
                .criteria
                .iter()
                .find(|c| *id == c.id || *id == format!("{}/{}", requirements.key, c.id))
                .map(|c| c.text.clone())
        })
        .collect()
}

pub fn reproduce_command(repo_root: &str, target: &TestTarget) -> String {
    let dir = join(repo_root.trim_end_matches('/'), &target.module_dir);
    let command: Vec<String> = target.command.iter().map(|a| shell_quote(a)).collect();
    format!(
        "cd {} && {}  # first save test_source (generated by qgate) as {}",
        shell_quote(&dir),
        command.join(" "),
        target.test_file
    )
}

fn shell_quote(word: &str) -> String {
    let safe = !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "_-./=:,+@%".contains(c));
    if safe { word.to_string() } else { format!("'{}'", word.replace('\'', "'\\''")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qgate_review::application::AcceptanceCriterion;

    fn scenario() -> TestScenario {
        TestScenario {
            id: "S1".into(),
            criterion_ids: vec!["SHOP-7/AC-1".into()],
            title: "sum".into(),
            given: "two numbers".into(),
            when: "Add is called".into(),
            then: "it returns the sum".into(),
        }
    }

    fn target() -> TestTarget {
        TestTarget {
            language: TestLanguage::Go,
            module_dir: "svc".into(),
            test_file: "svc/calc/qgate_s1_test.go".into(),
            command: ["go", "test", "./calc", "-run", "^TestQgateS1", "-count=1"].map(String::from).to_vec(),
        }
    }

    fn run(class: RunClass, exit: i32, output: &str) -> RunRecord {
        RunRecord {
            class,
            raw: RawRun { exit_code: Some(exit), output: output.into(), ..RawRun::default() },
            source: "package calc\nfunc TestQgateS1(t *testing.T) {}".into(),
        }
    }

    fn code_ref() -> EvidenceRef {
        EvidenceRef { file: "svc/calc/calc.go".into(), line: 3, quote: "return a - b".into() }
    }

    fn outcome<'a>(scenario: &'a TestScenario, target: &'a TestTarget, runs: &'a [RunRecord]) -> ScenarioOutcome<'a> {
        ScenarioOutcome {
            scenario,
            language: TestLanguage::Go,
            criterion_texts: vec!["Add returns the sum".into()],
            commit: "abc123",
            repo_root: "/repos/shop",
            target: Some(target),
            runs,
            max_repair_rounds: 3,
            proof: None,
            code_under_test: vec![code_ref()],
            advisory: None,
            explanation: String::new(),
            remarks: Vec::new(),
        }
    }

    #[test]
    fn failed_assertion_with_complete_evidence() {
        let (scenario, target) = (scenario(), target());
        let runs = [run(RunClass::NeedsRepair, 2, "undefined: X"), run(RunClass::FailedAssertion, 1, "--- FAIL")];
        let result = decide(outcome(&scenario, &target, &runs));
        assert_eq!(result.verdict, TestVerdict::FailedAssertion);
        let evidence = result.evidence.unwrap();
        assert!(evidence.missing_parts().is_empty());
        assert_eq!(evidence.output, "--- FAIL");
        assert_eq!(evidence.exit_code, Some(1));
        assert_eq!(evidence.test_file, "svc/calc/qgate_s1_test.go");
        assert_eq!(evidence.commit, "abc123");
        assert_eq!(
            evidence.reproduce,
            "cd /repos/shop/svc && go test ./calc -run '^TestQgateS1' -count=1  \
             # first save test_source (generated by qgate) as svc/calc/qgate_s1_test.go"
        );
    }

    #[test]
    fn runtime_race_failure_says_so() {
        let (scenario, target) = (scenario(), target());
        let crash = "fatal error: concurrent map writes\n\ngoroutine 7 [running]:";
        let runs = [run(RunClass::FailedAssertion, 2, crash)];
        let result = decide(outcome(&scenario, &target, &runs));
        assert_eq!(result.verdict, TestVerdict::FailedAssertion);
        assert!(result.note.contains("data race"), "{}", result.note);
        assert!(!result.note.contains("an assertion failed"));
    }

    #[test]
    fn verdict_comes_from_the_run_not_from_the_model() {
        let (scenario, target) = (scenario(), target());
        let runs = [run(RunClass::Passed, 0, "ok")];
        let mut claimed_failure = outcome(&scenario, &target, &runs);
        claimed_failure.advisory = Some(TestVerdict::FailedAssertion);
        claimed_failure.explanation = "the feature is missing".into();
        let result = decide(claimed_failure);
        assert_eq!(result.verdict, TestVerdict::Passed);
        assert!(result.note.contains("agent reported failed_assertion (advisory only)"), "{}", result.note);
        assert!(result.note.contains("the feature is missing"));
    }

    #[test]
    fn failure_with_missing_evidence_is_inconclusive() {
        let (scenario, target) = (scenario(), target());
        let runs = [run(RunClass::FailedAssertion, 1, "--- FAIL")];
        let mut partial = outcome(&scenario, &target, &runs);
        partial.code_under_test.clear();
        partial.criterion_texts.clear();
        partial.advisory = Some(TestVerdict::FailedAssertion);
        let result = decide(partial);
        assert_eq!(result.verdict, TestVerdict::Inconclusive);
        assert!(result.note.contains("acceptance criterion text"), "{}", result.note);
        assert!(result.note.contains("code under test"));
        assert!(result.evidence.is_some(), "partial evidence is still shown");
        assert_eq!(result.reason, Some(UnverifiableReason::TestEvidenceMissing));
    }

    #[test]
    fn other_run_classes_are_inconclusive() {
        let (scenario, target) = (scenario(), target());
        for (class, expected, reason) in [
            (RunClass::NeedsRepair, "repair rounds used: 0 of 3", UnverifiableReason::TestUnrepairable),
            (RunClass::TimedOut, "timed out", UnverifiableReason::TestTimeout),
            (RunClass::ToolchainMissing, "install go via QGATE_TOOLCHAINS", UnverifiableReason::TestNotRunnable),
            (RunClass::SetupFailed, "could not be started", UnverifiableReason::TestNotRunnable),
        ] {
            let runs = [run(class, 1, "x")];
            let mut o = outcome(&scenario, &target, &runs);
            o.remarks = vec!["loop stopped".into()];
            let result = decide(o);
            assert_eq!(result.verdict, TestVerdict::Inconclusive);
            assert!(result.note.contains(expected), "{}", result.note);
            assert!(result.note.ends_with("; loop stopped"));
            assert_eq!(result.reason, Some(reason));
        }
    }

    #[test]
    fn never_run_is_inconclusive_without_evidence() {
        let (scenario, target) = (scenario(), target());
        let result = decide(outcome(&scenario, &target, &[]));
        assert_eq!(result.verdict, TestVerdict::Inconclusive);
        assert!(result.evidence.is_none());
        assert_eq!(result.language, "go");
        assert!(result.note.contains("never run"));
        assert_eq!(result.reason, Some(UnverifiableReason::ToolError));
    }

    #[test]
    fn never_run_keeps_the_agents_explanation() {
        let (scenario, target) = (scenario(), target());
        let mut silent = outcome(&scenario, &target, &[]);
        silent.explanation = " run_test was cut off ".into();
        silent.remarks = vec!["loop stopped".into()];
        assert_eq!(decide(silent).note, "the test was never run; agent: run_test was cut off; loop stopped");
    }

    #[test]
    fn conclusive_verdicts_carry_no_reason() {
        let (scenario, target) = (scenario(), target());
        let runs = [run(RunClass::Passed, 0, "ok")];
        assert_eq!(decide(outcome(&scenario, &target, &runs)).reason, None);
    }

    #[test]
    fn proof_decides_whether_a_passing_run_counts() {
        let (scenario, target) = (scenario(), target());
        let runs = [run(RunClass::Passed, 0, "ok")];
        let inconclusive = Some(UnverifiableReason::TestProvesNothing);
        for (proof, verdict, reason) in [
            (None, TestVerdict::Passed, None),
            (Some(Proof::Proven), TestVerdict::Passed, None),
            (Some(Proof::NotCheckable), TestVerdict::Passed, None),
            (Some(Proof::Interrupted), TestVerdict::Passed, None),
            (Some(Proof::NothingCited), TestVerdict::Inconclusive, inconclusive),
            (Some(Proof::NeverReached), TestVerdict::Inconclusive, inconclusive),
            (Some(Proof::ResultUnchecked), TestVerdict::Inconclusive, inconclusive),
        ] {
            let mut checked = outcome(&scenario, &target, &runs);
            checked.proof = proof.clone();
            let result = decide(checked);
            assert_eq!(result.verdict, verdict, "{proof:?}: {}", result.note);
            assert_eq!(result.reason, reason, "{proof:?}");
            assert_eq!(proof_was_interrupted(&result), proof == Some(Proof::Interrupted), "{proof:?}");
        }
    }

    #[test]
    fn criterion_texts_match_keyed_and_bare_ids() {
        let requirements = Requirements {
            key: "SHOP-7".into(),
            title: "t".into(),
            url: None,
            criteria: vec![AcceptanceCriterion::new("AC-1", "one"), AcceptanceCriterion::new("AC-2", "two")],
        };
        let ids = ["SHOP-7/AC-2".to_string(), "AC-1".to_string(), "OTHER/AC-1".to_string()];
        assert_eq!(criterion_texts(Some(&requirements), &ids), ["two", "one"]);
        assert!(criterion_texts(None, &ids).is_empty());
    }

    #[test]
    fn shell_quoting() {
        assert_eq!(shell_quote("./calc"), "./calc");
        assert_eq!(shell_quote("^Test"), "'^Test'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }
}

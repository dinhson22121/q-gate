use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::eval::application::{EvalError, ImportCriterion, ImportableRun, MergeCandidate, MergeCandidates};
use crate::eval::domain::merge_import::{CriterionOutcome, RunFacts, latest_per_branch};
use crate::eval::infrastructure::history_source::{judged_findings, ticket_of};
use crate::feedback::application::FeedbackService;
use crate::history::application::{RunFilter, RunRepository};
use crate::history::domain::{ReportView, RequirementsView, RunStatus, StoredRun, Trigger};
use crate::review::application::{CriterionStatus, TestVerdict};

pub struct HistoryMergeCandidates {
    runs: Arc<dyn RunRepository>,
    feedback: Arc<FeedbackService>,
}

impl HistoryMergeCandidates {
    pub fn new(runs: Arc<dyn RunRepository>, feedback: Arc<FeedbackService>) -> Self {
        Self { runs, feedback }
    }

    fn candidate_of(&self, branch: String, run: &StoredRun) -> Result<Option<MergeCandidate>, EvalError> {
        let (Some(report), Some(commit), Some(base_commit)) =
            (run.report.as_ref(), run.commit.as_ref(), run.base_commit.as_ref())
        else {
            return Ok(None);
        };
        let findings = judged_findings(&self.feedback, &run.repo_path, report)?;
        let run_view = ImportableRun {
            run_id: run.id,
            repo_name: run.repo_name.clone(),
            repo_path: PathBuf::from(&run.repo_path),
            commit: commit.clone(),
            ticket: report.requirements.as_ref().map(ticket_of),
            criteria: report.requirements.as_ref().map(criteria_of).unwrap_or_default(),
            findings,
        };
        Ok(Some(MergeCandidate { branch, base_commit: base_commit.clone(), facts: facts_of(report), run: run_view }))
    }
}

fn pushed_branch(run: &StoredRun) -> Option<String> {
    let branch = run.branch.as_deref().filter(|branch| !branch.is_empty())?;
    (run.trigger == Trigger::Push).then(|| branch.to_string())
}

impl MergeCandidates for HistoryMergeCandidates {
    fn candidates(&self, repo_path: &Path, limit: u32) -> Result<Vec<MergeCandidate>, EvalError> {
        let filter = RunFilter { repo: Some(repo_path.to_string_lossy().into_owned()), status: None, limit, offset: 0 };
        let runs = self.runs.list(&filter).map_err(|e| EvalError::Storage(e.to_string()))?;
        let pushed = runs.into_iter().filter_map(|run| pushed_branch(&run).map(|branch| (branch, run.id, run)));
        let mut candidates = Vec::new();
        for (branch, _, run) in latest_per_branch(pushed.collect()) {
            if run.status != RunStatus::Passed {
                continue;
            }
            if let Some(candidate) = self.candidate_of(branch, &run)? {
                candidates.push(candidate);
            }
        }
        Ok(candidates)
    }
}

fn criterion_met(requirements: &RequirementsView, criterion_id: &str) -> bool {
    requirements
        .assessments
        .iter()
        .any(|assessment| assessment.criterion_id == criterion_id && assessment.status == CriterionStatus::Met)
}

fn criteria_of(requirements: &RequirementsView) -> Vec<ImportCriterion> {
    requirements
        .requirements
        .criteria
        .iter()
        .map(|criterion| ImportCriterion {
            text: criterion.text.clone(),
            expect_met: criterion_met(requirements, &criterion.id),
        })
        .collect()
}

fn facts_of(report: &ReportView) -> RunFacts {
    let criteria = report
        .requirements
        .as_ref()
        .map(|requirements| {
            requirements
                .requirements
                .criteria
                .iter()
                .map(|criterion| {
                    let outcome = if criterion_met(requirements, &criterion.id) {
                        CriterionOutcome::Met
                    } else {
                        CriterionOutcome::NotMet
                    };
                    (criterion.id.clone(), outcome)
                })
                .collect()
        })
        .unwrap_or_default();
    let tests = report
        .agents
        .as_ref()
        .map(|agents| {
            agents.tests.iter().map(|test| (test.scenario_id.clone(), test.verdict == TestVerdict::Passed)).collect()
        })
        .unwrap_or_default();
    RunFacts { gate_passed: report.gate.passed, incomplete: report.gate.incomplete, criteria, tests }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::infrastructure::history_source::facts_of as facts_of_finding;
    use crate::feedback::application::{Scope, Verdict};
    use crate::feedback::infrastructure::SqliteFeedbackStore;
    use crate::history::application::RecordRun;
    use crate::history::domain::fixtures::{at, live_run};
    use crate::history::infrastructure::SqliteRunRepository;

    struct Fixture {
        _dir: tempfile::TempDir,
        runs: Arc<dyn RunRepository>,
        feedback: Arc<FeedbackService>,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.db");
        let runs: Arc<dyn RunRepository> = Arc::new(SqliteRunRepository::open(&path).unwrap());
        let store = Arc::new(SqliteFeedbackStore::open(&path).unwrap());
        Fixture { runs, feedback: Arc::new(FeedbackService::new(store)), _dir: dir }
    }

    impl Fixture {
        fn candidates(&self, repo: &str) -> Vec<MergeCandidate> {
            HistoryMergeCandidates::new(self.runs.clone(), self.feedback.clone())
                .candidates(Path::new(&format!("/src/{repo}")), 10)
                .unwrap()
        }

        fn record(&self, run: &crate::history::domain::ReviewRun) -> i64 {
            RecordRun::new(self.runs.clone()).execute(run).unwrap()
        }
    }

    fn passed_push_run(repo: &str, day: u32) -> crate::history::domain::ReviewRun {
        let mut run = live_run(repo, at(day, 1));
        run.trigger = Trigger::Push;
        run.status = RunStatus::Passed;
        run.base_commit = Some("0123456789abcdef".into());
        let report = run.report.as_mut().unwrap();
        report.gate.passed = true;
        report.requirements.as_mut().unwrap().assessments[0].status = CriterionStatus::Met;
        run
    }

    #[test]
    fn a_passed_push_run_with_a_branch_is_a_candidate_with_its_facts() {
        let fixture = fixture();
        let run_id = fixture.record(&passed_push_run("shop", 1));

        let candidates = fixture.candidates("shop");

        assert_eq!(candidates.len(), 1);
        let candidate = &candidates[0];
        assert_eq!(candidate.branch, "feature/x");
        assert_eq!(
            candidate.facts,
            RunFacts {
                gate_passed: true,
                incomplete: false,
                criteria: vec![("AC1".into(), CriterionOutcome::Met)],
                tests: vec![],
            }
        );
        assert_eq!(candidate.run.run_id, run_id);
        assert_eq!(candidate.run.commit, "abcdef0123456789");
        assert_eq!(candidate.run.repo_path, PathBuf::from("/src/shop"));
        assert_eq!(candidate.run.ticket.as_ref().map(|t| t.key.as_str()), Some("QG-7"));
        assert_eq!(candidate.run.criteria, [ImportCriterion { text: "Users can log in".into(), expect_met: true }]);
    }

    #[test]
    fn a_criterion_the_run_did_not_meet_is_not_expected_met() {
        let fixture = fixture();
        let mut run = passed_push_run("shop", 1);
        run.report.as_mut().unwrap().requirements.as_mut().unwrap().assessments[0].status = CriterionStatus::NotMet;
        fixture.record(&run);

        let candidate = &fixture.candidates("shop")[0];

        assert_eq!(candidate.facts.criteria, [("AC1".into(), CriterionOutcome::NotMet)]);
        assert!(!candidate.run.criteria[0].expect_met);
    }

    #[test]
    fn test_verdicts_become_passed_flags_per_scenario() {
        let fixture = fixture();
        let mut run = passed_push_run("shop", 1);
        let report = run.report.as_mut().unwrap();
        report.agents = Some(crate::review::application::AgentReport {
            tests: vec![
                crate::review::application::TestResult {
                    scenario_id: "S1".into(),
                    language: "go".into(),
                    verdict: TestVerdict::Passed,
                    evidence: None,
                    note: String::new(),
                    reason: None,
                },
                crate::review::application::TestResult {
                    scenario_id: "S2".into(),
                    language: "go".into(),
                    verdict: TestVerdict::FailedAssertion,
                    evidence: None,
                    note: String::new(),
                    reason: None,
                },
            ],
            ..Default::default()
        });
        fixture.record(&run);

        let candidate = &fixture.candidates("shop")[0];

        assert_eq!(candidate.facts.tests, [("S1".into(), true), ("S2".into(), false)]);
    }

    #[test]
    fn manual_runs_runs_without_a_branch_failed_runs_and_other_repos_are_excluded() {
        let fixture = fixture();
        let mut manual = passed_push_run("shop", 1);
        manual.trigger = Trigger::Manual;
        manual.branch = Some("feature/manual".into());
        let mut no_branch = passed_push_run("shop", 2);
        no_branch.branch = None;
        let mut failed = live_run("shop", at(3, 1));
        failed.trigger = Trigger::Push;
        failed.branch = Some("feature/failed".into());
        let mut no_base = passed_push_run("shop", 4);
        no_base.branch = Some("feature/legacy".into());
        no_base.base_commit = None;
        fixture.record(&manual);
        fixture.record(&no_branch);
        fixture.record(&failed);
        fixture.record(&no_base);
        fixture.record(&passed_push_run("other", 5));
        let kept = fixture.record(&passed_push_run("shop", 6));

        let candidates = fixture.candidates("shop");

        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].run.run_id, kept);
        assert_eq!(candidates[0].base_commit, "0123456789abcdef");
    }

    #[test]
    fn a_newer_failed_scan_of_a_branch_hides_its_older_passing_scan() {
        let fixture = fixture();
        fixture.record(&passed_push_run("shop", 1));
        let mut failed = passed_push_run("shop", 2);
        failed.status = RunStatus::Failed;
        failed.report.as_mut().unwrap().gate.passed = false;
        fixture.record(&failed);

        let candidates = fixture.candidates("shop");

        assert!(candidates.is_empty());
    }

    #[test]
    fn a_newer_errored_scan_of_a_branch_hides_its_older_passing_scan() {
        let fixture = fixture();
        fixture.record(&passed_push_run("shop", 1));
        let mut errored = passed_push_run("shop", 2);
        errored.status = RunStatus::Error;
        errored.report = None;
        errored.error = Some("usage limit".into());
        fixture.record(&errored);

        let candidates = fixture.candidates("shop");

        assert!(candidates.is_empty());
    }

    #[test]
    fn a_dismissed_finding_is_carried_as_a_dismissed_judgment() {
        let fixture = fixture();
        let run = passed_push_run("shop", 1);
        let stored_id = fixture.record(&run);
        let stored_finding = fixture.runs.get(stored_id).unwrap().unwrap().report.unwrap().findings.remove(0);
        fixture
            .feedback
            .record("/src/shop", &facts_of_finding(&stored_finding), Verdict::Dismissed, Scope::Repo)
            .unwrap();

        let candidate = &fixture.candidates("shop")[0];

        assert_eq!(candidate.run.findings[0].judgment, Some(crate::eval::application::FindingJudgment::Dismissed));
    }
}

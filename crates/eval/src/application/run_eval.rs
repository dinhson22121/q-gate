use std::sync::Arc;
use std::time::Instant;

use super::ports::{
    CaseRepository, CaseWorkspace, Clock, CommitWorkspace, EvalError, EvalStore, LoadedCase, LocalCaseFilter,
    LocalCaseStore, MaterializedRepo, ReviewJob, ReviewRunner, UnfinishedRuns,
};
use crate::domain::case::{GoldenCase, criterion_id};
use crate::domain::local_case::{LocalCase, LocalCaseStatus};
use crate::domain::run::{EvalRun, SkippedCase};
use crate::domain::scoring::{CaseScore, CaseSource, CriterionVerdict, ObservedFinding, RunMeasure, score_case};
use crate::domain::test_outcome::TestsOutcome;
use crate::domain::unfinished::{RunSetup, UnfinishedRun};
use qgate_history::application::RunProvenance;
use qgate_review::application::{CriterionStatus, ReviewReport, TicketContext};

pub const MAX_RUNS: u32 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalOptions {
    pub only: Vec<String>,
    pub runs: u32,
    pub with_tests: bool,
    pub custom_cases: bool,
    pub repo_path: Option<String>,
    pub settings_hash: String,
    pub resume: bool,
}

impl EvalOptions {
    fn setup(&self, provenance: RunProvenance) -> RunSetup {
        RunSetup {
            provenance,
            settings_hash: self.settings_hash.clone(),
            runs_per_case: self.runs,
            with_tests: self.with_tests,
            custom_cases: self.custom_cases,
            only: self.only.clone(),
        }
    }
}

impl Default for EvalOptions {
    fn default() -> Self {
        Self {
            only: Vec::new(),
            runs: 1,
            with_tests: false,
            custom_cases: false,
            repo_path: None,
            settings_hash: String::new(),
            resume: false,
        }
    }
}

pub trait EvalProgress: Send + Sync {
    fn scored(&self, score: &CaseScore, done: usize, total: usize);
}

pub struct NoEvalProgress;

impl EvalProgress for NoEvalProgress {
    fn scored(&self, _score: &CaseScore, _done: usize, _total: usize) {}
}

pub struct LocalCaseSource {
    pub store: Arc<dyn LocalCaseStore>,
    pub workspace: Arc<dyn CommitWorkspace>,
}

pub struct RunEval {
    cases: Arc<dyn CaseRepository>,
    workspace: Arc<dyn CaseWorkspace>,
    runner: Arc<dyn ReviewRunner>,
    store: Arc<dyn EvalStore>,
    unfinished: Arc<dyn UnfinishedRuns>,
    clock: Clock,
    local: LocalCaseSource,
}

enum Selected {
    Shipped(LoadedCase),
    Local(LocalCase),
}

impl Selected {
    fn id(&self) -> &str {
        match self {
            Self::Shipped(loaded) => &loaded.case.id,
            Self::Local(local) => &local.id,
        }
    }

    fn case(&self) -> &GoldenCase {
        match self {
            Self::Shipped(loaded) => &loaded.case,
            Self::Local(local) => &local.case,
        }
    }

    fn content_hash(&self) -> String {
        match self {
            Self::Shipped(loaded) => loaded.content_hash.clone(),
            Self::Local(local) => local.content_hash(),
        }
    }

    fn source(&self) -> CaseSource {
        match self {
            Self::Shipped(_) => CaseSource::Shipped,
            Self::Local(_) => CaseSource::Local,
        }
    }
}

#[derive(Default)]
struct Selection {
    selected: Vec<Selected>,
    skipped: Vec<SkippedCase>,
}

impl RunEval {
    pub fn new(
        cases: Arc<dyn CaseRepository>,
        workspace: Arc<dyn CaseWorkspace>,
        runner: Arc<dyn ReviewRunner>,
        store: Arc<dyn EvalStore>,
        unfinished: Arc<dyn UnfinishedRuns>,
        clock: Clock,
        local: LocalCaseSource,
    ) -> Self {
        Self { cases, workspace, runner, store, unfinished, clock, local }
    }

    /// Number of stored results that `resume` can build on for exactly this setup.
    pub fn resumable(&self, options: &EvalOptions, provenance: &RunProvenance) -> Result<usize, EvalError> {
        let found = self.unfinished.find_unfinished(&options.setup(provenance.clone()))?;
        Ok(found.map_or(0, |run| run.results.len()))
    }

    fn open_run(&self, setup: &RunSetup, resume: bool) -> Result<UnfinishedRun, EvalError> {
        if !resume {
            return Ok(UnfinishedRun { id: self.unfinished.begin(setup, (self.clock)())?, results: Vec::new() });
        }
        self.unfinished.find_unfinished(setup)?.ok_or_else(|| {
            EvalError::NotFound(
                "no unfinished eval run to resume with this model, CLI version, prompts, settings and options".into(),
            )
        })
    }

    pub async fn execute(
        &self,
        options: &EvalOptions,
        provenance: RunProvenance,
        progress: &dyn EvalProgress,
    ) -> Result<EvalRun, EvalError> {
        if !(1..=MAX_RUNS).contains(&options.runs) {
            return Err(EvalError::InvalidInput(format!("runs must be between 1 and {MAX_RUNS}")));
        }
        let include_local = !options.custom_cases || options.repo_path.is_some();
        let Selection { selected, mut skipped } =
            self.select(&options.only, include_local, options.repo_path.as_deref())?;
        let total = selected.len() * options.runs as usize;
        let setup = options.setup(provenance);
        let unfinished = self.open_run(&setup, options.resume)?;
        let mut results = Vec::with_capacity(total);
        for chosen in &selected {
            let content_hash = chosen.content_hash();
            let stored: Vec<Option<&CaseScore>> = (0..options.runs)
                .map(|repetition| unfinished.finished(chosen.id(), &content_hash, repetition))
                .collect();
            if stored.iter().all(Option::is_some) {
                results.extend(stored.into_iter().flatten().cloned());
                continue;
            }
            let repo = match self.materialize(chosen).await {
                Ok(repo) => repo,
                Err(EvalError::CommitUnavailable(reason)) => {
                    skipped.push(SkippedCase { case_id: chosen.id().to_string(), reason });
                    continue;
                }
                Err(error) => return Err(error),
            };
            for (repetition, stored) in (0..options.runs).zip(stored) {
                if let Some(score) = stored {
                    results.push(score.clone());
                    continue;
                }
                let job = review_job(chosen.case(), &repo, options.with_tests);
                let started = Instant::now();
                let report = self.runner.run(&job).await.map_err(|e| EvalError::Review {
                    case_id: chosen.id().to_string(),
                    repetition,
                    message: e.to_string(),
                })?;
                let measure = RunMeasure {
                    repetition,
                    duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    cost_usd: report.estimated_cost_usd.unwrap_or(0.0),
                };
                let score = score_report(chosen, &report, measure, options.with_tests);
                self.unfinished.record(unfinished.id, &score)?;
                progress.scored(&score, results.len() + 1, total);
                results.push(score);
            }
        }
        let partial = options.custom_cases || options.repo_path.is_some() || !options.only.is_empty();
        let mut run = EvalRun::new((self.clock)(), setup.provenance.clone(), options.runs, options.with_tests, results)
            .with_partial(partial)
            .with_skipped(skipped);
        run.id = self.store.save(&run)?;
        self.unfinished.finish(unfinished.id, &setup)?;
        Ok(run)
    }

    async fn materialize(&self, chosen: &Selected) -> Result<MaterializedRepo, EvalError> {
        match chosen {
            Selected::Shipped(loaded) => self.workspace.materialize(loaded).await,
            Selected::Local(local) => self.local.workspace.materialize(local).await,
        }
    }

    fn select(&self, only: &[String], include_local: bool, repo_path: Option<&str>) -> Result<Selection, EvalError> {
        let shipped = self.cases.ids()?;
        let local = if include_local {
            let mut cases =
                self.local.store.list(&LocalCaseFilter { repo_name: None, status: Some(LocalCaseStatus::Active) })?;
            if let Some(target) = repo_path {
                cases.retain(|case| case.repo_path == target);
            }
            cases
        } else {
            Vec::new()
        };
        let available: Vec<&str> =
            shipped.iter().map(String::as_str).chain(local.iter().map(|case| case.id.as_str())).collect();
        if let Some(missing) = only.iter().find(|id| !available.contains(&id.as_str())) {
            return Err(EvalError::NotFound(format!("no case '{missing}' (available: {})", available.join(", "))));
        }
        let wanted = |id: &str| only.is_empty() || only.iter().any(|o| o == id);
        if !available.iter().any(|id| wanted(id)) {
            return Err(EvalError::NotFound(
                "there are no test cases to run yet; learn from a repository first".into(),
            ));
        }
        let mut selection = Selection::default();
        for id in shipped.iter().filter(|id| wanted(id)) {
            selection.selected.push(Selected::Shipped(self.cases.load(id)?));
        }
        for case in local.into_iter().filter(|case| wanted(&case.id)) {
            if shipped.contains(&case.id) {
                let reason = format!("local case id '{}' clashes with a shipped case", case.id);
                selection.skipped.push(SkippedCase { case_id: case.id, reason });
            } else {
                selection.selected.push(Selected::Local(case));
            }
        }
        Ok(selection)
    }
}

fn review_job(case: &GoldenCase, repo: &MaterializedRepo, with_tests: bool) -> ReviewJob {
    let ticket = case.ticket.as_ref().map(|ticket| TicketContext {
        keys: vec![ticket.key.clone()],
        description: ticket.description.clone(),
        ..TicketContext::default()
    });
    ReviewJob {
        repo: repo.root.clone(),
        base: repo.base.clone(),
        head: repo.head.clone(),
        requirements: case.requirements(),
        ticket,
        rule: case.rule.clone(),
        with_tests,
    }
}

fn score_report(chosen: &Selected, report: &ReviewReport, measure: RunMeasure, with_tests: bool) -> CaseScore {
    let case = chosen.case();
    let findings: Vec<ObservedFinding> = report
        .findings
        .iter()
        .map(|f| ObservedFinding {
            file: f.file.clone(),
            line: f.line,
            category: f.category,
            severity: f.severity,
            title: f.title.clone(),
            explanation: f.explanation.clone(),
        })
        .collect();
    let statuses: Vec<Option<CriterionStatus>> = match (&case.ticket, &report.requirements) {
        (Some(ticket), Some(requirements)) => (0..case.criteria.len())
            .map(|index| {
                let id = criterion_id(&ticket.key, index);
                requirements.assessments.iter().find(|a| a.criterion_id == id).map(|a| a.status)
            })
            .collect(),
        _ => Vec::new(),
    };
    let mut score = CaseScore {
        content_hash: chosen.content_hash(),
        source: chosen.source(),
        tests: with_tests.then(|| TestsOutcome::from_report(report.agents.as_ref())),
        ..score_case(case, &findings, &statuses, measure)
    };
    explain_wrong_criteria(case, report, &mut score);
    score
}

fn explain_wrong_criteria(case: &GoldenCase, report: &ReviewReport, score: &mut CaseScore) {
    let (Some(ticket), Some(requirements)) = (&case.ticket, &report.requirements) else { return };
    for outcome in score.criteria.iter_mut().filter(|c| c.verdict != CriterionVerdict::Correct) {
        let id = criterion_id(&ticket.key, outcome.index);
        if let Some(assessment) = requirements.assessments.iter().find(|a| a.criterion_id == id) {
            outcome.explanation.clone_from(&assessment.explanation);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::test_support::{
        FakeCases, FakeCommits, FakeWorkspace, MemoryLocalCases, MemoryStore, MemoryUnfinished, ScriptedRunner,
        fixed_clock, provenance, report_with,
    };
    use crate::domain::local_case::{LocalCaseInput, LocalCaseOrigin};
    use qgate_review::application::{Category, Severity};

    const SECURITY_AT_12: &str =
        "id = \"a-case\"\nlanguage = \"go\"\n[[expected]]\nfile = \"a.go\"\nline = 12\ncategory = \"security\"\n";

    struct Fixture {
        cases: Arc<FakeCases>,
        workspace: Arc<FakeWorkspace>,
        runner: Arc<ScriptedRunner>,
        store: Arc<MemoryStore>,
        unfinished: Arc<MemoryUnfinished>,
        local: Arc<MemoryLocalCases>,
        commits: Arc<FakeCommits>,
    }

    impl Fixture {
        fn new(cases: &[(&str, &str)], reports: Vec<Result<ReviewReport, EvalError>>) -> Self {
            Self {
                cases: Arc::new(FakeCases::new(cases)),
                workspace: Arc::new(FakeWorkspace::default()),
                runner: Arc::new(ScriptedRunner::new(reports)),
                store: Arc::new(MemoryStore::default()),
                unfinished: Arc::new(MemoryUnfinished::default()),
                local: Arc::new(MemoryLocalCases::default()),
                commits: Arc::new(FakeCommits::default()),
            }
        }

        fn with_local(mut self, local: Vec<LocalCase>, missing_commits: &[&str]) -> Self {
            self.local = Arc::new(MemoryLocalCases::with(local));
            self.commits = Arc::new(FakeCommits::missing(missing_commits));
            self
        }

        fn use_case(&self) -> RunEval {
            RunEval::new(
                self.cases.clone(),
                self.workspace.clone(),
                self.runner.clone(),
                self.store.clone(),
                self.unfinished.clone(),
                fixed_clock(),
                LocalCaseSource { store: self.local.clone(), workspace: self.commits.clone() },
            )
        }
    }

    const LOCAL_HEAD: &str = "2222222222222222222222222222222222222222";
    const GONE_HEAD: &str = "3333333333333333333333333333333333333333";

    fn local_case(id: &str, head: &str, line: u32) -> LocalCase {
        let text = format!(
            "id = \"{id}\"\nlanguage = \"go\"\n[[expected]]\nfile = \"a.go\"\nline = {line}\ncategory = \"security\"\n"
        );
        LocalCase::new(
            LocalCaseInput {
                repo_name: "shop".into(),
                repo_path: "/repos/shop".into(),
                base_commit: "1111111111111111111111111111111111111111".into(),
                head_commit: head.into(),
                origin: LocalCaseOrigin::Generated,
                case: crate::domain::case::parse_case(&text).unwrap(),
            },
            fixed_clock()(),
        )
        .unwrap()
    }

    fn catching() -> ReviewReport {
        report_with(&[("a.go", 12, Category::Security, Severity::Major)], &[], 0.4)
    }

    #[tokio::test]
    async fn scores_every_case_repetition_and_stores_the_run() {
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Ok(catching()), Ok(report_with(&[], &[], 0.1))]);
        let options = EvalOptions { runs: 2, ..EvalOptions::default() };

        let run = fixture.use_case().execute(&options, provenance(), &NoEvalProgress).await.unwrap();

        assert_eq!(run.id, 1);
        assert_eq!(run.results.len(), 2);
        assert!(run.results[0].expected[0].caught && !run.results[1].expected[0].caught);
        assert_eq!(run.metrics.recall.mean, Some(0.5));
        assert!((run.metrics.cost_usd - 0.5).abs() < 1e-9);
        assert_eq!(fixture.store.get(1).unwrap().unwrap(), run);
        assert_eq!(fixture.workspace.materialized(), 1, "one workspace per case, shared by its repetitions");
    }

    #[tokio::test]
    async fn with_tests_records_the_test_agent_outcome_per_result() {
        let mut ran = catching();
        ran.agents = Some(qgate_review::application::AgentReport {
            tests: vec![qgate_review::application::TestResult {
                scenario_id: "S1".into(),
                language: "go".into(),
                verdict: qgate_review::application::TestVerdict::Passed,
                evidence: None,
                note: String::new(),
                reason: None,
            }],
            cost_usd: Some(0.2),
            ..qgate_review::application::AgentReport::default()
        });
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Ok(ran), Ok(catching())]);
        let options = EvalOptions { with_tests: true, runs: 2, ..EvalOptions::default() };

        let run = fixture.use_case().execute(&options, provenance(), &NoEvalProgress).await.unwrap();

        let first = run.results[0].tests.as_ref().unwrap();
        assert!(first.ran && first.passed == 1 && (first.cost_usd - 0.2).abs() < 1e-9);
        let second = run.results[1].tests.as_ref().unwrap();
        assert!(!second.ran && second.notes == ["no agent report was produced"]);
    }

    #[tokio::test]
    async fn without_tests_no_outcome_is_recorded() {
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Ok(catching())]);

        let run = fixture.use_case().execute(&EvalOptions::default(), provenance(), &NoEvalProgress).await.unwrap();

        assert!(run.results[0].tests.is_none());
    }

    #[tokio::test]
    async fn the_review_job_carries_range_requirements_and_flags() {
        let toml = format!(
            "{SECURITY_AT_12}[ticket]\nkey = \"KAN-1\"\ntitle = \"T\"\ndescription = \"D\"\n[[ac]]\ntext = \"works\"\nexpect = \"met\"\n"
        );
        let fixture = Fixture::new(&[("a-case", toml.as_str())], vec![Ok(catching())]);
        let options = EvalOptions { with_tests: true, ..EvalOptions::default() };

        fixture.use_case().execute(&options, provenance(), &NoEvalProgress).await.unwrap();

        let job = fixture.runner.jobs().remove(0);
        assert!(job.with_tests);
        assert_eq!((job.base.as_str(), job.head.as_str()), ("base-sha", "head-sha"));
        assert_eq!(job.requirements.unwrap().criteria[0].id, "KAN-1/AC-1");
        assert_eq!(job.ticket.unwrap().description, "D");
    }

    #[tokio::test]
    async fn criteria_statuses_come_from_the_requirements_report() {
        let toml = "id = \"a-case\"\nlanguage = \"go\"\n[ticket]\nkey = \"KAN-1\"\n[[ac]]\ntext = \"one\"\nexpect = \"met\"\n[[ac]]\ntext = \"two\"\nexpect = \"not_met\"\n";
        let report = report_with(&[], &[("KAN-1/AC-1", CriterionStatus::Met)], 0.0);
        let fixture = Fixture::new(&[("a-case", toml)], vec![Ok(report)]);

        let run = fixture.use_case().execute(&EvalOptions::default(), provenance(), &NoEvalProgress).await.unwrap();

        let verdicts: Vec<_> = run.results[0].criteria.iter().map(|c| c.verdict).collect();
        use crate::domain::scoring::CriterionVerdict::{Correct, Unclear};
        assert_eq!(verdicts, [Correct, Unclear], "a missing assessment is unclear, never silently correct");
    }

    #[tokio::test]
    async fn only_filters_cases_and_unknown_ids_are_reported() {
        let b = SECURITY_AT_12.replace("a-case", "b-case");
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12), ("b-case", b.as_str())], vec![Ok(catching())]);
        let only = |ids: &[&str]| EvalOptions {
            only: ids.iter().map(ToString::to_string).collect(),
            ..EvalOptions::default()
        };

        let run = fixture.use_case().execute(&only(&["b-case"]), provenance(), &NoEvalProgress).await.unwrap();
        let error = fixture.use_case().execute(&only(&["zzz"]), provenance(), &NoEvalProgress).await.unwrap_err();

        assert_eq!(run.results[0].case_id, "b-case");
        assert!(matches!(&error, EvalError::NotFound(m) if m.contains("zzz") && m.contains("a-case")));
    }

    #[tokio::test]
    async fn a_run_is_partial_when_filtered_or_on_custom_cases_and_full_otherwise() {
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Ok(catching()), Ok(catching()), Ok(catching())]);
        let fixture = &fixture;
        let execute = |options: EvalOptions| async move {
            fixture.use_case().execute(&options, provenance(), &NoEvalProgress).await.unwrap().partial
        };

        let full = execute(EvalOptions::default()).await;
        let only = execute(EvalOptions { only: vec!["a-case".into()], ..EvalOptions::default() }).await;
        let custom = execute(EvalOptions { custom_cases: true, ..EvalOptions::default() }).await;

        assert_eq!((full, only, custom), (false, true, true));
    }

    #[tokio::test]
    async fn invalid_runs_and_empty_case_sets_are_rejected() {
        let fixture = Fixture::new(&[], vec![]);
        let use_case = fixture.use_case();

        for runs in [0, MAX_RUNS + 1] {
            let options = EvalOptions { runs, ..EvalOptions::default() };
            let error = use_case.execute(&options, provenance(), &NoEvalProgress).await.unwrap_err();
            assert!(matches!(error, EvalError::InvalidInput(_)), "{runs}");
        }
        let error = use_case.execute(&EvalOptions::default(), provenance(), &NoEvalProgress).await.unwrap_err();
        assert!(matches!(error, EvalError::NotFound(_)));
    }

    #[tokio::test]
    async fn active_local_cases_run_next_to_shipped_ones_and_record_their_source() {
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Ok(catching()), Ok(catching())])
            .with_local(vec![local_case("mine", LOCAL_HEAD, 12)], &[]);

        let run = fixture.use_case().execute(&EvalOptions::default(), provenance(), &NoEvalProgress).await.unwrap();

        let sources: Vec<(&str, CaseSource)> = run.results.iter().map(|r| (r.case_id.as_str(), r.source)).collect();
        assert_eq!(sources, [("a-case", CaseSource::Shipped), ("mine", CaseSource::Local)]);
        assert_eq!(run.results[1].content_hash, local_case("mine", LOCAL_HEAD, 12).content_hash());
        assert!(run.results[1].expected[0].caught);
        assert!(run.skipped.is_empty());
    }

    #[tokio::test]
    async fn a_local_case_whose_commit_is_gone_is_skipped_with_a_reason_and_not_scored() {
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Ok(catching())])
            .with_local(vec![local_case("gone", GONE_HEAD, 12)], &[GONE_HEAD]);

        let run = fixture.use_case().execute(&EvalOptions::default(), provenance(), &NoEvalProgress).await.unwrap();

        assert_eq!(run.results.len(), 1);
        assert_eq!(run.metrics.case_count, 1);
        assert_eq!(
            run.skipped,
            [SkippedCase {
                case_id: "gone".into(),
                reason: "commit 3333333333333333333333333333333333333333 is gone".into()
            }]
        );
    }

    #[tokio::test]
    async fn only_inactive_local_cases_are_ignored() {
        let mut draft = local_case("draft", LOCAL_HEAD, 12);
        draft.status = LocalCaseStatus::Draft;
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Ok(catching())]).with_local(vec![draft], &[]);

        let run = fixture.use_case().execute(&EvalOptions::default(), provenance(), &NoEvalProgress).await.unwrap();

        assert_eq!(run.results.iter().map(|r| r.case_id.as_str()).collect::<Vec<_>>(), ["a-case"]);
    }

    #[tokio::test]
    async fn a_local_case_that_reuses_a_shipped_id_is_skipped_not_run() {
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Ok(catching())])
            .with_local(vec![local_case("a-case", LOCAL_HEAD, 12)], &[]);

        let run = fixture.use_case().execute(&EvalOptions::default(), provenance(), &NoEvalProgress).await.unwrap();

        assert_eq!(run.results.len(), 1);
        assert_eq!(run.results[0].source, CaseSource::Shipped);
        assert!(run.skipped[0].reason.contains("clashes"));
    }

    #[tokio::test]
    async fn custom_case_folders_run_without_local_cases() {
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Ok(catching())])
            .with_local(vec![local_case("mine", LOCAL_HEAD, 12)], &[]);
        let options = EvalOptions { custom_cases: true, ..EvalOptions::default() };
        let only_mine = EvalOptions { only: vec!["mine".into()], custom_cases: true, ..EvalOptions::default() };

        let run = fixture.use_case().execute(&options, provenance(), &NoEvalProgress).await.unwrap();
        let error = fixture.use_case().execute(&only_mine, provenance(), &NoEvalProgress).await.unwrap_err();

        assert_eq!(run.results.iter().map(|r| r.case_id.as_str()).collect::<Vec<_>>(), ["a-case"]);
        assert!(matches!(error, EvalError::NotFound(_)));
    }

    #[tokio::test]
    async fn a_repository_run_leaves_out_local_cases_of_other_repositories() {
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Ok(catching())])
            .with_local(vec![local_case("mine", LOCAL_HEAD, 12)], &[]);
        let options =
            EvalOptions { custom_cases: true, repo_path: Some("/repos/other".into()), ..EvalOptions::default() };

        let run = fixture.use_case().execute(&options, provenance(), &NoEvalProgress).await.unwrap();

        assert_eq!(run.results.iter().map(|r| r.case_id.as_str()).collect::<Vec<_>>(), ["a-case"]);
    }

    #[tokio::test]
    async fn a_repository_run_includes_the_local_cases_of_that_repository() {
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Ok(catching()), Ok(catching())])
            .with_local(vec![local_case("mine", LOCAL_HEAD, 12)], &[]);
        let options =
            EvalOptions { custom_cases: true, repo_path: Some("/repos/shop".into()), ..EvalOptions::default() };

        let run = fixture.use_case().execute(&options, provenance(), &NoEvalProgress).await.unwrap();

        assert_eq!(run.results.iter().map(|r| r.case_id.as_str()).collect::<Vec<_>>(), ["a-case", "mine"]);
        assert!(run.partial);
    }

    #[tokio::test]
    async fn only_selects_local_cases_by_id_and_unknown_ids_list_them() {
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Ok(catching())])
            .with_local(vec![local_case("mine", LOCAL_HEAD, 12)], &[]);
        let only = |ids: &[&str]| EvalOptions {
            only: ids.iter().map(ToString::to_string).collect(),
            ..EvalOptions::default()
        };

        let run = fixture.use_case().execute(&only(&["mine"]), provenance(), &NoEvalProgress).await.unwrap();
        let error = fixture.use_case().execute(&only(&["zzz"]), provenance(), &NoEvalProgress).await.unwrap_err();

        assert_eq!(run.results[0].case_id, "mine");
        assert!(matches!(&error, EvalError::NotFound(m) if m.contains("mine") && m.contains("a-case")));
    }

    #[tokio::test]
    async fn a_failed_review_aborts_without_storing_a_finished_run() {
        let failure = EvalError::Storage("boom".into());
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Err(failure)]);

        let error =
            fixture.use_case().execute(&EvalOptions::default(), provenance(), &NoEvalProgress).await.unwrap_err();

        assert!(matches!(&error, EvalError::Review { case_id, repetition: 0, .. } if case_id == "a-case"));
        assert!(fixture.store.latest().unwrap().is_none());
    }

    fn boom() -> EvalError {
        EvalError::Storage("boom".into())
    }

    fn resume(runs: u32) -> EvalOptions {
        EvalOptions { runs, resume: true, ..EvalOptions::default() }
    }

    #[tokio::test]
    async fn a_stopped_run_resumes_without_repeating_finished_results() {
        let b = SECURITY_AT_12.replace("a-case", "b-case");
        let replies = vec![Ok(catching()), Ok(catching()), Ok(catching()), Err(boom()), Ok(catching())];
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12), ("b-case", b.as_str())], replies);
        let use_case = fixture.use_case();
        let first = EvalOptions { runs: 2, ..EvalOptions::default() };
        use_case.execute(&first, provenance(), &NoEvalProgress).await.unwrap_err();
        assert_eq!(use_case.resumable(&first, &provenance()).unwrap(), 3);
        assert!(fixture.store.latest().unwrap().is_none(), "an unfinished run is not a finished one");

        let run = use_case.execute(&resume(2), provenance(), &NoEvalProgress).await.unwrap();

        let order: Vec<(&str, u32)> = run.results.iter().map(|r| (r.case_id.as_str(), r.repetition)).collect();
        assert_eq!(order, [("a-case", 0), ("a-case", 1), ("b-case", 0), ("b-case", 1)]);
        assert_eq!(fixture.runner.jobs().len(), 5, "three finished, one failed, one resumed");
        assert_eq!(fixture.workspace.materialized(), 3, "a finished case is not checked out again");
        assert!(!run.partial);
        assert_eq!(fixture.unfinished.count(), 0);
    }

    #[tokio::test]
    async fn resuming_needs_an_unfinished_run_with_the_same_setup() {
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Ok(catching()), Err(boom())]);
        let use_case = fixture.use_case();
        let first = EvalOptions { runs: 2, ..EvalOptions::default() };
        use_case.execute(&first, provenance(), &NoEvalProgress).await.unwrap_err();
        let other_model = RunProvenance { model: "other".into(), ..provenance() };
        let other_settings = EvalOptions { settings_hash: "changed".into(), ..resume(2) };

        for (options, provenance) in
            [(resume(2), other_model), (other_settings, provenance()), (resume(3), provenance())]
        {
            let error = use_case.execute(&options, provenance, &NoEvalProgress).await.unwrap_err();
            assert!(matches!(error, EvalError::NotFound(_)), "{options:?}");
        }
        assert_eq!(fixture.runner.jobs().len(), 2, "nothing was reviewed again");
    }

    #[tokio::test]
    async fn a_case_edited_since_the_stop_is_reviewed_again() {
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Ok(catching())]);
        let setup = EvalOptions::default().setup(provenance());
        let id = fixture.unfinished.begin(&setup, fixed_clock()()).unwrap();
        fixture.unfinished.record(id, &crate::domain::fixtures::score("a-case", 0, &[false], 0)).unwrap();

        let run = fixture.use_case().execute(&resume(1), provenance(), &NoEvalProgress).await.unwrap();

        assert_eq!(fixture.runner.jobs().len(), 1);
        assert!(run.results[0].expected[0].caught);
    }

    #[tokio::test]
    async fn criteria_judged_differently_than_expected_keep_the_explanation() {
        let toml = "id = \"a-case\"\nlanguage = \"go\"\n[ticket]\nkey = \"KAN-1\"\n[[ac]]\ntext = \"one\"\nexpect = \"met\"\n[[ac]]\ntext = \"two\"\nexpect = \"met\"\n";
        let mut report =
            report_with(&[], &[("KAN-1/AC-1", CriterionStatus::Met), ("KAN-1/AC-2", CriterionStatus::Unclear)], 0.0);
        for assessment in &mut report.requirements.as_mut().unwrap().assessments {
            assessment.explanation = format!("why {}", assessment.criterion_id);
        }
        let fixture = Fixture::new(&[("a-case", toml)], vec![Ok(report)]);

        let run = fixture.use_case().execute(&EvalOptions::default(), provenance(), &NoEvalProgress).await.unwrap();

        let explanations: Vec<&str> = run.results[0].criteria.iter().map(|c| c.explanation.as_str()).collect();
        assert_eq!(explanations, ["", "why KAN-1/AC-2"]);
    }

    #[tokio::test]
    async fn progress_sees_each_scored_repetition() {
        struct Recorder(std::sync::Mutex<Vec<(usize, usize)>>);
        impl EvalProgress for Recorder {
            fn scored(&self, _score: &CaseScore, done: usize, total: usize) {
                self.0.lock().unwrap().push((done, total));
            }
        }
        let fixture = Fixture::new(&[("a-case", SECURITY_AT_12)], vec![Ok(catching()), Ok(catching())]);
        let recorder = Recorder(Default::default());
        let options = EvalOptions { runs: 2, ..EvalOptions::default() };

        fixture.use_case().execute(&options, provenance(), &recorder).await.unwrap();

        assert_eq!(*recorder.0.lock().unwrap(), [(1, 2), (2, 2)]);
    }
}

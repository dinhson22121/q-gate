use std::path::Path;
use std::sync::Mutex;

use chrono::{DateTime, TimeZone, Utc};
use futures::future::BoxFuture;

use super::*;
use crate::eval::application::ports::{
    AutoImportSettings, FindingJudgment, ImportCriterion, ImportFinding, ImportTicket, ImportableRun, LocalCaseFilter,
    LocalCaseStore,
};
use crate::eval::application::test_support::{MemoryLocalCases, fixed_clock};
use crate::eval::domain::case::{DEFAULT_LINE_TOLERANCE, ExpectedFinding, ExpectedStatus, GoldenCase};
use crate::eval::domain::local_case::{LocalCase, LocalCaseStatus};
use crate::eval::domain::merge_import::{CriterionOutcome, RunFacts};
use crate::review::application::{Category, Severity};

const REPO_PATH: &str = "/repos/shop";
const OTHER_REPO_PATH: &str = "/repos/other";
const BASE_REF: &str = "main";
const RETENTION_CAP: usize = 20;

fn sha(n: u32) -> String {
    format!("{n:040x}")
}

fn tip_key(path: &str) -> (PathBuf, String) {
    (PathBuf::from(path), BASE_REF.into())
}

fn repo() -> MergeWatchedRepo {
    MergeWatchedRepo { path: PathBuf::from(REPO_PATH), remote: "origin".into(), base_ref: BASE_REF.into() }
}

const SCAN_BASE: u32 = 0xba5e;

fn eligible_facts() -> RunFacts {
    RunFacts {
        gate_passed: true,
        incomplete: false,
        criteria: vec![("AC-1".into(), CriterionOutcome::Met)],
        tests: vec![("S1".into(), true)],
    }
}

fn candidate(run_id: i64, branch: &str, commit: u32) -> MergeCandidate {
    MergeCandidate {
        branch: branch.into(),
        base_commit: sha(SCAN_BASE),
        facts: eligible_facts(),
        run: ImportableRun {
            run_id,
            repo_name: "shop".into(),
            repo_path: PathBuf::from(REPO_PATH),
            commit: sha(commit),
            ticket: Some(ImportTicket { key: "KAN-5".into(), title: "Add cart".into() }),
            criteria: vec![ImportCriterion { text: "Cart total updates".into(), expect_met: true }],
            findings: Vec::new(),
        },
    }
}

fn with_facts(run_id: i64, branch: &str, facts: RunFacts) -> MergeCandidate {
    MergeCandidate { facts, ..candidate(run_id, branch, run_id as u32) }
}

fn evidence(base: u32) -> MergeEvidence {
    MergeEvidence { base_commit: sha(base), style: MergeStyle::Squash, changed_paths: vec!["src/cart.rs".into()] }
}

fn finding(line: u32, judgment: Option<FindingJudgment>) -> ImportFinding {
    ImportFinding {
        file: "src/cart.rs".into(),
        line,
        category: Category::Security,
        severity: Severity::Major,
        judgment,
    }
}

fn older_merged_case() -> LocalCase {
    let case = GoldenCase {
        id: "merged-run-0-kan-5".into(),
        description: String::new(),
        language: "rust".into(),
        ticket: None,
        criteria: Vec::new(),
        expected: vec![ExpectedFinding {
            file: "src/cart.rs".into(),
            line: 1,
            line_tolerance: DEFAULT_LINE_TOLERANCE,
            category: Category::Security,
            min_severity: None,
        }],
        forbidden: Vec::new(),
    };
    let input = LocalCaseInput {
        repo_name: "shop".into(),
        repo_path: REPO_PATH.into(),
        base_commit: sha(7),
        head_commit: sha(6),
        origin: LocalCaseOrigin::Merged { run_id: 0 },
        case,
    };
    LocalCase::new(input, Utc.with_ymd_and_hms(2025, 12, 1, 0, 0, 0).unwrap()).unwrap()
}

#[derive(Default)]
struct FakeCandidates {
    replies: Mutex<HashMap<PathBuf, Result<Vec<MergeCandidate>, EvalError>>>,
}

impl FakeCandidates {
    fn set(&self, repo_path: &str, reply: Result<Vec<MergeCandidate>, EvalError>) {
        self.replies.lock().unwrap().insert(PathBuf::from(repo_path), reply);
    }
}

impl MergeCandidates for FakeCandidates {
    fn candidates(&self, repo_path: &Path, _limit: u32) -> Result<Vec<MergeCandidate>, EvalError> {
        self.replies.lock().unwrap().get(repo_path).cloned().unwrap_or_else(|| Ok(Vec::new()))
    }
}

fn candidates_of(list: Vec<MergeCandidate>) -> Arc<FakeCandidates> {
    let candidates = FakeCandidates::default();
    candidates.set(REPO_PATH, Ok(list));
    Arc::new(candidates)
}

#[derive(Default)]
struct FakeDetector {
    replies: HashMap<String, Result<Option<MergeEvidence>, EvalError>>,
    tips: Mutex<HashMap<PathBuf, Result<Option<String>, EvalError>>>,
    branch_tips: HashMap<String, Result<Option<String>, EvalError>>,
    calls: Mutex<Vec<(PathBuf, String)>>,
}

impl FakeDetector {
    fn reply(mut self, commit: u32, reply: Result<Option<MergeEvidence>, EvalError>) -> Self {
        self.replies.insert(sha(commit), reply);
        self
    }

    fn branch_tip(mut self, branch_ref: &str, tip: Result<Option<String>, EvalError>) -> Self {
        self.branch_tips.insert(branch_ref.into(), tip);
        self
    }

    fn set_tip(&self, repo_path: &str, tip: Result<Option<String>, EvalError>) {
        self.tips.lock().unwrap().insert(PathBuf::from(repo_path), tip);
    }

    fn calls(&self) -> Vec<(PathBuf, String)> {
        self.calls.lock().unwrap().clone()
    }
}

impl MergeDetector for FakeDetector {
    fn base_tip<'a>(&'a self, repo: &'a Path, base_ref: &'a str) -> BoxFuture<'a, Result<Option<String>, EvalError>> {
        let reply = if base_ref == BASE_REF {
            self.tips.lock().unwrap().get(repo).cloned().unwrap_or(Ok(None))
        } else {
            self.branch_tips.get(base_ref).cloned().unwrap_or(Ok(None))
        };
        Box::pin(async move { reply })
    }

    fn detect<'a>(
        &'a self,
        repo: &'a Path,
        head: &'a str,
        _scan_base: &'a str,
        _base_ref: &'a str,
    ) -> BoxFuture<'a, Result<Option<MergeEvidence>, EvalError>> {
        self.calls.lock().unwrap().push((repo.to_path_buf(), head.to_string()));
        let reply = self.replies.get(head).cloned().unwrap_or(Ok(None));
        Box::pin(async move { reply })
    }
}

#[derive(Default)]
struct MemoryLedger {
    entries: Mutex<HashMap<i64, String>>,
}

impl MemoryLedger {
    fn recorded(run_id: i64, case_id: &str) -> Self {
        let ledger = Self::default();
        ledger.entries.lock().unwrap().insert(run_id, case_id.into());
        ledger
    }

    fn case_of(&self, run_id: i64) -> Option<String> {
        self.entries.lock().unwrap().get(&run_id).cloned()
    }

    fn len(&self) -> usize {
        self.entries.lock().unwrap().len()
    }
}

impl AutoImportLedger for MemoryLedger {
    fn is_recorded(&self, run_id: i64) -> Result<bool, EvalError> {
        Ok(self.entries.lock().unwrap().contains_key(&run_id))
    }

    fn record(&self, run_id: i64, case_id: &str, _at: DateTime<Utc>) -> Result<(), EvalError> {
        self.entries.lock().unwrap().insert(run_id, case_id.into());
        Ok(())
    }
}

struct FakeRepos(Vec<MergeWatchedRepo>);

impl MergeWatchedRepos for FakeRepos {
    fn list<'a>(&'a self) -> BoxFuture<'a, Vec<MergeWatchedRepo>> {
        let repos = self.0.clone();
        Box::pin(async move { repos })
    }
}

struct FakeConfig(AutoImportSettings);

impl AutoImportConfig for FakeConfig {
    fn current(&self) -> AutoImportSettings {
        self.0
    }
}

fn build_importer(
    store: Arc<MemoryLocalCases>,
    candidates: Arc<FakeCandidates>,
    detector: Arc<FakeDetector>,
    ledger: Arc<MemoryLedger>,
) -> AutoImportMerged {
    AutoImportMerged::new(candidates, detector, ledger, AddLocalCase::new(store, fixed_clock()), fixed_clock())
}

fn build_watcher(
    importer: AutoImportMerged,
    repos: Vec<MergeWatchedRepo>,
    settings: AutoImportSettings,
) -> WatchMerges {
    WatchMerges::new(importer, Arc::new(FakeRepos(repos)), Arc::new(FakeConfig(settings)), Duration::from_secs(60))
}

fn enabled() -> AutoImportSettings {
    AutoImportSettings { enabled: true, retention_cap: RETENTION_CAP }
}

#[tokio::test]
async fn a_merged_eligible_run_is_stored_as_an_active_merged_case() {
    let store = Arc::new(MemoryLocalCases::default());
    let ledger = Arc::new(MemoryLedger::default());
    let detector = Arc::new(FakeDetector::default().reply(1, Ok(Some(evidence(9)))));
    let importer =
        build_importer(store.clone(), candidates_of(vec![candidate(1, "feature/cart", 1)]), detector, ledger.clone());

    let scan = importer.scan_repo(&repo(), RETENTION_CAP).await.unwrap();

    assert!(scan.errors.is_empty());
    assert_eq!(
        scan.imported,
        vec![AutoImported {
            run_id: 1,
            branch: "feature/cart".into(),
            style: MergeStyle::Squash,
            outcome: AddOutcome::Added { id: "merged-run-1-kan-5".into(), archived: vec![] },
        }]
    );
    let stored = store.get("merged-run-1-kan-5").unwrap().unwrap();
    assert_eq!(stored.status, LocalCaseStatus::Active);
    assert_eq!(stored.origin, LocalCaseOrigin::Merged { run_id: 1 });
    assert_eq!(stored.repo_path, REPO_PATH);
    assert_eq!(stored.base_commit, sha(9));
    assert_eq!(stored.head_commit, sha(1));
    assert_eq!(stored.case.language, "rust");
    assert_eq!(stored.case.description, "Auto-imported from run 1 after feature/cart was merged into main (squash)");
    assert_eq!(stored.case.ticket.map(|t| t.key), Some("KAN-5".into()));
    assert!(stored.case.criteria.iter().all(|c| c.expect == Some(ExpectedStatus::Met)));
    assert_eq!(ledger.case_of(1), Some("merged-run-1-kan-5".into()));
}

#[tokio::test]
async fn accepted_findings_become_expected_and_dismissed_ones_forbidden() {
    let store = Arc::new(MemoryLocalCases::default());
    let detector = Arc::new(FakeDetector::default().reply(1, Ok(Some(evidence(9)))));
    let mut run = candidate(1, "feature/cart", 1);
    run.run.findings = vec![
        finding(10, Some(FindingJudgment::Accepted)),
        finding(20, Some(FindingJudgment::Dismissed)),
        finding(30, None),
    ];
    let importer = build_importer(store.clone(), candidates_of(vec![run]), detector, Arc::new(MemoryLedger::default()));

    importer.scan_repo(&repo(), RETENTION_CAP).await.unwrap();

    let stored = store.get("merged-run-1-kan-5").unwrap().unwrap();
    let expected_lines: Vec<u32> = stored.case.expected.iter().map(|f| f.line).collect();
    let forbidden_lines: Vec<u32> = stored.case.forbidden.iter().map(|f| f.line).collect();
    assert_eq!(expected_lines, vec![10]);
    assert_eq!(forbidden_lines, vec![20]);
}

#[tokio::test]
async fn ineligible_runs_are_neither_checked_against_the_base_nor_stored() {
    let store = Arc::new(MemoryLocalCases::default());
    let ledger = Arc::new(MemoryLedger::default());
    let detector = Arc::new(FakeDetector::default().reply(1, Ok(Some(evidence(9)))));
    let gate_failed = RunFacts { gate_passed: false, ..eligible_facts() };
    let criterion_unmet = RunFacts { criteria: vec![("AC-1".into(), CriterionOutcome::NotMet)], ..eligible_facts() };
    let test_failed = RunFacts { tests: vec![("S1".into(), false)], ..eligible_facts() };
    let runs = vec![
        with_facts(1, "feature/gate", gate_failed),
        with_facts(2, "feature/criterion", criterion_unmet),
        with_facts(3, "feature/test", test_failed),
    ];
    let importer = build_importer(store.clone(), candidates_of(runs), detector.clone(), ledger.clone());

    let scan = importer.scan_repo(&repo(), RETENTION_CAP).await.unwrap();

    assert!(scan.imported.is_empty());
    assert!(scan.errors.is_empty());
    assert!(detector.calls().is_empty());
    assert!(store.list(&LocalCaseFilter::default()).unwrap().is_empty());
    assert_eq!(ledger.len(), 0);
}

#[tokio::test]
async fn only_the_latest_run_of_a_branch_is_considered() {
    let store = Arc::new(MemoryLocalCases::default());
    let detector = Arc::new(FakeDetector::default().reply(1, Ok(Some(evidence(9)))));
    let newer_failed = RunFacts { gate_passed: false, ..eligible_facts() };
    let runs = vec![candidate(1, "feature/cart", 1), with_facts(2, "feature/cart", newer_failed)];
    let importer =
        build_importer(store.clone(), candidates_of(runs), detector.clone(), Arc::new(MemoryLedger::default()));

    let scan = importer.scan_repo(&repo(), RETENTION_CAP).await.unwrap();

    assert!(scan.imported.is_empty());
    assert!(detector.calls().is_empty());
    assert!(store.list(&LocalCaseFilter::default()).unwrap().is_empty());
}

#[tokio::test]
async fn a_run_already_in_the_ledger_is_skipped_without_detection() {
    let store = Arc::new(MemoryLocalCases::default());
    let detector = Arc::new(FakeDetector::default().reply(1, Ok(Some(evidence(9)))));
    let ledger = Arc::new(MemoryLedger::recorded(1, "merged-run-1-kan-5"));
    let importer =
        build_importer(store.clone(), candidates_of(vec![candidate(1, "feature/cart", 1)]), detector.clone(), ledger);

    let scan = importer.scan_repo(&repo(), RETENTION_CAP).await.unwrap();

    assert!(scan.imported.is_empty());
    assert!(detector.calls().is_empty());
    assert!(store.list(&LocalCaseFilter::default()).unwrap().is_empty());
}

#[tokio::test]
async fn a_run_without_detected_merge_is_left_unrecorded_for_a_later_retry() {
    let store = Arc::new(MemoryLocalCases::default());
    let detector = Arc::new(FakeDetector::default().reply(1, Ok(None)));
    let ledger = Arc::new(MemoryLedger::default());
    let importer = build_importer(
        store.clone(),
        candidates_of(vec![candidate(1, "feature/cart", 1)]),
        detector.clone(),
        ledger.clone(),
    );

    let scan = importer.scan_repo(&repo(), RETENTION_CAP).await.unwrap();

    assert!(scan.imported.is_empty());
    assert!(scan.errors.is_empty());
    assert_eq!(detector.calls(), vec![(PathBuf::from(REPO_PATH), sha(1))]);
    assert!(store.list(&LocalCaseFilter::default()).unwrap().is_empty());
    assert_eq!(ledger.len(), 0);
}

#[tokio::test]
async fn a_detector_error_is_reported_and_the_other_runs_still_import() {
    let store = Arc::new(MemoryLocalCases::default());
    let detector = Arc::new(
        FakeDetector::default()
            .reply(1, Err(EvalError::Runner("base unreachable".into())))
            .reply(2, Ok(Some(evidence(9)))),
    );
    let runs = vec![candidate(1, "feature/a", 1), candidate(2, "feature/b", 2)];
    let importer = build_importer(store.clone(), candidates_of(runs), detector, Arc::new(MemoryLedger::default()));

    let scan = importer.scan_repo(&repo(), RETENTION_CAP).await.unwrap();

    assert_eq!(scan.errors, vec!["run 1 (feature/a): base unreachable".to_string()]);
    assert_eq!(scan.imported.len(), 1);
    assert_eq!(scan.imported[0].run_id, 2);
    assert!(store.get("merged-run-2-kan-5").unwrap().is_some());
}

#[tokio::test]
async fn a_duplicate_of_a_stored_merge_is_reported_and_still_recorded() {
    let store = Arc::new(MemoryLocalCases::default());
    let detector = Arc::new(FakeDetector::default().reply(1, Ok(Some(evidence(9)))));
    let ledger = Arc::new(MemoryLedger::default());
    let runs = vec![candidate(1, "feature/cart", 1), candidate(2, "feature/cart-retry", 1)];
    let importer = build_importer(store.clone(), candidates_of(runs), detector, ledger.clone());

    let scan = importer.scan_repo(&repo(), RETENTION_CAP).await.unwrap();

    assert_eq!(scan.imported.len(), 2);
    assert_eq!(scan.imported[1].outcome, AddOutcome::Duplicate { existing_id: "merged-run-1-kan-5".into() });
    assert_eq!(ledger.case_of(2), Some("merged-run-1-kan-5".into()));
    assert_eq!(store.list(&LocalCaseFilter::default()).unwrap().len(), 1);
}

#[tokio::test]
async fn the_retention_cap_archives_older_active_cases_of_the_repo() {
    let store = Arc::new(MemoryLocalCases::with(vec![older_merged_case()]));
    let detector = Arc::new(FakeDetector::default().reply(1, Ok(Some(evidence(9)))));
    let importer = build_importer(
        store.clone(),
        candidates_of(vec![candidate(1, "feature/cart", 1)]),
        detector,
        Arc::new(MemoryLedger::default()),
    );

    let scan = importer.scan_repo(&repo(), 1).await.unwrap();

    assert_eq!(
        scan.imported[0].outcome,
        AddOutcome::Added { id: "merged-run-1-kan-5".into(), archived: vec!["merged-run-0-kan-5".into()] }
    );
    assert_eq!(store.get("merged-run-0-kan-5").unwrap().unwrap().status, LocalCaseStatus::Archived);
}

#[tokio::test]
async fn disabled_auto_import_neither_reads_the_base_nor_scans() {
    let store = Arc::new(MemoryLocalCases::default());
    let detector = Arc::new(FakeDetector::default().reply(1, Ok(Some(evidence(9)))));
    detector.set_tip(REPO_PATH, Ok(Some(sha(9))));
    let importer = build_importer(
        store.clone(),
        candidates_of(vec![candidate(1, "feature/cart", 1)]),
        detector.clone(),
        Arc::new(MemoryLedger::default()),
    );
    let watch =
        build_watcher(importer, vec![repo()], AutoImportSettings { enabled: false, retention_cap: RETENTION_CAP });
    let mut tips = BaseTips::new();

    let imported = watch.poll(&mut tips).await;

    assert!(imported.is_empty());
    assert!(detector.calls().is_empty());
    assert!(tips.is_empty());
    assert!(store.list(&LocalCaseFilter::default()).unwrap().is_empty());
}

#[tokio::test]
async fn the_first_poll_scans_and_imports_the_merged_run() {
    let store = Arc::new(MemoryLocalCases::default());
    let detector = Arc::new(FakeDetector::default().reply(1, Ok(Some(evidence(9)))));
    detector.set_tip(REPO_PATH, Ok(Some(sha(9))));
    let importer = build_importer(
        store.clone(),
        candidates_of(vec![candidate(1, "feature/cart", 1)]),
        detector,
        Arc::new(MemoryLedger::default()),
    );
    let watch = build_watcher(importer, vec![repo()], enabled());
    let mut tips = BaseTips::new();

    let imported = watch.poll(&mut tips).await;

    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0].run_id, 1);
    assert_eq!(tips.get(&tip_key(REPO_PATH)), Some(&sha(9)));
    assert!(store.get("merged-run-1-kan-5").unwrap().is_some());
}

#[tokio::test]
async fn a_poll_with_an_unchanged_base_tip_does_not_rescan() {
    let detector = Arc::new(FakeDetector::default().reply(1, Ok(None)));
    detector.set_tip(REPO_PATH, Ok(Some(sha(9))));
    let importer = build_importer(
        Arc::new(MemoryLocalCases::default()),
        candidates_of(vec![candidate(1, "feature/cart", 1)]),
        detector.clone(),
        Arc::new(MemoryLedger::default()),
    );
    let watch = build_watcher(importer, vec![repo()], enabled());
    let mut tips = BaseTips::new();
    watch.poll(&mut tips).await;
    let calls_after_first = detector.calls().len();

    let imported = watch.poll(&mut tips).await;

    assert!(imported.is_empty());
    assert_eq!(calls_after_first, 1);
    assert_eq!(detector.calls().len(), calls_after_first);
}

#[tokio::test]
async fn a_moved_base_tip_triggers_a_rescan() {
    let detector = Arc::new(FakeDetector::default().reply(1, Ok(None)));
    detector.set_tip(REPO_PATH, Ok(Some(sha(9))));
    let importer = build_importer(
        Arc::new(MemoryLocalCases::default()),
        candidates_of(vec![candidate(1, "feature/cart", 1)]),
        detector.clone(),
        Arc::new(MemoryLedger::default()),
    );
    let watch = build_watcher(importer, vec![repo()], enabled());
    let mut tips = BaseTips::new();
    watch.poll(&mut tips).await;
    detector.set_tip(REPO_PATH, Ok(Some(sha(10))));

    watch.poll(&mut tips).await;

    assert_eq!(detector.calls().len(), 2);
    assert_eq!(tips.get(&tip_key(REPO_PATH)), Some(&sha(10)));
}

async fn poll_two_repos(
    tip_of_other: Result<Option<String>, EvalError>,
) -> (Vec<AutoImported>, BaseTips, Arc<FakeDetector>) {
    let candidates = FakeCandidates::default();
    candidates.set(REPO_PATH, Ok(vec![candidate(1, "feature/cart", 1)]));
    candidates.set(OTHER_REPO_PATH, Ok(vec![candidate(2, "feature/other", 2)]));
    let detector = Arc::new(FakeDetector::default().reply(1, Ok(Some(evidence(9)))).reply(2, Ok(Some(evidence(9)))));
    detector.set_tip(REPO_PATH, Ok(Some(sha(9))));
    detector.set_tip(OTHER_REPO_PATH, tip_of_other);
    let importer = build_importer(
        Arc::new(MemoryLocalCases::default()),
        Arc::new(candidates),
        detector.clone(),
        Arc::new(MemoryLedger::default()),
    );
    let repos = vec![
        MergeWatchedRepo { path: PathBuf::from(OTHER_REPO_PATH), remote: "origin".into(), base_ref: BASE_REF.into() },
        repo(),
    ];
    let watch = build_watcher(importer, repos, enabled());
    let mut tips = BaseTips::new();

    let imported = watch.poll(&mut tips).await;

    (imported, tips, detector)
}

#[tokio::test]
async fn a_base_tip_error_skips_only_that_repo() {
    let (imported, tips, detector) = poll_two_repos(Err(EvalError::Storage("unreachable".into()))).await;

    assert_eq!(imported.iter().map(|i| i.run_id).collect::<Vec<_>>(), vec![1]);
    assert_eq!(detector.calls(), vec![(PathBuf::from(REPO_PATH), sha(1))]);
    assert_eq!(tips.len(), 1);
    assert!(tips.contains_key(&tip_key(REPO_PATH)));
}

#[tokio::test]
async fn a_missing_base_tip_skips_only_that_repo() {
    let (imported, tips, detector) = poll_two_repos(Ok(None)).await;

    assert_eq!(imported.iter().map(|i| i.run_id).collect::<Vec<_>>(), vec![1]);
    assert_eq!(detector.calls(), vec![(PathBuf::from(REPO_PATH), sha(1))]);
    assert_eq!(tips.len(), 1);
    assert!(tips.contains_key(&tip_key(REPO_PATH)));
}

#[tokio::test]
async fn a_failed_scan_keeps_the_old_tip_so_the_next_poll_retries() {
    let candidates = Arc::new(FakeCandidates::default());
    candidates.set(REPO_PATH, Err(EvalError::Storage("db locked".into())));
    let detector = Arc::new(FakeDetector::default().reply(1, Ok(Some(evidence(9)))));
    detector.set_tip(REPO_PATH, Ok(Some(sha(9))));
    let importer = build_importer(
        Arc::new(MemoryLocalCases::default()),
        candidates.clone(),
        detector,
        Arc::new(MemoryLedger::default()),
    );
    let watch = build_watcher(importer, vec![repo()], enabled());
    let mut tips = BaseTips::new();
    let failed = watch.poll(&mut tips).await;
    assert!(failed.is_empty());
    assert!(tips.is_empty());

    candidates.set(REPO_PATH, Ok(vec![candidate(1, "feature/cart", 1)]));
    let retried = watch.poll(&mut tips).await;

    assert_eq!(retried.iter().map(|i| i.run_id).collect::<Vec<_>>(), vec![1]);
    assert_eq!(tips.get(&tip_key(REPO_PATH)), Some(&sha(9)));
}

#[tokio::test]
async fn a_branch_pushed_past_its_scanned_commit_is_not_imported_yet() {
    let store = Arc::new(MemoryLocalCases::default());
    let detector = Arc::new(
        FakeDetector::default().reply(1, Ok(Some(evidence(9)))).branch_tip("origin/feature/cart", Ok(Some(sha(2)))),
    );
    let ledger = Arc::new(MemoryLedger::default());
    let importer = build_importer(
        store.clone(),
        candidates_of(vec![candidate(1, "feature/cart", 1)]),
        detector.clone(),
        ledger.clone(),
    );

    let scan = importer.scan_repo(&repo(), RETENTION_CAP).await.unwrap();

    assert!(scan.imported.is_empty());
    assert!(detector.calls().is_empty());
    assert!(!ledger.is_recorded(1).unwrap());
}

#[tokio::test]
async fn a_branch_still_at_its_scanned_commit_is_imported() {
    let store = Arc::new(MemoryLocalCases::default());
    let detector = Arc::new(
        FakeDetector::default().reply(1, Ok(Some(evidence(9)))).branch_tip("origin/feature/cart", Ok(Some(sha(1)))),
    );
    let importer = build_importer(
        store.clone(),
        candidates_of(vec![candidate(1, "feature/cart", 1)]),
        detector,
        Arc::new(MemoryLedger::default()),
    );

    let scan = importer.scan_repo(&repo(), RETENTION_CAP).await.unwrap();

    assert_eq!(scan.imported.len(), 1);
}

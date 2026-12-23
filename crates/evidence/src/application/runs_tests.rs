use std::path::PathBuf;
use std::sync::Mutex;

use chrono::TimeZone;

use super::*;
use crate::domain::artifact::FileKind;
use crate::domain::run::{RunError, RunStatus};

#[derive(Default)]
struct MemoryRuns {
    rows: Mutex<Vec<EvidenceRun>>,
}

impl RunStore for MemoryRuns {
    fn insert(&self, run: &EvidenceRun) -> Result<i64, EvidenceError> {
        let mut rows = self.rows.lock().unwrap();
        let id = i64::try_from(rows.len()).unwrap() + 1;
        rows.push(run.clone().with_id(id));
        Ok(id)
    }

    fn save(&self, run: &EvidenceRun) -> Result<(), EvidenceError> {
        let mut rows = self.rows.lock().unwrap();
        let row = rows.iter_mut().find(|row| row.id() == run.id()).ok_or(EvidenceError::RunNotFound)?;
        *row = run.clone();
        Ok(())
    }

    fn get(&self, id: i64) -> Result<Option<EvidenceRun>, EvidenceError> {
        Ok(self.rows.lock().unwrap().iter().find(|row| row.id() == id).cloned())
    }

    fn list(&self, limit: usize) -> Result<Vec<EvidenceRun>, EvidenceError> {
        Ok(self.rows.lock().unwrap().iter().rev().take(limit).cloned().collect())
    }

    fn list_before(&self, id: i64, limit: usize) -> Result<Vec<EvidenceRun>, EvidenceError> {
        Ok(self.rows.lock().unwrap().iter().rev().filter(|row| row.id() < id).take(limit).cloned().collect())
    }

    fn delete(&self, id: i64) -> Result<(), EvidenceError> {
        self.rows.lock().unwrap().retain(|row| row.id() != id);
        Ok(())
    }
}

struct FakeFolder {
    status: StorageStatus,
    fail_parts: bool,
    created: Mutex<Vec<String>>,
    parts: Mutex<Vec<(String, String, PathBuf)>>,
    summaries: Mutex<Vec<(String, serde_json::Value)>>,
    files: Vec<EvidenceFile>,
    listed: Mutex<Vec<(String, String)>>,
    opened: Mutex<Vec<(String, String, String)>>,
}

impl FakeFolder {
    fn with(status: StorageStatus) -> Arc<Self> {
        Arc::new(Self {
            status,
            fail_parts: false,
            created: Mutex::default(),
            parts: Mutex::default(),
            summaries: Mutex::default(),
            files: vec![EvidenceFile { name: "01-open.png".into(), kind: FileKind::Png, size: 4 }],
            listed: Mutex::default(),
            opened: Mutex::default(),
        })
    }

    fn last_summary(&self) -> serde_json::Value {
        self.summaries.lock().unwrap().last().unwrap().1.clone()
    }
}

impl EvidenceFolder for FakeFolder {
    fn status(&self) -> StorageStatus {
        self.status
    }

    fn host_path(&self) -> Option<String> {
        Some("/home/me/.qgate/evidence".into())
    }

    fn create_run_dir(&self, folder: &str) -> Result<String, EvidenceError> {
        let created = format!("{folder}_2");
        self.created.lock().unwrap().push(created.clone());
        Ok(created)
    }

    fn store_part(&self, run_dir: &str, part: &str, output: &Path) -> Result<(), EvidenceError> {
        if self.fail_parts {
            return Err(EvidenceError::Storage("disk full".into()));
        }
        self.parts.lock().unwrap().push((run_dir.into(), part.into(), output.into()));
        Ok(())
    }

    fn write_summary(&self, run_dir: &str, summary: &[u8]) -> Result<(), EvidenceError> {
        self.summaries.lock().unwrap().push((run_dir.into(), serde_json::from_slice(summary).unwrap()));
        Ok(())
    }

    fn list_part_files(&self, run_dir: &str, part: &str) -> Result<Vec<EvidenceFile>, EvidenceError> {
        self.listed.lock().unwrap().push((run_dir.into(), part.into()));
        Ok(self.files.clone())
    }

    fn open_file(&self, run_dir: &str, part: &str, name: &FileName) -> Result<OpenedFile, EvidenceError> {
        self.opened.lock().unwrap().push((run_dir.into(), part.into(), name.as_str().into()));
        if self.files.iter().any(|file| file.name == name.as_str()) {
            let file = tempfile::tempfile().unwrap();
            Ok(OpenedFile { file, kind: name.kind(), size: 0 })
        } else {
            Err(EvidenceError::FileNotFound)
        }
    }

    fn delete_run_dir(&self, _run_dir: &str) -> Result<(), EvidenceError> {
        Ok(())
    }
}

fn at(minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 22, 14, minute, 0).unwrap()
}

fn request(parts: &[&str]) -> StartRun {
    StartRun {
        ticket: "SHOP-12".into(),
        environment: "Staging".into(),
        parts: parts.iter().map(ToString::to_string).collect(),
    }
}

fn service(folder: Arc<FakeFolder>) -> (RecordRuns, Arc<MemoryRuns>) {
    let store = Arc::new(MemoryRuns::default());
    (RecordRuns::new(store.clone(), folder), store)
}

#[test]
fn start_creates_the_folder_saves_the_run_and_writes_a_summary() {
    let folder = FakeFolder::with(StorageStatus::Ready);
    let (runs, store) = service(folder.clone());

    let run = runs.start(request(&["SHOP-13", "E2E"]), at(30)).unwrap();

    assert_eq!(run.id(), 1);
    assert_eq!(run.folder(), "SHOP-12/2026-12-22_1430_Staging_2", "the folder the adapter actually created");
    assert_eq!(store.get(1).unwrap(), Some(run.clone()));
    let summary = folder.last_summary();
    assert_eq!((summary["id"].as_i64(), summary["status"].as_str()), (Some(1), Some("running")));
    assert_eq!(summary["parts"][1]["label"], "E2E");
}

#[test]
fn start_fails_before_anything_is_created_when_storage_is_not_ready() {
    for status in [StorageStatus::Missing, StorageStatus::NotWritable] {
        let folder = FakeFolder::with(status);
        let (runs, store) = service(folder.clone());
        assert_eq!(runs.start(request(&["E2E"]), at(0)), Err(EvidenceError::StorageUnavailable(status)));
        assert!(folder.created.lock().unwrap().is_empty());
        assert!(store.list(10).unwrap().is_empty());
    }
}

#[test]
fn invalid_requests_create_no_folder() {
    let folder = FakeFolder::with(StorageStatus::Ready);
    let (runs, _) = service(folder.clone());
    let bad_ticket = StartRun { ticket: "shop 12".into(), ..request(&["E2E"]) };
    assert_eq!(runs.start(bad_ticket, at(0)), Err(EvidenceError::InvalidRun(RunError::InvalidKey("shop 12".into()))));
    assert!(matches!(runs.start(request(&["oops"]), at(0)), Err(EvidenceError::InvalidRun(_))));
    assert!(matches!(runs.start(request(&[]), at(0)), Err(EvidenceError::InvalidRun(RunError::PartCount))));
    assert!(folder.created.lock().unwrap().is_empty());
}

#[test]
fn parts_are_stored_under_their_label_then_the_run_finishes() {
    let folder = FakeFolder::with(StorageStatus::Ready);
    let (runs, store) = service(folder.clone());
    let run = runs.start(request(&["SHOP-13", "E2E"]), at(0)).unwrap();

    let updated = runs.record_part(run.id(), 0, PartOutcome::Failed, Path::new("/work/tmp/s1")).unwrap();
    assert!(!updated.should_continue());
    let stored = folder.parts.lock().unwrap().clone();
    assert_eq!(stored, [(run.folder().to_string(), "SHOP-13".to_string(), PathBuf::from("/work/tmp/s1"))]);

    let finished = runs.finish(run.id(), at(5)).unwrap();
    assert_eq!(finished.status(), RunStatus::Failed);
    assert_eq!(store.get(run.id()).unwrap(), Some(finished));
    assert_eq!(folder.last_summary()["parts"][1]["outcome"], "not_run");
}

#[test]
fn a_part_whose_files_cannot_be_stored_is_not_recorded() {
    let folder =
        Arc::new(FakeFolder { fail_parts: true, ..Arc::into_inner(FakeFolder::with(StorageStatus::Ready)).unwrap() });
    let (runs, store) = service(folder);
    let run = runs.start(request(&["E2E"]), at(0)).unwrap();

    assert_eq!(
        runs.record_part(run.id(), 0, PartOutcome::Passed, Path::new("/x")),
        Err(EvidenceError::Storage("disk full".into()))
    );
    assert_eq!(store.get(run.id()).unwrap().unwrap().parts()[0].outcome, None);
}

#[test]
fn unknown_runs_and_parts_are_reported() {
    let (runs, _) = service(FakeFolder::with(StorageStatus::Ready));
    assert_eq!(runs.get(9), Err(EvidenceError::RunNotFound));
    assert_eq!(runs.finish(9, at(0)), Err(EvidenceError::RunNotFound));
    let run = runs.start(request(&["E2E"]), at(0)).unwrap();
    assert_eq!(
        runs.record_part(run.id(), 4, PartOutcome::Passed, Path::new("/x")),
        Err(EvidenceError::InvalidRun(RunError::UnknownPart(4)))
    );
}

#[test]
fn listing_is_newest_first_and_bounded() {
    let (runs, _) = service(FakeFolder::with(StorageStatus::Ready));
    for minute in 0..3 {
        runs.start(request(&["E2E"]), at(minute)).unwrap();
    }
    let ids = |limit| runs.list(limit).unwrap().iter().map(EvidenceRun::id).collect::<Vec<_>>();
    assert_eq!(ids(None), [3, 2, 1]);
    assert_eq!(ids(Some(0)), [3], "at least one");
    assert_eq!(ids(Some(2)), [3, 2]);
    assert_eq!(runs.get(2).unwrap().id(), 2);
}

#[test]
fn the_storage_report_explains_what_to_do() {
    let (ready, _) = service(FakeFolder::with(StorageStatus::Ready));
    let report = ready.storage();
    assert!(report.ready);
    assert_eq!(report.host_path.as_deref(), Some("/home/me/.qgate/evidence"));

    let (missing, _) = service(FakeFolder::with(StorageStatus::Missing));
    let report = missing.storage();
    assert_eq!((report.status, report.ready), ("missing", false));
    assert!(report.message.contains("PLAYWRIGHT_EVIDENCE_PATH"));
    assert!(EvidenceError::StorageUnavailable(StorageStatus::NotWritable).to_string().contains("QGATE_UID"));
}

#[test]
fn a_run_lists_each_part_with_its_outcome_and_files() {
    let folder = FakeFolder::with(StorageStatus::Ready);
    let (runs, _) = service(folder.clone());
    let run = runs.start(request(&["SHOP-13", "E2E"]), at(0)).unwrap();
    runs.record_part(run.id(), 0, PartOutcome::Passed, Path::new("/x")).unwrap();

    let parts = runs.files(run.id()).unwrap();

    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].label.dir_name(), "SHOP-13");
    assert_eq!(parts[0].outcome, Some(PartOutcome::Passed));
    assert_eq!(parts[1].outcome, None);
    assert_eq!(parts[0].files[0].name, "01-open.png");
    assert_eq!(folder.listed.lock().unwrap()[0], (run.folder().to_string(), "SHOP-13".to_string()));
    assert_eq!(runs.files(9), Err(EvidenceError::RunNotFound));
}

#[test]
fn a_file_opens_only_for_a_part_of_the_run_with_a_served_name() {
    let folder = FakeFolder::with(StorageStatus::Ready);
    let (runs, _) = service(folder.clone());
    let run = runs.start(request(&["SHOP-13"]), at(0)).unwrap();

    assert!(runs.open_file(run.id(), "SHOP-13", "01-open.png").is_ok());
    assert_eq!(folder.opened.lock().unwrap()[0].2, "01-open.png");
    assert!(matches!(runs.open_file(run.id(), "SHOP-13", "01-open.html"), Err(EvidenceError::InvalidFile(_))));
    assert!(matches!(runs.open_file(run.id(), "../SHOP-13", "01-open.png"), Err(EvidenceError::PartNotFound)));
    assert!(matches!(runs.open_file(run.id(), "SHOP-13", "missing.png"), Err(EvidenceError::FileNotFound)));
    assert!(matches!(runs.open_file(9, "SHOP-13", "01-open.png"), Err(EvidenceError::RunNotFound)));
    assert_eq!(folder.opened.lock().unwrap().len(), 2, "rejected requests never reach the folder");
}

use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;

use super::error::EvidenceError;
use super::ports::{EvidenceFolder, RetentionStore, RunStore};
use crate::domain::run::{EvidenceRun, RunStatus};

pub const DEFAULT_RETENTION_DAYS: u32 = 30;
pub const MAX_RETENTION_DAYS: u32 = 3650;
const SWEEP_PAGE: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RetentionStatus {
    pub retention_days: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SweepReport {
    pub deleted: usize,
    pub retention_days: u32,
}

pub struct RetentionService {
    settings: Arc<dyn RetentionStore>,
    runs: Arc<dyn RunStore>,
    folder: Arc<dyn EvidenceFolder>,
}

impl RetentionService {
    pub fn new(settings: Arc<dyn RetentionStore>, runs: Arc<dyn RunStore>, folder: Arc<dyn EvidenceFolder>) -> Self {
        Self { settings, runs, folder }
    }

    pub fn status(&self) -> Result<RetentionStatus, EvidenceError> {
        Ok(RetentionStatus { retention_days: self.settings.get_days()? })
    }

    pub fn set_days(&self, days: u32) -> Result<RetentionStatus, EvidenceError> {
        if days > MAX_RETENTION_DAYS {
            return Err(EvidenceError::InvalidRetention(format!("retention_days must be 0..={MAX_RETENTION_DAYS}")));
        }
        self.settings.set_days(days)?;
        Ok(RetentionStatus { retention_days: days })
    }

    pub fn sweep(&self, now: DateTime<Utc>) -> Result<SweepReport, EvidenceError> {
        let days = self.settings.get_days()?;
        if days == 0 {
            return Ok(SweepReport { deleted: 0, retention_days: 0 });
        }
        let cutoff = now - Duration::days(i64::from(days));
        let mut deleted = 0usize;
        let mut first_failure = None;
        let mut before = i64::MAX;
        loop {
            let runs = self.runs.list_before(before, SWEEP_PAGE)?;
            let Some(oldest) = runs.last() else { break };
            before = oldest.id();
            for run in runs.iter().filter(|run| is_expired(run, cutoff)) {
                match self.remove(run) {
                    Ok(()) => deleted += 1,
                    Err(e) => first_failure = first_failure.or(Some(e)),
                }
            }
        }
        first_failure.map_or(Ok(SweepReport { deleted, retention_days: days }), Err)
    }

    fn remove(&self, run: &EvidenceRun) -> Result<(), EvidenceError> {
        self.folder.delete_run_dir(run.folder())?;
        self.runs.delete(run.id())
    }
}

fn is_expired(run: &EvidenceRun, cutoff: DateTime<Utc>) -> bool {
    run.status() != RunStatus::Running && run.finished_at().unwrap_or_else(|| run.started_at()) < cutoff
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Mutex;

    use super::*;
    use crate::application::ports::StorageStatus;
    use crate::domain::run::{PartLabel, PartOutcome, TicketKey};

    struct MemRetention(Mutex<u32>);
    impl RetentionStore for MemRetention {
        fn get_days(&self) -> Result<u32, EvidenceError> {
            Ok(*self.0.lock().unwrap())
        }
        fn set_days(&self, days: u32) -> Result<(), EvidenceError> {
            *self.0.lock().unwrap() = days;
            Ok(())
        }
    }

    struct MemRuns(Mutex<Vec<EvidenceRun>>);
    impl RunStore for MemRuns {
        fn insert(&self, run: &EvidenceRun) -> Result<i64, EvidenceError> {
            let mut list = self.0.lock().unwrap();
            let id = (list.len() as i64) + 1;
            list.push(run.clone().with_id(id));
            Ok(id)
        }
        fn save(&self, run: &EvidenceRun) -> Result<(), EvidenceError> {
            let mut list = self.0.lock().unwrap();
            if let Some(slot) = list.iter_mut().find(|r| r.id() == run.id()) {
                *slot = run.clone();
            }
            Ok(())
        }
        fn get(&self, id: i64) -> Result<Option<EvidenceRun>, EvidenceError> {
            Ok(self.0.lock().unwrap().iter().find(|r| r.id() == id).cloned())
        }
        fn list(&self, limit: usize) -> Result<Vec<EvidenceRun>, EvidenceError> {
            self.list_before(i64::MAX, limit)
        }
        fn list_before(&self, id: i64, limit: usize) -> Result<Vec<EvidenceRun>, EvidenceError> {
            Ok(self.0.lock().unwrap().iter().rev().filter(|r| r.id() < id).take(limit).cloned().collect())
        }
        fn delete(&self, id: i64) -> Result<(), EvidenceError> {
            self.0.lock().unwrap().retain(|r| r.id() != id);
            Ok(())
        }
    }

    struct MemFolder(Mutex<Vec<String>>);
    impl EvidenceFolder for MemFolder {
        fn status(&self) -> StorageStatus {
            StorageStatus::Ready
        }
        fn host_path(&self) -> Option<String> {
            None
        }
        fn create_run_dir(&self, folder: &str) -> Result<String, EvidenceError> {
            Ok(folder.into())
        }
        fn store_part(&self, _run_dir: &str, _part: &str, _output: &Path) -> Result<(), EvidenceError> {
            Ok(())
        }
        fn write_summary(&self, _run_dir: &str, _summary: &[u8]) -> Result<(), EvidenceError> {
            Ok(())
        }
        fn list_part_files(
            &self,
            _run_dir: &str,
            _part: &str,
        ) -> Result<Vec<crate::domain::artifact::EvidenceFile>, EvidenceError> {
            Ok(Vec::new())
        }
        fn open_file(
            &self,
            _run_dir: &str,
            _part: &str,
            _name: &crate::domain::artifact::FileName,
        ) -> Result<crate::application::ports::OpenedFile, EvidenceError> {
            Err(EvidenceError::FileNotFound)
        }
        fn delete_run_dir(&self, run_dir: &str) -> Result<(), EvidenceError> {
            if run_dir.ends_with("/stuck") {
                return Err(EvidenceError::Storage("cannot remove it".into()));
            }
            self.0.lock().unwrap().push(run_dir.into());
            Ok(())
        }
    }

    fn finished_run(folder: &str, at: DateTime<Utc>) -> EvidenceRun {
        let labels = vec![PartLabel::parse("E2E").unwrap()];
        EvidenceRun::start(TicketKey::parse("QES-1").unwrap(), "dev", labels, folder.into(), at)
            .unwrap()
            .with_outcome(0, PartOutcome::Passed)
            .unwrap()
            .finish(at)
            .unwrap()
    }

    #[test]
    fn sweep_reaches_runs_older_than_one_page_and_goes_on_after_a_failure() {
        let now = Utc::now();
        let old = now - Duration::days(45);
        let runs = Arc::new(MemRuns(Mutex::new(vec![])));
        runs.insert(&finished_run("QES-1/oldest", old)).unwrap();
        runs.insert(&finished_run("QES-1/stuck", old)).unwrap();
        for _ in 0..SWEEP_PAGE {
            runs.insert(&finished_run("QES-1/fresh", now)).unwrap();
        }
        let folder = Arc::new(MemFolder(Mutex::new(vec![])));
        let service = RetentionService::new(Arc::new(MemRetention(Mutex::new(30))), runs.clone(), folder.clone());

        assert!(service.sweep(now).is_err(), "the folder that stays is reported");
        assert_eq!(folder.0.lock().unwrap().as_slice(), &["QES-1/oldest"]);
        assert_eq!(runs.get(1).unwrap(), None);
        assert!(runs.get(2).unwrap().is_some(), "its row stays, so the next sweep tries again");
    }

    #[test]
    fn sweep_deletes_only_old_finished_runs_and_never_running_ones() {
        let now = Utc::now();
        let old = now - Duration::days(45);
        let recent = now - Duration::days(5);

        let old_finished = EvidenceRun::start(
            TicketKey::parse("QES-1").unwrap(),
            "dev",
            vec![PartLabel::parse("E2E").unwrap()],
            "QES-1/old".into(),
            old,
        )
        .unwrap()
        .with_outcome(0, PartOutcome::Passed)
        .unwrap()
        .finish(old)
        .unwrap();

        let old_running = EvidenceRun::start(
            TicketKey::parse("QES-2").unwrap(),
            "dev",
            vec![PartLabel::parse("E2E").unwrap()],
            "QES-2/running".into(),
            old,
        )
        .unwrap();

        let fresh_finished = EvidenceRun::start(
            TicketKey::parse("QES-3").unwrap(),
            "dev",
            vec![PartLabel::parse("E2E").unwrap()],
            "QES-3/fresh".into(),
            recent,
        )
        .unwrap()
        .with_outcome(0, PartOutcome::Passed)
        .unwrap()
        .finish(recent)
        .unwrap();

        let runs = Arc::new(MemRuns(Mutex::new(vec![])));
        runs.insert(&old_finished).unwrap();
        runs.insert(&old_running).unwrap();
        runs.insert(&fresh_finished).unwrap();
        let folder = Arc::new(MemFolder(Mutex::new(vec![])));
        let settings = Arc::new(MemRetention(Mutex::new(30)));
        let service = RetentionService::new(settings.clone(), runs.clone(), folder.clone());

        let report = service.sweep(now).unwrap();
        assert_eq!(report.deleted, 1);
        assert_eq!(folder.0.lock().unwrap().as_slice(), &["QES-1/old"]);
        assert_eq!(runs.list(10).unwrap().len(), 2);

        service.set_days(0).unwrap();
        assert_eq!(service.sweep(now + Duration::days(500)).unwrap().deleted, 0);
    }
}

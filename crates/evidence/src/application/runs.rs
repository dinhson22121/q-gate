use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::error::EvidenceError;
use super::ports::{EvidenceFolder, OpenedFile, RunStore, StorageStatus};
use crate::domain::artifact::{EvidenceFile, FileName};
use crate::domain::layout::run_folder;
use crate::domain::run::{EvidenceRun, PartLabel, PartOutcome, TicketKey};

pub const DEFAULT_LIST_LIMIT: usize = 50;
pub const MAX_LIST_LIMIT: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartRun {
    pub ticket: String,
    pub environment: String,
    pub parts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StorageReport {
    pub status: &'static str,
    pub ready: bool,
    pub message: &'static str,
    pub host_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PartFiles {
    pub label: PartLabel,
    pub outcome: Option<PartOutcome>,
    pub files: Vec<EvidenceFile>,
}

pub struct RecordRuns {
    store: Arc<dyn RunStore>,
    folder: Arc<dyn EvidenceFolder>,
}

impl RecordRuns {
    pub fn new(store: Arc<dyn RunStore>, folder: Arc<dyn EvidenceFolder>) -> Self {
        Self { store, folder }
    }

    pub fn storage(&self) -> StorageReport {
        let status = self.folder.status();
        StorageReport {
            status: status.as_str(),
            ready: status == StorageStatus::Ready,
            message: status.describe(),
            host_path: self.folder.host_path(),
        }
    }

    pub fn start(&self, request: StartRun, now: DateTime<Utc>) -> Result<EvidenceRun, EvidenceError> {
        let status = self.folder.status();
        if status != StorageStatus::Ready {
            return Err(EvidenceError::StorageUnavailable(status));
        }
        let ticket = TicketKey::parse(&request.ticket)?;
        let labels = request.parts.iter().map(|raw| PartLabel::parse(raw)).collect::<Result<Vec<_>, _>>()?;
        let planned = EvidenceRun::start(ticket, &request.environment, labels, String::new(), now)?;
        let folder = self.folder.create_run_dir(&run_folder(planned.ticket(), now, planned.environment()))?;
        let run = planned.with_folder(folder);
        let id = self.store.insert(&run)?;
        let run = run.with_id(id);
        self.write_summary(&run)?;
        Ok(run)
    }

    pub fn record_part(
        &self,
        run_id: i64,
        index: usize,
        outcome: PartOutcome,
        output: &Path,
    ) -> Result<EvidenceRun, EvidenceError> {
        let run = self.load(run_id)?;
        let updated = run.clone().with_outcome(index, outcome)?;
        let part = run.parts()[index].label.dir_name().to_string();
        self.folder.store_part(run.folder(), &part, output)?;
        self.store.save(&updated)?;
        self.write_summary(&updated)?;
        Ok(updated)
    }

    pub fn finish(&self, run_id: i64, now: DateTime<Utc>) -> Result<EvidenceRun, EvidenceError> {
        let finished = self.load(run_id)?.finish(now)?;
        self.store.save(&finished)?;
        self.write_summary(&finished)?;
        Ok(finished)
    }

    pub fn get(&self, run_id: i64) -> Result<EvidenceRun, EvidenceError> {
        self.load(run_id)
    }

    pub fn list(&self, limit: Option<usize>) -> Result<Vec<EvidenceRun>, EvidenceError> {
        self.store.list(limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT))
    }

    pub fn files(&self, run_id: i64) -> Result<Vec<PartFiles>, EvidenceError> {
        let run = self.load(run_id)?;
        run.parts()
            .iter()
            .map(|part| {
                let files = self.folder.list_part_files(run.folder(), part.label.dir_name())?;
                Ok(PartFiles { label: part.label.clone(), outcome: part.outcome, files })
            })
            .collect()
    }

    pub fn open_file(&self, run_id: i64, part: &str, name: &str) -> Result<OpenedFile, EvidenceError> {
        let run = self.load(run_id)?;
        let file = FileName::parse(name).ok_or_else(|| EvidenceError::InvalidFile(name.to_string()))?;
        if !run.parts().iter().any(|candidate| candidate.label.dir_name() == part) {
            return Err(EvidenceError::PartNotFound);
        }
        self.folder.open_file(run.folder(), part, &file)
    }

    fn load(&self, run_id: i64) -> Result<EvidenceRun, EvidenceError> {
        self.store.get(run_id)?.ok_or(EvidenceError::RunNotFound)
    }

    fn write_summary(&self, run: &EvidenceRun) -> Result<(), EvidenceError> {
        let summary = serde_json::to_vec_pretty(run)
            .map_err(|err| EvidenceError::Storage(format!("cannot write summary: {err}")))?;
        self.folder.write_summary(run.folder(), &summary)
    }
}

#[cfg(test)]
#[path = "runs_tests.rs"]
mod tests;

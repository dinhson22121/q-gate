use std::fs::File;
use std::path::Path;

use super::error::EvidenceError;
use crate::domain::artifact::{EvidenceFile, FileKind, FileName};
use crate::domain::auth::{AccountStatus, FlowSecrets};
use crate::domain::environment::Environment;
use crate::domain::run::EvidenceRun;

pub trait EnvironmentStore: Send + Sync {
    fn list(&self) -> Result<Vec<Environment>, EvidenceError>;
    fn get(&self, id: i64) -> Result<Option<Environment>, EvidenceError>;
    fn insert(&self, environment: &Environment) -> Result<i64, EvidenceError>;
    fn update(&self, environment: &Environment) -> Result<(), EvidenceError>;
    fn delete(&self, id: i64) -> Result<(), EvidenceError>;
}

pub trait RunStore: Send + Sync {
    fn insert(&self, run: &EvidenceRun) -> Result<i64, EvidenceError>;
    fn save(&self, run: &EvidenceRun) -> Result<(), EvidenceError>;
    fn get(&self, id: i64) -> Result<Option<EvidenceRun>, EvidenceError>;
    fn list(&self, limit: usize) -> Result<Vec<EvidenceRun>, EvidenceError>;
    /// The newest runs with an id below `id`, newest first.
    fn list_before(&self, id: i64, limit: usize) -> Result<Vec<EvidenceRun>, EvidenceError>;
    fn delete(&self, id: i64) -> Result<(), EvidenceError>;
}

pub trait RetentionStore: Send + Sync {
    fn get_days(&self) -> Result<u32, EvidenceError>;
    fn set_days(&self, days: u32) -> Result<(), EvidenceError>;
}

pub trait EnvironmentAuthStore: Send + Sync {
    fn get_status(&self, env_id: i64) -> Result<AccountStatus, EvidenceError>;
    fn load_secrets(&self, env_id: i64) -> Result<Option<FlowSecrets>, EvidenceError>;
    fn save(&self, env_id: i64, username: &str, password: &str) -> Result<AccountStatus, EvidenceError>;
    fn delete(&self, env_id: i64) -> Result<(), EvidenceError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageStatus {
    Ready,
    Missing,
    NotWritable,
}

impl StorageStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Missing => "missing",
            Self::NotWritable => "not_writable",
        }
    }

    pub fn describe(&self) -> &'static str {
        match self {
            Self::Ready => "the evidence folder is ready",
            Self::Missing => {
                "the evidence folder is not mounted: set PLAYWRIGHT_EVIDENCE_PATH in qgate.env to an existing \
                 folder, then recreate the qgate container"
            }
            Self::NotWritable => {
                "qgate cannot write to the evidence folder: give the folder set in PLAYWRIGHT_EVIDENCE_PATH to the \
                 user in QGATE_UID and QGATE_GID"
            }
        }
    }
}

pub struct OpenedFile {
    pub file: File,
    pub kind: FileKind,
    pub size: u64,
}

pub trait EvidenceFolder: Send + Sync {
    fn status(&self) -> StorageStatus;
    fn host_path(&self) -> Option<String>;
    fn create_run_dir(&self, folder: &str) -> Result<String, EvidenceError>;
    fn store_part(&self, run_dir: &str, part: &str, output: &Path) -> Result<(), EvidenceError>;
    fn write_summary(&self, run_dir: &str, summary: &[u8]) -> Result<(), EvidenceError>;
    fn list_part_files(&self, run_dir: &str, part: &str) -> Result<Vec<EvidenceFile>, EvidenceError>;
    fn open_file(&self, run_dir: &str, part: &str, name: &FileName) -> Result<OpenedFile, EvidenceError>;
    fn delete_run_dir(&self, run_dir: &str) -> Result<(), EvidenceError>;
}

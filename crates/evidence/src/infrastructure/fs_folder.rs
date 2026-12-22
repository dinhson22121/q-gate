use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};

use crate::application::ports::OpenedFile;
use crate::application::{EvidenceError, EvidenceFolder, StorageStatus};
use crate::domain::artifact::{EvidenceFile, FileName};
use crate::domain::layout::{numbered, safe_segment};

pub const EVIDENCE_DIR_ENV: &str = "QGATE_EVIDENCE_DIR";
pub const EVIDENCE_HOST_PATH_ENV: &str = "QGATE_EVIDENCE_HOST_PATH";
const DEFAULT_EVIDENCE_DIR: &str = "/evidence";
const SUMMARY_FILE: &str = "summary.json";
const SUMMARY_TEMP: &str = ".summary.json.tmp";
const PROBE_FILE: &str = ".qgate-write-probe";
const MAX_FOLDER_ATTEMPTS: u32 = 100;

pub struct FsEvidenceFolder {
    root: PathBuf,
    host_path: Option<String>,
}

impl FsEvidenceFolder {
    pub fn new(root: impl Into<PathBuf>, host_path: Option<String>) -> Self {
        Self { root: root.into(), host_path: host_path.filter(|path| !path.trim().is_empty()) }
    }

    pub fn from_env() -> Self {
        let root =
            std::env::var_os(EVIDENCE_DIR_ENV).map_or_else(|| PathBuf::from(DEFAULT_EVIDENCE_DIR), PathBuf::from);
        Self::new(root, std::env::var(EVIDENCE_HOST_PATH_ENV).ok())
    }

    fn resolve(&self, relative: &str) -> Result<PathBuf, EvidenceError> {
        let path = Path::new(relative);
        let plain = !relative.is_empty() && path.components().all(|part| matches!(part, Component::Normal(_)));
        if plain { Ok(self.root.join(path)) } else { Err(storage(format!("refusing evidence path '{relative}'"))) }
    }

    fn part_dir(&self, run_dir: &str, part: &str) -> Result<PathBuf, EvidenceError> {
        Ok(self.resolve(run_dir)?.join(safe_segment(part)))
    }
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

#[cfg(unix)]
fn same_file(checked: &fs::Metadata, opened: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    checked.dev() == opened.dev() && checked.ino() == opened.ino()
}

#[cfg(not(unix))]
fn same_file(_checked: &fs::Metadata, _opened: &fs::Metadata) -> bool {
    true
}

fn storage(message: impl std::fmt::Display) -> EvidenceError {
    EvidenceError::Storage(message.to_string())
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), EvidenceError> {
    let entries = fs::read_dir(from).map_err(|err| storage(format!("cannot read {}: {err}", from.display())))?;
    for entry in entries {
        let entry = entry.map_err(storage)?;
        let kind = entry.file_type().map_err(storage)?;
        let name = entry.file_name();
        let target = to.join(safe_segment(&name.to_string_lossy()));
        if kind.is_dir() {
            fs::create_dir(&target).map_err(storage)?;
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &target).map_err(storage)?;
        } else {
            return Err(storage(format!("refusing to store {}: not a regular file", entry.path().display())));
        }
    }
    Ok(())
}

impl EvidenceFolder for FsEvidenceFolder {
    fn status(&self) -> StorageStatus {
        if !self.root.is_dir() {
            return StorageStatus::Missing;
        }
        let probe = self.root.join(format!("{PROBE_FILE}-{}", std::process::id()));
        match OpenOptions::new().write(true).create(true).truncate(true).open(&probe) {
            Ok(_) => {
                let _ = fs::remove_file(&probe);
                StorageStatus::Ready
            }
            Err(_) => StorageStatus::NotWritable,
        }
    }

    fn host_path(&self) -> Option<String> {
        self.host_path.as_deref().map(|raw| {
            if !raw.starts_with('/') && !raw.contains(":\\") && !raw.contains(":/") {
                format!("{raw} (next to compose.yml)")
            } else {
                raw.to_string()
            }
        })
    }

    fn create_run_dir(&self, folder: &str) -> Result<String, EvidenceError> {
        let base = self.resolve(folder)?;
        if let Some(parent) = base.parent() {
            fs::create_dir_all(parent).map_err(storage)?;
        }
        for attempt in 1..=MAX_FOLDER_ATTEMPTS {
            let candidate = numbered(folder, attempt);
            match fs::create_dir(self.resolve(&candidate)?) {
                Ok(()) => return Ok(candidate),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
                Err(err) => return Err(storage(format!("cannot create {candidate}: {err}"))),
            }
        }
        Err(storage(format!("{folder} already has {MAX_FOLDER_ATTEMPTS} runs")))
    }

    fn store_part(&self, run_dir: &str, part: &str, output: &Path) -> Result<(), EvidenceError> {
        let target = self.resolve(run_dir)?.join(safe_segment(part));
        fs::create_dir(&target).map_err(|err| storage(format!("cannot create {}: {err}", target.display())))?;
        copy_tree(output, &target)
    }

    fn write_summary(&self, run_dir: &str, summary: &[u8]) -> Result<(), EvidenceError> {
        let dir = self.resolve(run_dir)?;
        let temp = dir.join(SUMMARY_TEMP);
        let mut file = fs::File::create(&temp).map_err(storage)?;
        file.write_all(summary).and_then(|()| file.sync_all()).map_err(storage)?;
        fs::rename(&temp, dir.join(SUMMARY_FILE)).map_err(storage)
    }

    fn list_part_files(&self, run_dir: &str, part: &str) -> Result<Vec<EvidenceFile>, EvidenceError> {
        let dir = self.part_dir(run_dir, part)?;
        if !is_real_dir(&dir) {
            return Ok(Vec::new());
        }
        let entries = fs::read_dir(&dir).map_err(|err| storage(format!("cannot read {}: {err}", dir.display())))?;
        let mut files = Vec::new();
        for entry in entries {
            let entry = entry.map_err(storage)?;
            let Some(name) = entry.file_name().to_str().and_then(FileName::parse) else {
                continue;
            };
            let metadata = entry.metadata().map_err(storage)?;
            if metadata.is_file() {
                files.push(EvidenceFile { name: name.as_str().to_string(), kind: name.kind(), size: metadata.len() });
            }
        }
        files.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(files)
    }

    fn open_file(&self, run_dir: &str, part: &str, name: &FileName) -> Result<OpenedFile, EvidenceError> {
        let path = self.part_dir(run_dir, part)?.join(name.as_str());
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == ErrorKind::NotFound => return Err(EvidenceError::FileNotFound),
            Err(err) => return Err(storage(format!("cannot inspect {}: {err}", path.display()))),
        };
        if !metadata.is_file() {
            return Err(EvidenceError::InvalidFile("not a regular file".into()));
        }
        let file = fs::File::open(&path).map_err(storage)?;
        let opened = file.metadata().map_err(storage)?;
        if !opened.is_file() || !same_file(&metadata, &opened) {
            return Err(EvidenceError::InvalidFile("not a regular file".into()));
        }
        Ok(OpenedFile { file, kind: name.kind(), size: opened.len() })
    }

    fn delete_run_dir(&self, run_dir: &str) -> Result<(), EvidenceError> {
        let dir = self.resolve(run_dir)?;
        match fs::remove_dir_all(&dir) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(err) => Err(storage(format!("cannot remove {}: {err}", dir.display()))),
        }
    }
}

#[cfg(test)]
#[path = "fs_folder_tests.rs"]
mod tests;

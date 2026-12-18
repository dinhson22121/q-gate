use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use crate::application::{CliStore, InstalledVersion};
use crate::domain::{CliError, CliKind};

static STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

pub struct FsCliStore {
    root: PathBuf,
}

impl FsCliStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn cli_dir(&self, cli: CliKind) -> PathBuf {
        self.root.join(cli.as_str())
    }

    fn current_link(&self, cli: CliKind) -> PathBuf {
        self.cli_dir(cli).join("current")
    }

    fn acquire_lock(&self, cli: CliKind) -> Result<FileLock, CliError> {
        let dir = self.cli_dir(cli);
        fs::create_dir_all(&dir).map_err(|e| CliError::Io(e.to_string()))?;
        let lock_path = dir.join(".lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| CliError::LockFailed(e.to_string()))?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(CliError::LockFailed(std::io::Error::last_os_error().to_string()));
        }
        Ok(FileLock { file })
    }

    fn recover_cli(&self, cli: CliKind) -> Result<(), CliError> {
        let dir = self.cli_dir(cli);
        if !dir.exists() {
            return Ok(());
        }
        let _lock = self.acquire_lock(cli)?;
        let current_version = match self.current(cli)? {
            Some(v) => Some(v.version),
            None => {
                let link = self.current_link(cli);
                if fs::symlink_metadata(&link).is_ok() {
                    let _ = fs::remove_file(&link);
                }
                None
            }
        };

        for entry in fs::read_dir(&dir).map_err(|e| CliError::Io(e.to_string()))? {
            let entry = entry.map_err(|e| CliError::Io(e.to_string()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".lock" || name == "current" {
                continue;
            }
            let path = entry.path();
            if name.starts_with(".tmp-") || name.starts_with(".current.new-") || name.contains(".new-") {
                if staging_pid(&name).is_some_and(is_pid_alive) {
                    continue;
                }
                if path.is_dir() {
                    let _ = fs::remove_dir_all(&path);
                } else {
                    let _ = fs::remove_file(&path);
                }
                continue;
            }
            if current_version.as_deref() == Some(name.as_str()) {
                continue;
            }
            if path.is_dir() && !path.join(cli.binary_name()).is_file() {
                let _ = fs::remove_dir_all(&path);
            }
        }
        Ok(())
    }
}

struct FileLock {
    file: File,
}

impl Drop for FileLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn staging_pid(name: &str) -> Option<libc::pid_t> {
    let rest = name
        .strip_prefix(".tmp-")
        .or_else(|| name.strip_prefix(".current.new-"))
        .or_else(|| name.split_once(".new-").map(|(_, tail)| tail))?;
    let pid_str = rest.split('-').next()?;
    let pid: libc::pid_t = pid_str.parse().ok()?;
    (pid > 0).then_some(pid)
}

fn is_pid_alive(pid: libc::pid_t) -> bool {
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

fn validate_version_dir_name(version: &str) -> Result<(), CliError> {
    if version.is_empty()
        || version.starts_with('.')
        || version.contains('/')
        || version.contains('\\')
        || version.contains("..")
        || version.contains(".new-")
    {
        return Err(CliError::InvalidManifest(format!("unsafe version directory '{version}'")));
    }
    Ok(())
}

impl CliStore for FsCliStore {
    fn root_dir(&self) -> &Path {
        &self.root
    }

    fn recover(&self) -> Result<(), CliError> {
        for cli in CliKind::ALL {
            self.recover_cli(cli)?;
        }
        Ok(())
    }

    fn current(&self, cli: CliKind) -> Result<Option<InstalledVersion>, CliError> {
        let link = self.current_link(cli);
        if !link.exists() && fs::symlink_metadata(&link).is_err() {
            return Ok(None);
        }
        let target = fs::read_link(&link).map_err(|e| CliError::Io(e.to_string()))?;
        let version = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| CliError::Io("invalid current symlink".to_string()))?;
        let binary_path = self.cli_dir(cli).join(&version).join(cli.binary_name());
        if !binary_path.is_file() {
            return Ok(None);
        }
        Ok(Some(InstalledVersion { version, binary_path }))
    }

    fn create_staging_dir(&self, cli: CliKind) -> Result<PathBuf, CliError> {
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = self.cli_dir(cli).join(format!(".tmp-{}-{seq}", std::process::id()));
        fs::create_dir_all(&dir).map_err(|e| CliError::Io(e.to_string()))?;
        Ok(dir)
    }

    fn cleanup_staging(&self, staging_dir: &Path) {
        let _ = fs::remove_dir_all(staging_dir);
    }

    fn commit_version(&self, cli: CliKind, version: &str, staged_binary: &Path) -> Result<InstalledVersion, CliError> {
        validate_version_dir_name(version)?;
        let _lock = self.acquire_lock(cli)?;

        let version_dir = self.cli_dir(cli).join(version);
        let dest = version_dir.join(cli.binary_name());
        if let Some(active) = self.current(cli)?
            && active.version == version
            && dest.is_file()
        {
            return Ok(active);
        }

        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let stage_ver_dir = self.cli_dir(cli).join(format!("{version}.new-{}-{seq}", std::process::id()));
        fs::create_dir_all(&stage_ver_dir).map_err(|e| CliError::Io(e.to_string()))?;
        let stage_dest = stage_ver_dir.join(cli.binary_name());
        if fs::rename(staged_binary, &stage_dest).is_err() {
            fs::copy(staged_binary, &stage_dest).map_err(|e| CliError::Io(e.to_string()))?;
        }
        fs::set_permissions(&stage_dest, fs::Permissions::from_mode(0o755)).map_err(|e| CliError::Io(e.to_string()))?;

        if version_dir.exists() {
            fs::remove_dir_all(&version_dir).map_err(|e| CliError::Io(e.to_string()))?;
        }
        fs::rename(&stage_ver_dir, &version_dir).map_err(|e| CliError::Io(e.to_string()))?;

        let link_seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_link = self.cli_dir(cli).join(format!(".current.new-{}-{link_seq}", std::process::id()));
        let _ = fs::remove_file(&tmp_link);
        symlink(version, &tmp_link).map_err(|e| CliError::Io(e.to_string()))?;
        fs::rename(&tmp_link, self.current_link(cli)).map_err(|e| CliError::Io(e.to_string()))?;

        Ok(InstalledVersion { version: version.to_string(), binary_path: dest })
    }

    fn prune_old_versions(&self, cli: CliKind, keep_previous: usize) -> Result<usize, CliError> {
        let _lock = self.acquire_lock(cli)?;
        let dir = self.cli_dir(cli);
        if !dir.exists() {
            return Ok(0);
        }
        let current_version = self.current(cli)?.map(|v| v.version);

        let mut candidates: Vec<(SystemTime, PathBuf)> = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| CliError::Io(e.to_string()))? {
            let entry = entry.map_err(|e| CliError::Io(e.to_string()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == "current" || name.contains(".new-") {
                continue;
            }
            if current_version.as_deref() == Some(name.as_str()) {
                continue;
            }
            let meta = entry.metadata().map_err(|e| CliError::Io(e.to_string()))?;
            if meta.is_dir() {
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                candidates.push((mtime, entry.path()));
            }
        }

        candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
        let mut removed = 0;
        for (_, path) in candidates.into_iter().skip(keep_previous) {
            if fs::remove_dir_all(&path).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }

    fn remove_all(&self, cli: CliKind) -> Result<(), CliError> {
        let _lock = self.acquire_lock(cli)?;
        let dir = self.cli_dir(cli);
        if !dir.exists() {
            return Ok(());
        }
        let _ = fs::remove_file(self.current_link(cli));
        for entry in fs::read_dir(&dir).map_err(|e| CliError::Io(e.to_string()))? {
            let entry = entry.map_err(|e| CliError::Io(e.to_string()))?;
            if entry.file_name() == ".lock" {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                fs::remove_dir_all(&path).map_err(|e| CliError::Io(e.to_string()))?;
            } else {
                fs::remove_file(&path).map_err(|e| CliError::Io(e.to_string()))?;
            }
        }
        Ok(())
    }

    fn available_disk_bytes(&self) -> Result<u64, CliError> {
        fs::create_dir_all(&self.root).map_err(|e| CliError::Io(e.to_string()))?;
        let c_path = CString::new(self.root.as_os_str().as_bytes()).map_err(|e| CliError::Io(e.to_string()))?;
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
        if rc != 0 {
            return Err(CliError::Io(std::io::Error::last_os_error().to_string()));
        }
        Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;

    use super::*;

    #[test]
    fn commit_swaps_current_atomically_and_prunes_older_versions() {
        let tmp = tempfile::tempdir().unwrap();
        let store = FsCliStore::new(tmp.path().join("clis"));
        assert!(store.current(CliKind::Claude).unwrap().is_none());

        for ver in ["1.0.0", "1.1.0", "1.2.0"] {
            let stage = store.create_staging_dir(CliKind::Claude).unwrap();
            let bin = stage.join("claude");
            fs::write(&bin, ver.as_bytes()).unwrap();
            let installed = store.commit_version(CliKind::Claude, ver, &bin).unwrap();
            assert_eq!(installed.version, ver);
            assert!(installed.binary_path.ends_with(format!("{ver}/claude")));
            store.cleanup_staging(&stage);
            std::thread::sleep(std::time::Duration::from_millis(15));
        }

        let current = store.current(CliKind::Claude).unwrap().unwrap();
        assert_eq!(current.version, "1.2.0");

        let removed = store.prune_old_versions(CliKind::Claude, 1).unwrap();
        assert_eq!(removed, 1);
        assert!(!tmp.path().join("clis/claude/1.0.0").exists());
        assert!(tmp.path().join("clis/claude/1.1.0").exists());
        assert!(tmp.path().join("clis/claude/1.2.0").exists());

        store.remove_all(CliKind::Claude).unwrap();
        assert!(store.current(CliKind::Claude).unwrap().is_none());
    }

    #[test]
    fn commit_same_live_version_is_idempotent_and_preserves_binary() {
        let tmp = tempfile::tempdir().unwrap();
        let store = FsCliStore::new(tmp.path().join("clis"));

        let stage1 = store.create_staging_dir(CliKind::Claude).unwrap();
        let bin1 = stage1.join("claude");
        fs::write(&bin1, b"live-binary").unwrap();
        let installed1 = store.commit_version(CliKind::Claude, "2.0.0", &bin1).unwrap();
        let inode1 = fs::metadata(&installed1.binary_path).unwrap().ino();

        let stage2 = store.create_staging_dir(CliKind::Claude).unwrap();
        let bin2 = stage2.join("claude");
        fs::write(&bin2, b"replacement").unwrap();
        let installed2 = store.commit_version(CliKind::Claude, "2.0.0", &bin2).unwrap();
        let inode2 = fs::metadata(&installed2.binary_path).unwrap().ino();

        assert_eq!(inode1, inode2, "live version binary must not be deleted/replaced in place");
        assert_eq!(fs::read(&installed2.binary_path).unwrap(), b"live-binary");
    }

    #[test]
    fn recover_removes_staging_leftovers_and_incomplete_version_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let store = FsCliStore::new(tmp.path().join("clis"));

        let stage = store.create_staging_dir(CliKind::Claude).unwrap();
        let bin = stage.join("claude");
        fs::write(&bin, b"ok").unwrap();
        store.commit_version(CliKind::Claude, "2.1.0", &bin).unwrap();
        store.cleanup_staging(&stage);

        let cli_dir = tmp.path().join("clis/claude");
        let dead_pid = 99_999_999;
        let live_pid = std::process::id();
        let dead_tmp = cli_dir.join(format!(".tmp-{dead_pid}-1"));
        let dead_link = cli_dir.join(format!(".current.new-{dead_pid}-2"));
        let dead_ver = cli_dir.join(format!("2.2.0.new-{dead_pid}-3"));
        let live_tmp = cli_dir.join(format!(".tmp-{live_pid}-4"));
        let live_ver = cli_dir.join(format!("2.2.0.new-{live_pid}-5"));

        fs::create_dir_all(&dead_tmp).unwrap();
        fs::write(dead_tmp.join("partial"), b"junk").unwrap();
        symlink("2.1.0", &dead_link).unwrap();
        fs::create_dir_all(&dead_ver).unwrap();
        fs::create_dir_all(&live_tmp).unwrap();
        fs::create_dir_all(&live_ver).unwrap();
        fs::create_dir_all(cli_dir.join("2.3.0")).unwrap();

        store.recover().unwrap();

        assert!(!dead_tmp.exists());
        assert!(fs::symlink_metadata(&dead_link).is_err());
        assert!(!dead_ver.exists());
        assert!(!cli_dir.join("2.3.0").exists());
        assert!(live_tmp.exists(), "live process staging dir must not be deleted");
        assert!(live_ver.exists(), "live process version staging dir must not be deleted");
        assert_eq!(store.current(CliKind::Claude).unwrap().unwrap().version, "2.1.0");
    }

    #[test]
    fn available_disk_bytes_returns_positive_value() {
        let tmp = tempfile::tempdir().unwrap();
        let store = FsCliStore::new(tmp.path().join("clis"));
        assert!(store.available_disk_bytes().unwrap() > 0);
    }

    #[test]
    fn commit_rejects_path_traversal_version() {
        let tmp = tempfile::tempdir().unwrap();
        let store = FsCliStore::new(tmp.path().join("clis"));
        let bin = tmp.path().join("bin");
        fs::write(&bin, b"x").unwrap();
        assert!(store.commit_version(CliKind::Claude, "../escape", &bin).is_err());
    }
}

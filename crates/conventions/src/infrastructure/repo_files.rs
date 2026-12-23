use std::fs::File;
use std::io::Read;
use std::path::{Component, Path};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::application::{ConventionsError, RepoReader};
use crate::domain::sources::is_ignored_path;

const MAX_FILES: usize = 50_000;
const MAX_WALK_DEPTH: usize = 12;
const MAX_GIT_OUTPUT_BYTES: u64 = 64 * 1024 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(60);
const GIT_POLL: Duration = Duration::from_millis(5);
const GIT_ARGS: &[&str] = &[
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "protocol.allow=never",
    "-c",
    "core.quotepath=off",
    "-c",
    "core.sshCommand=false",
];
const GIT_ENV: &[(&str, &str)] = &[("GIT_TERMINAL_PROMPT", "0"), ("GIT_OPTIONAL_LOCKS", "0"), ("GIT_PAGER", "cat")];

#[derive(Debug, Default, Clone, Copy)]
pub struct FsRepoReader;

fn repository(err: impl std::fmt::Display) -> ConventionsError {
    ConventionsError::Repository(err.to_string())
}

fn stdout_within(mut command: Command, limit: Duration) -> Option<Vec<u8>> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.take(MAX_GIT_OUTPUT_BYTES).read_to_end(&mut bytes).map(|_| bytes)
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(GIT_POLL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let bytes = reader.join().ok()?.ok()?;
    status.success().then_some(bytes)
}

fn git_ls_files(root: &Path) -> Option<Vec<String>> {
    let mut command = Command::new("git");
    command.args(GIT_ARGS).args(["ls-files", "-z"]).envs(GIT_ENV.iter().copied()).current_dir(root);
    let stdout = stdout_within(command, GIT_TIMEOUT)?;
    let text = String::from_utf8_lossy(&stdout);
    Some(text.split('\0').filter(|p| !p.is_empty()).take(MAX_FILES).map(str::to_string).collect())
}

fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) -> std::io::Result<()> {
    if depth > MAX_WALK_DEPTH {
        return Ok(());
    }
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if out.len() >= MAX_FILES {
            return Ok(());
        }
        let file_type = entry.file_type()?;
        let path = entry.path();
        let Ok(relative) = path.strip_prefix(root) else { continue };
        let relative = relative.to_string_lossy().replace('\\', "/");
        if is_ignored_path(&relative) {
            continue;
        }
        if file_type.is_dir() {
            walk(root, &path, depth + 1, out)?;
        } else if file_type.is_file() {
            out.push(relative);
        }
    }
    Ok(())
}

fn is_safe_relative(path: &str) -> bool {
    !path.is_empty() && Path::new(path).components().all(|c| matches!(c, Component::Normal(_)))
}

impl RepoReader for FsRepoReader {
    fn list_files(&self, root: &Path) -> Result<Vec<String>, ConventionsError> {
        if !root.is_dir() {
            return Err(repository(format!("{} is not a directory", root.display())));
        }
        if let Some(files) = git_ls_files(root) {
            return Ok(files);
        }
        let mut files = Vec::new();
        walk(root, root, 0, &mut files).map_err(repository)?;
        Ok(files)
    }

    fn read_capped(&self, root: &Path, path: &str, cap: usize) -> Result<Option<String>, ConventionsError> {
        if !is_safe_relative(path) {
            return Ok(None);
        }
        let Some(full) = resolve_without_symlinks(root, path) else { return Ok(None) };
        let file = File::open(&full).map_err(repository)?;
        let mut bytes = Vec::with_capacity(cap.min(64 * 1024));
        file.take(cap as u64).read_to_end(&mut bytes).map_err(repository)?;
        if bytes.contains(&0) {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }
}

fn resolve_without_symlinks(root: &Path, path: &str) -> Option<std::path::PathBuf> {
    let mut full = root.to_path_buf();
    let mut components = Path::new(path).components().peekable();
    while let Some(component) = components.next() {
        full.push(component);
        let kind = std::fs::symlink_metadata(&full).ok()?.file_type();
        let expected = if components.peek().is_some() { kind.is_dir() } else { kind.is_file() };
        if !expected {
            return None;
        }
    }
    Some(full)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn symlinked_parent_directory_is_not_followed() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("CLAUDE.md"), "secret").unwrap();
        let repo = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), repo.path().join(".claude")).unwrap();
        assert_eq!(FsRepoReader.read_capped(repo.path(), ".claude/CLAUDE.md", 100).unwrap(), None);
    }

    #[test]
    fn walks_without_git_and_reads_capped_text() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src/domain")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/x")).unwrap();
        std::fs::write(root.join("src/domain/a.rs"), "fn a() {}\n").unwrap();
        std::fs::write(root.join("node_modules/x/b.js"), "x").unwrap();
        std::fs::write(root.join("bin.dat"), [0u8, 1, 2]).unwrap();
        std::fs::write(root.join("CLAUDE.md"), "0123456789").unwrap();
        let reader = FsRepoReader;
        let files = reader.list_files(root).unwrap();
        assert_eq!(files, ["CLAUDE.md", "bin.dat", "src/domain/a.rs"]);
        assert_eq!(reader.read_capped(root, "CLAUDE.md", 4).unwrap().as_deref(), Some("0123"));
        assert_eq!(reader.read_capped(root, "bin.dat", 10).unwrap(), None);
        assert_eq!(reader.read_capped(root, "../etc/passwd", 10).unwrap(), None);
        assert_eq!(reader.read_capped(root, "/etc/passwd", 10).unwrap(), None);
        assert_eq!(reader.read_capped(root, "missing.md", 10).unwrap(), None);
        assert!(reader.list_files(&root.join("nope")).is_err());
    }

    #[test]
    fn lists_tracked_files_in_a_git_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| Command::new("git").args(args).current_dir(root).output().unwrap();
        if !git(&["init", "-q"]).status.success() {
            return;
        }
        std::fs::write(root.join("tracked.rs"), "fn t() {}\n").unwrap();
        std::fs::write(root.join("untracked.rs"), "fn u() {}\n").unwrap();
        git(&["add", "tracked.rs"]);
        assert_eq!(FsRepoReader.list_files(root).unwrap(), ["tracked.rs"]);
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), "secret").unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret"), dir.path().join("link.md")).unwrap();
        assert_eq!(FsRepoReader.read_capped(dir.path(), "link.md", 10).unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_hangs_or_fails_gives_no_output() {
        let command = |program: &str, args: &[&str]| {
            let mut command = Command::new(program);
            command.args(args);
            command
        };
        let started = Instant::now();
        assert_eq!(stdout_within(command("sleep", &["30"]), Duration::from_millis(50)), None);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(stdout_within(command("false", &[]), GIT_TIMEOUT), None);
        assert_eq!(stdout_within(command("echo", &["ok"]), GIT_TIMEOUT), Some(b"ok\n".to_vec()));
    }
}

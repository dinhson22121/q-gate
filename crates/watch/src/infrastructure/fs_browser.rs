use std::collections::VecDeque;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::application::manage_repos::{ManageError, RepoBrowser};
use crate::domain::browse::{DiscoverIndex, DiscoveredRepo};

pub const REPOS_ROOT_ENV: &str = "QGATE_REPOS_ROOT";
pub const DEFAULT_REPOS_ROOT: &str = "/repos";
pub const MAX_DISCOVER_DEPTH: usize = 4;
pub const MAX_DIRS_VISITED: usize = 20_000;
pub const DISCOVER_TIME_BUDGET: Duration = Duration::from_secs(5);
pub const INDEX_CACHE_TTL: Duration = Duration::from_secs(300);

const SKIP_DIRS: &[&str] =
    &["Library", "node_modules", ".cache", "target", "build", "vendor", "__pycache__", "dist", ".venv", "venv"];

pub fn repos_root_from_env() -> PathBuf {
    std::env::var_os(REPOS_ROOT_ENV)
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from(DEFAULT_REPOS_ROOT), PathBuf::from)
}

#[derive(Clone)]
struct CachedIndex {
    index: DiscoverIndex,
    built_at: Instant,
}

#[derive(Clone)]
pub struct FsRepoBrowser {
    base: PathBuf,
    max_depth: usize,
    max_dirs: usize,
    time_budget: Duration,
    cache_ttl: Duration,
    cache: Arc<Mutex<Option<CachedIndex>>>,
    warming: Arc<AtomicBool>,
}

impl FsRepoBrowser {
    pub fn new(base: PathBuf) -> Self {
        Self {
            base,
            max_depth: MAX_DISCOVER_DEPTH,
            max_dirs: MAX_DIRS_VISITED,
            time_budget: DISCOVER_TIME_BUDGET,
            cache_ttl: INDEX_CACHE_TTL,
            cache: Arc::new(Mutex::new(None)),
            warming: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn from_env() -> Self {
        Self::new(repos_root_from_env())
    }

    #[cfg(test)]
    pub fn with_limits(
        mut self,
        max_depth: usize,
        max_dirs: usize,
        time_budget: Duration,
        cache_ttl: Duration,
    ) -> Self {
        self.max_depth = max_depth;
        self.max_dirs = max_dirs;
        self.time_budget = time_budget;
        self.cache_ttl = cache_ttl;
        self
    }

    fn resolve(&self, path: &str) -> Result<(PathBuf, PathBuf), ManageError> {
        let base = fs::canonicalize(&self.base)
            .map_err(|e| ManageError::NotFound(format!("repositories folder {}: {e}", self.base.display())))?;
        let requested = Path::new(path.trim());
        if path.contains('\0') || requested.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(ManageError::OutsideBase);
        }
        let candidate = if requested.is_absolute() { requested.to_path_buf() } else { base.join(requested) };
        let canonical = fs::canonicalize(&candidate).map_err(|e| match e.kind() {
            ErrorKind::NotFound => ManageError::NotFound(path.to_owned()),
            _ => ManageError::Io(e),
        })?;
        if !canonical.starts_with(&base) {
            return Err(ManageError::OutsideBase);
        }
        if !canonical.is_dir() {
            return Err(ManageError::NotADirectory(path.to_owned()));
        }
        Ok((base, canonical))
    }

    fn walk(
        base_raw: PathBuf,
        max_depth: usize,
        max_dirs: usize,
        time_budget: Duration,
    ) -> Result<DiscoverIndex, ManageError> {
        let base = fs::canonicalize(&base_raw)
            .map_err(|e| ManageError::NotFound(format!("repositories folder {}: {e}", base_raw.display())))?;
        let started = Instant::now();
        let mut queue = VecDeque::new();
        queue.push_back((base.clone(), 0usize));
        let mut repos = Vec::new();
        let mut visited = 0usize;
        let mut truncated = false;

        while let Some((dir, depth)) = queue.pop_front() {
            if visited >= max_dirs || started.elapsed() >= time_budget {
                truncated = true;
                break;
            }
            visited += 1;

            if depth > 0 && dir.join(".git").exists() {
                let rel_path = dir
                    .strip_prefix(&base)
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|_| dir.to_string_lossy().into_owned());
                let name =
                    dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| rel_path.clone());
                repos.push(DiscoveredRepo { name, path: dir, rel_path, imported: false });
                continue;
            }

            if depth >= max_depth {
                continue;
            }

            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for item in entries.flatten() {
                let Ok(ft) = item.file_type() else { continue };
                if !ft.is_dir() || ft.is_symlink() {
                    continue;
                }
                let name = item.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') || SKIP_DIRS.contains(&name.as_str()) {
                    continue;
                }
                queue.push_back((item.path(), depth + 1));
            }
        }

        repos.sort_by_key(|a| a.rel_path.to_lowercase());
        Ok(DiscoverIndex { base, repos, truncated })
    }

    async fn build_and_cache(&self) -> Result<DiscoverIndex, ManageError> {
        let base = self.base.clone();
        let max_depth = self.max_depth;
        let max_dirs = self.max_dirs;
        let time_budget = self.time_budget;
        let index = tokio::task::spawn_blocking(move || Self::walk(base, max_depth, max_dirs, time_budget))
            .await
            .map_err(|e| ManageError::Io(std::io::Error::other(e)))??;
        let mut guard = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        *guard = Some(CachedIndex { index: index.clone(), built_at: Instant::now() });
        Ok(index)
    }
}

impl RepoBrowser for FsRepoBrowser {
    fn base_dir(&self) -> PathBuf {
        fs::canonicalize(&self.base).unwrap_or_else(|_| self.base.clone())
    }

    fn warm_index(&self) {
        if self.warming.swap(true, Ordering::SeqCst) {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.warming.store(false, Ordering::SeqCst);
            return;
        };
        let browser = self.clone();
        handle.spawn(async move {
            let _ = browser.build_and_cache().await;
            browser.warming.store(false, Ordering::SeqCst);
        });
    }

    async fn discover_roots(&self, refresh: bool) -> Result<DiscoverIndex, ManageError> {
        if !refresh {
            let cached = self.cache.lock().unwrap_or_else(|p| p.into_inner()).clone();
            if let Some(entry) = cached {
                if entry.built_at.elapsed() >= self.cache_ttl {
                    self.warm_index();
                }
                return Ok(entry.index);
            }
        }
        self.build_and_cache().await
    }

    async fn resolve_repo_root(&self, path: &str) -> Result<PathBuf, ManageError> {
        let (_, dir) = self.resolve(path)?;
        if dir.join(".git").exists() { Ok(dir) } else { Err(ManageError::NotGitRoot(path.to_owned())) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, FsRepoBrowser) {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("repos");
        for sub in [
            "alpha/.git",
            "alpha/nested-inside-git/.git",
            "team/beta/.git",
            "a/b/c/depth4/.git",
            "a/b/c/d/too-deep/.git",
            "Library/skip-me/.git",
            "node_modules/pkg/.git",
            "target/sub/.git",
            "build/sub/.git",
            "vendor/sub/.git",
            ".hidden/secret/.git",
            ".cache/cached/.git",
        ] {
            fs::create_dir_all(base.join(sub)).unwrap();
        }
        #[cfg(unix)]
        {
            let outside = dir.path().join("outside-repo");
            fs::create_dir_all(outside.join(".git")).unwrap();
            let _ = std::os::unix::fs::symlink(&outside, base.join("linked"));
        }
        fs::write(base.join("file.txt"), "x").unwrap();
        (dir, FsRepoBrowser::new(base))
    }

    #[tokio::test]
    async fn discovers_git_roots_within_depth_and_skips_ignored_hidden_and_symlinks() {
        let (_dir, browser) = fixture();
        let index = browser.discover_roots(false).await.unwrap();
        let rels: Vec<&str> = index.repos.iter().map(|r| r.rel_path.as_str()).collect();
        assert_eq!(rels, vec!["a/b/c/depth4", "alpha", "team/beta"]);
        assert!(!index.truncated);
    }

    #[tokio::test]
    async fn respects_dir_cap_and_sets_truncated_flag() {
        let (_dir, browser) = fixture();
        let capped = browser.with_limits(4, 2, Duration::from_secs(5), Duration::from_secs(30));
        let index = capped.discover_roots(false).await.unwrap();
        assert!(index.truncated);
    }

    #[tokio::test]
    async fn caches_index_until_refresh_or_ttl_expiry() {
        let (dir, browser) = fixture();
        let first = browser.discover_roots(false).await.unwrap();
        assert_eq!(first.repos.len(), 3);

        fs::create_dir_all(dir.path().join("repos/zeta/.git")).unwrap();
        let cached = browser.discover_roots(false).await.unwrap();
        assert_eq!(cached.repos.len(), 3, "cached index must be reused within TTL");

        let refreshed = browser.discover_roots(true).await.unwrap();
        assert_eq!(refreshed.repos.len(), 4, "refresh=true must rescan");
    }

    #[tokio::test]
    async fn stale_cache_returns_immediately_and_rebuilds_in_background() {
        let (dir, browser) = fixture();
        let browser = browser.with_limits(4, 20_000, Duration::from_secs(5), Duration::from_millis(1));
        let first = browser.discover_roots(false).await.unwrap();
        assert_eq!(first.repos.len(), 3);

        fs::create_dir_all(dir.path().join("repos/zeta/.git")).unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;

        let stale = browser.discover_roots(false).await.unwrap();
        assert_eq!(stale.repos.len(), 3, "expired cache must return stale index without waiting");

        let mut updated = false;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            if browser.discover_roots(false).await.unwrap().repos.len() == 4 {
                updated = true;
                break;
            }
        }
        assert!(updated, "expired cache read must trigger a background rebuild");
    }

    #[tokio::test]
    async fn resolve_repo_root_rejects_traversal_and_non_git_dirs() {
        let (dir, browser) = fixture();
        for bad in ["..", "alpha/../..", "../repos", "a\0b"] {
            assert!(matches!(browser.resolve_repo_root(bad).await, Err(ManageError::OutsideBase)), "{bad:?}");
        }
        let outside = dir.path().to_str().unwrap();
        assert!(matches!(browser.resolve_repo_root(outside).await, Err(ManageError::OutsideBase)));
        assert!(matches!(browser.resolve_repo_root("team").await, Err(ManageError::NotGitRoot(_))));
        assert!(browser.resolve_repo_root("alpha").await.is_ok());
    }
}

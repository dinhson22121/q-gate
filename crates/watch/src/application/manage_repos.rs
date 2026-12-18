use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};

use super::ports::{RepoRegistry, WatchError, WatchedRepo};
use crate::domain::browse::{DiscoverIndex, DiscoverPage, DiscoveredRepo};

pub const MAX_IMPORTED_REPOS: usize = 200;
pub const MIN_DISCOVER_QUERY_LEN: usize = 2;
pub const DEFAULT_DISCOVER_PAGE_SIZE: usize = 10;

#[derive(Debug, thiserror::Error)]
pub enum ManageError {
    #[error("path is outside the repositories folder")]
    OutsideBase,
    #[error("no such folder: {0}")]
    NotFound(String),
    #[error("not a folder: {0}")]
    NotADirectory(String),
    #[error("not a git repository root (no .git inside): {0}")]
    NotGitRoot(String),
    #[error("too many repositories imported (maximum {0}); remove one first")]
    TooManyRepos(usize),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Watch(#[from] WatchError),
}

pub trait RepoBrowser: Send + Sync + 'static {
    fn base_dir(&self) -> PathBuf;

    fn warm_index(&self) {}

    fn discover_roots(&self, refresh: bool) -> impl Future<Output = Result<DiscoverIndex, ManageError>> + Send;

    fn resolve_repo_root(&self, path: &str) -> impl Future<Output = Result<PathBuf, ManageError>> + Send;
}

pub struct ManageRepos<R, B> {
    registry: R,
    browser: B,
    max_repos: usize,
}

impl<R: RepoRegistry, B: RepoBrowser> ManageRepos<R, B> {
    pub fn new(registry: R, browser: B) -> Self {
        browser.warm_index();
        Self { registry, browser, max_repos: MAX_IMPORTED_REPOS }
    }

    pub fn with_max_repos(mut self, max_repos: usize) -> Self {
        self.max_repos = max_repos;
        self
    }

    pub fn base_dir(&self) -> PathBuf {
        self.browser.base_dir()
    }

    pub async fn discover(
        &self,
        query: &str,
        page: usize,
        page_size: usize,
        refresh: bool,
    ) -> Result<DiscoverPage, ManageError> {
        let trimmed = query.trim();
        let page = page.max(1);
        let page_size = page_size.clamp(1, 50);

        if trimmed.is_empty() {
            let truncated = if refresh { self.browser.discover_roots(true).await?.truncated } else { false };
            return Ok(DiscoverPage {
                base: self.browser.base_dir(),
                repos: Vec::new(),
                total: 0,
                page: 1,
                page_size,
                total_pages: 0,
                truncated,
                query_too_short: false,
            });
        }

        if trimmed.chars().count() < MIN_DISCOVER_QUERY_LEN {
            return Ok(DiscoverPage {
                base: self.browser.base_dir(),
                repos: Vec::new(),
                total: 0,
                page: 1,
                page_size,
                total_pages: 0,
                truncated: false,
                query_too_short: true,
            });
        }

        let index = self.browser.discover_roots(refresh).await?;
        let imported_set: HashSet<PathBuf> = self.registry.list().await?.into_iter().map(|r| r.path).collect();
        let needle = trimmed.to_lowercase();

        let matched: Vec<DiscoveredRepo> = index
            .repos
            .into_iter()
            .filter(|r| {
                r.rel_path.to_lowercase().contains(&needle)
                    || r.name.to_lowercase().contains(&needle)
                    || r.path.to_string_lossy().to_lowercase().contains(&needle)
            })
            .map(|mut r| {
                r.imported = imported_set.contains(&r.path);
                r
            })
            .collect();

        let total = matched.len();
        let total_pages = total.div_ceil(page_size);
        let clamped_page = if total_pages == 0 { 1 } else { page.min(total_pages) };
        let start = (clamped_page - 1) * page_size;
        let repos = matched.into_iter().skip(start).take(page_size).collect();

        Ok(DiscoverPage {
            base: index.base,
            repos,
            total,
            page: clamped_page,
            page_size,
            total_pages,
            truncated: index.truncated,
            query_too_short: false,
        })
    }

    pub async fn list(&self) -> Result<Vec<WatchedRepo>, ManageError> {
        Ok(self.registry.list().await?)
    }

    pub async fn import(&self, path: &str) -> Result<WatchedRepo, ManageError> {
        let mut added = self.import_many(&[path.to_string()]).await?;
        Ok(added.remove(0))
    }

    pub async fn import_many(&self, paths: &[String]) -> Result<Vec<WatchedRepo>, ManageError> {
        let mut unique_roots = Vec::with_capacity(paths.len());
        let mut seen = HashSet::new();
        for path in paths {
            let root = self.browser.resolve_repo_root(path).await?;
            if seen.insert(root.clone()) {
                unique_roots.push(root);
            }
        }
        let existing: HashSet<PathBuf> = self.registry.list().await?.into_iter().map(|r| r.path).collect();
        let new_count = unique_roots.iter().filter(|r| !existing.contains(*r)).count();
        if existing.len() + new_count > self.max_repos {
            return Err(ManageError::TooManyRepos(self.max_repos));
        }
        let mut out = Vec::with_capacity(unique_roots.len());
        for root in unique_roots {
            out.push(self.registry.add(&root).await?);
        }
        Ok(out)
    }

    pub async fn remove(&self, path: &Path) -> Result<bool, ManageError> {
        Ok(self.registry.remove(path).await?)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::application::ports::RepoSource;

    #[derive(Clone, Default)]
    struct MemoryRegistry(Arc<Mutex<Vec<WatchedRepo>>>);

    impl RepoSource for MemoryRegistry {
        async fn list(&self) -> Result<Vec<WatchedRepo>, WatchError> {
            Ok(self.0.lock().unwrap().clone())
        }
    }

    impl RepoRegistry for MemoryRegistry {
        async fn add(&self, path: &Path) -> Result<WatchedRepo, WatchError> {
            let mut repos = self.0.lock().unwrap();
            if let Some(existing) = repos.iter().find(|repo| repo.path == path) {
                return Ok(existing.clone());
            }
            let repo = WatchedRepo::from_path(path.to_path_buf());
            repos.push(repo.clone());
            Ok(repo)
        }

        async fn remove(&self, path: &Path) -> Result<bool, WatchError> {
            let mut repos = self.0.lock().unwrap();
            let before = repos.len();
            repos.retain(|repo| repo.path != path);
            Ok(repos.len() < before)
        }
    }

    struct FakeBrowser {
        base: PathBuf,
        repos: Vec<String>,
    }

    impl FakeBrowser {
        fn new(repos: &[&str]) -> Self {
            Self { base: PathBuf::from("/repos"), repos: repos.iter().map(|s| (*s).to_string()).collect() }
        }
    }

    impl RepoBrowser for FakeBrowser {
        fn base_dir(&self) -> PathBuf {
            self.base.clone()
        }

        async fn discover_roots(&self, _refresh: bool) -> Result<DiscoverIndex, ManageError> {
            let repos = self
                .repos
                .iter()
                .map(|rel| {
                    let path = self.base.join(rel);
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    DiscoveredRepo { name, path, rel_path: rel.clone(), imported: false }
                })
                .collect();
            Ok(DiscoverIndex { base: self.base.clone(), repos, truncated: false })
        }

        async fn resolve_repo_root(&self, path: &str) -> Result<PathBuf, ManageError> {
            let full = if path.starts_with('/') { PathBuf::from(path) } else { self.base.join(path) };
            if self.repos.iter().any(|r| self.base.join(r) == full) {
                Ok(full)
            } else {
                Err(ManageError::NotGitRoot(path.to_owned()))
            }
        }
    }

    #[tokio::test]
    async fn discover_requires_min_query_len_filters_and_paginates() {
        let names: Vec<String> = (1..=15).map(|i| format!("team/shop-{i:02}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let reg = MemoryRegistry::default();
        let svc = ManageRepos::new(reg, FakeBrowser::new(&refs));
        svc.import("/repos/team/shop-01").await.unwrap();

        let empty = svc.discover("", 1, 10, false).await.unwrap();
        assert!(empty.repos.is_empty() && !empty.query_too_short);

        let short = svc.discover("s", 1, 10, false).await.unwrap();
        assert!(short.repos.is_empty() && short.query_too_short);

        let p1 = svc.discover("team/shop", 1, 10, false).await.unwrap();
        assert_eq!((p1.total, p1.total_pages, p1.page, p1.repos.len()), (15, 2, 1, 10));
        assert!(p1.repos[0].imported);
        assert!(!p1.repos[1].imported);

        let p2 = svc.discover("SHOP", 2, 10, false).await.unwrap();
        assert_eq!((p2.page, p2.repos.len()), (2, 5));
    }

    #[tokio::test]
    async fn import_many_validates_all_paths_and_max_repos_before_adding_any() {
        let reg = MemoryRegistry::default();
        let svc = ManageRepos::new(reg.clone(), FakeBrowser::new(&["a", "b", "c"])).with_max_repos(2);

        let err = svc.import_many(&["/repos/a".into(), "/repos/nope".into()]).await.unwrap_err();
        assert!(matches!(err, ManageError::NotGitRoot(_)));
        assert!(svc.list().await.unwrap().is_empty(), "invalid second path must not import first");

        let err = svc.import_many(&["/repos/a".into(), "/repos/b".into(), "/repos/c".into()]).await.unwrap_err();
        assert!(matches!(err, ManageError::TooManyRepos(2)));
        assert!(svc.list().await.unwrap().is_empty(), "exceeding max_repos must not partially import");

        let added = svc.import_many(&["/repos/a".into(), "/repos/b".into()]).await.unwrap();
        assert_eq!(added.len(), 2);
        assert_eq!(MAX_IMPORTED_REPOS, 200);
    }
}

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::Notify;

use crate::domain::{AuthStatus, CliError, CliKind, DownloadProgress, Platform, ReleaseManifest, VersionPolicy};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedCli {
    pub cli: CliKind,
    pub version: String,
    pub binary_path: PathBuf,
    pub extra_env: Vec<(String, String)>,
    pub external: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledVersion {
    pub version: String,
    pub binary_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadOutcome {
    pub staged_binary: PathBuf,
    pub staging_dir: PathBuf,
    pub bytes_downloaded: u64,
}

#[derive(Clone, Default)]
pub struct CancelSignal {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CancelSignal {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        let notified = self.notify.notified();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }
}

pub type ProgressSink = Arc<dyn Fn(DownloadProgress) + Send + Sync>;

pub trait CliPathProvider: Send + Sync {
    fn resolve(&self, cli: CliKind) -> Result<PinnedCli, CliError>;

    fn is_ready(&self, cli: CliKind) -> bool {
        self.resolve(cli).is_ok()
    }
}

pub trait CliConfigProvider: Send + Sync {
    fn version_policy(&self, cli: CliKind) -> VersionPolicy;
    fn external_override(&self, cli: CliKind) -> Option<PathBuf>;
}

pub trait ActivityProbe: Send + Sync {
    fn active_runs(&self) -> usize;

    fn is_idle(&self) -> bool {
        self.active_runs() == 0
    }

    fn is_cli_in_use(&self, _cli: CliKind) -> bool {
        !self.is_idle()
    }
}

pub trait ManifestFetcher: Send + Sync {
    fn fetch<'a>(
        &'a self,
        cli: CliKind,
        platform: Platform,
        policy: &'a VersionPolicy,
    ) -> BoxFuture<'a, Result<ReleaseManifest, CliError>>;
}

pub trait ArtifactDownloader: Send + Sync {
    fn download<'a>(
        &'a self,
        manifest: &'a ReleaseManifest,
        staging_dir: &'a Path,
        progress: ProgressSink,
        cancel: CancelSignal,
    ) -> BoxFuture<'a, Result<DownloadOutcome, CliError>>;
}

pub trait CliStore: Send + Sync {
    fn root_dir(&self) -> &Path;
    fn recover(&self) -> Result<(), CliError>;
    fn current(&self, cli: CliKind) -> Result<Option<InstalledVersion>, CliError>;
    fn create_staging_dir(&self, cli: CliKind) -> Result<PathBuf, CliError>;
    fn cleanup_staging(&self, staging_dir: &Path);
    fn commit_version(&self, cli: CliKind, version: &str, staged_binary: &Path) -> Result<InstalledVersion, CliError>;
    fn prune_old_versions(&self, cli: CliKind, keep_previous: usize) -> Result<usize, CliError>;
    fn remove_all(&self, cli: CliKind) -> Result<(), CliError>;
    fn available_disk_bytes(&self) -> Result<u64, CliError>;
}

pub trait SmokeChecker: Send + Sync {
    fn verify<'a>(&'a self, cli: CliKind, binary: &'a Path) -> BoxFuture<'a, Result<String, CliError>>;
    fn probe_version<'a>(&'a self, cli: CliKind, binary: &'a Path) -> BoxFuture<'a, Option<String>>;
}

pub trait AuthProbe: Send + Sync {
    fn check<'a>(&'a self, cli: CliKind, binary: Option<&'a Path>) -> BoxFuture<'a, AuthStatus>;
}

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use tokio::sync::watch;

use super::ports::{
    ActivityProbe, ArtifactDownloader, AuthProbe, CancelSignal, CliConfigProvider, CliPathProvider, CliStore,
    ManifestFetcher, PinnedCli, ProgressSink, SmokeChecker,
};
use crate::domain::{
    AuthStatus, CliError, CliKind, ComponentState, ComponentStatus, DownloadProgress, Platform, required_disk_bytes,
};

const KEEP_PREVIOUS_VERSIONS: usize = 1;
const AUTH_CACHE_TTL: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct RuntimeEntry {
    state: ComponentState,
    installed_version: Option<String>,
    available_version: Option<String>,
    progress: Option<DownloadProgress>,
    last_checked_at: Option<DateTime<Utc>>,
    last_error: Option<String>,
    cancel: Option<CancelSignal>,
    generation: u64,
}

impl Default for RuntimeEntry {
    fn default() -> Self {
        Self {
            state: ComponentState::Off,
            installed_version: None,
            available_version: None,
            progress: None,
            last_checked_at: None,
            last_error: None,
            cancel: None,
            generation: 0,
        }
    }
}

struct CachedAuth {
    binary: Option<PathBuf>,
    status: AuthStatus,
    checked_at: Instant,
}

struct CachedExternal {
    path: PathBuf,
    version: Option<String>,
}

pub struct CliManager {
    platform: Platform,
    store: Arc<dyn CliStore>,
    manifests: Arc<dyn ManifestFetcher>,
    downloader: Arc<dyn ArtifactDownloader>,
    smoke: Arc<dyn SmokeChecker>,
    auth: Arc<dyn AuthProbe>,
    config: Arc<dyn CliConfigProvider>,
    activity: Arc<dyn ActivityProbe>,
    entries: Mutex<HashMap<CliKind, RuntimeEntry>>,
    external_cache: Mutex<HashMap<CliKind, CachedExternal>>,
    auth_cache: Mutex<HashMap<CliKind, CachedAuth>>,
    auth_cache_ttl: Duration,
}

impl CliManager {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        platform: Platform,
        store: Arc<dyn CliStore>,
        manifests: Arc<dyn ManifestFetcher>,
        downloader: Arc<dyn ArtifactDownloader>,
        smoke: Arc<dyn SmokeChecker>,
        auth: Arc<dyn AuthProbe>,
        config: Arc<dyn CliConfigProvider>,
        activity: Arc<dyn ActivityProbe>,
    ) -> Arc<Self> {
        let _ = store.recover();
        let mut entries = HashMap::new();
        for cli in CliKind::ALL {
            let mut entry = RuntimeEntry::default();
            if let Ok(Some(installed)) = store.current(cli) {
                entry.state = ComponentState::Ready;
                entry.installed_version = Some(installed.version);
            }
            entries.insert(cli, entry);
        }
        Arc::new(Self {
            platform,
            store,
            manifests,
            downloader,
            smoke,
            auth,
            config,
            activity,
            entries: Mutex::new(entries),
            external_cache: Mutex::new(HashMap::new()),
            auth_cache: Mutex::new(HashMap::new()),
            auth_cache_ttl: AUTH_CACHE_TTL,
        })
    }

    fn lock_entries(&self) -> MutexGuard<'_, HashMap<CliKind, RuntimeEntry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_external(&self) -> MutexGuard<'_, HashMap<CliKind, CachedExternal>> {
        self.external_cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_auth(&self) -> MutexGuard<'_, HashMap<CliKind, CachedAuth>> {
        self.auth_cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn invalidate_auth(&self, cli: CliKind) {
        self.lock_auth().remove(&cli);
    }

    pub async fn warm_external_cache(&self) {
        for cli in CliKind::ALL {
            if let Some(path) = self.config.external_override(cli) {
                let _ = self.probe_external_cached(cli, &path).await;
            }
        }
    }

    async fn probe_external_cached(&self, cli: CliKind, path: &PathBuf) -> Option<String> {
        if let Some(cached) = self.lock_external().get(&cli)
            && &cached.path == path
        {
            return cached.version.clone();
        }
        let version = self.smoke.probe_version(cli, path).await;
        self.lock_external().insert(cli, CachedExternal { path: path.clone(), version: version.clone() });
        version
    }

    async fn check_auth_cached(&self, cli: CliKind, binary: Option<PathBuf>) -> AuthStatus {
        if let Some(cached) = self.lock_auth().get(&cli)
            && cached.binary == binary
            && cached.checked_at.elapsed() < self.auth_cache_ttl
        {
            return cached.status.clone();
        }
        let status = self.auth.check(cli, binary.as_deref()).await;
        self.lock_auth().insert(cli, CachedAuth { binary, status: status.clone(), checked_at: Instant::now() });
        status
    }

    pub async fn status_all(&self) -> Vec<ComponentStatus> {
        let mut out = Vec::with_capacity(CliKind::ALL.len());
        for cli in CliKind::ALL {
            out.push(self.status(cli).await);
        }
        out
    }

    pub async fn status(&self, cli: CliKind) -> ComponentStatus {
        let policy = self.config.version_policy(cli);
        if let Some(external_path) = self.config.external_override(cli) {
            let version = self.probe_external_cached(cli, &external_path).await;
            let auth = self.check_auth_cached(cli, Some(external_path.clone())).await;
            return ComponentStatus {
                id: cli,
                state: ComponentState::External,
                installed_version: version,
                available_version: None,
                external_path: Some(external_path.display().to_string()),
                policy,
                progress: None,
                auth,
                last_checked_at: None,
                last_error: None,
            };
        }
        self.lock_external().remove(&cli);
        let binary = self.store.current(cli).ok().flatten().map(|v| v.binary_path);
        let auth = self.check_auth_cached(cli, binary).await;
        let snapshot = self.lock_entries().get(&cli).cloned().unwrap_or_default();
        ComponentStatus {
            id: cli,
            state: snapshot.state,
            installed_version: snapshot.installed_version,
            available_version: snapshot.available_version,
            external_path: None,
            policy,
            progress: snapshot.progress,
            auth,
            last_checked_at: snapshot.last_checked_at,
            last_error: snapshot.last_error,
        }
    }

    pub fn install(self: &Arc<Self>, clis: &[CliKind]) -> Result<Vec<CliKind>, CliError> {
        let mut unique = Vec::with_capacity(clis.len());
        for &cli in clis {
            if !unique.contains(&cli) {
                unique.push(cli);
            }
        }
        for &cli in &unique {
            if self.config.external_override(cli).is_some() {
                return Err(CliError::ExternallyManaged(cli.to_string()));
            }
        }
        let mut started = Vec::new();
        for cli in unique {
            if let Some((cancel, generation)) = self.begin_transfer(cli, ComponentState::Downloading) {
                started.push(cli);
                let manager = Arc::clone(self);
                tokio::spawn(async move {
                    manager.run_transfer(cli, false, cancel, generation).await;
                });
            }
        }
        Ok(started)
    }

    pub async fn check_update(self: &Arc<Self>, cli: CliKind) -> Result<bool, CliError> {
        if self.config.external_override(cli).is_some() {
            return Err(CliError::ExternallyManaged(cli.to_string()));
        }
        let (state, installed) = {
            let guard = self.lock_entries();
            let entry = guard.get(&cli).cloned().unwrap_or_default();
            (entry.state, entry.installed_version)
        };
        if state.is_active_transfer() {
            return Ok(false);
        }
        if state != ComponentState::Ready {
            return Err(CliError::NotReady(cli.to_string()));
        }

        let policy = self.config.version_policy(cli);
        if !policy.allows_update() {
            self.record_checked(cli, installed.clone());
            self.try_prune_if_idle(cli);
            return Ok(false);
        }

        let manifest = self.manifests.fetch(cli, self.platform, &policy).await?;
        self.record_checked(cli, Some(manifest.version.clone()));

        if installed.as_deref() == Some(manifest.version.as_str()) {
            self.try_prune_if_idle(cli);
            return Ok(false);
        }

        if let Some((cancel, generation)) = self.begin_transfer(cli, ComponentState::Updating) {
            let manager = Arc::clone(self);
            tokio::spawn(async move {
                manager.run_transfer_with_manifest(cli, true, manifest, cancel, generation).await;
            });
            return Ok(true);
        }
        Ok(false)
    }

    pub fn cancel(&self, cli: CliKind) -> Result<(), CliError> {
        let mut guard = self.lock_entries();
        let entry = guard.entry(cli).or_default();
        if let Some(cancel) = entry.cancel.take() {
            cancel.cancel();
            entry.generation = entry.generation.wrapping_add(1);
            entry.progress = None;
            entry.state = if entry.installed_version.is_some() { ComponentState::Ready } else { ComponentState::Off };
        }
        Ok(())
    }

    pub fn remove(&self, cli: CliKind) -> Result<(), CliError> {
        if self.config.external_override(cli).is_some() {
            return Err(CliError::ExternallyManaged(cli.to_string()));
        }
        if self.activity.is_cli_in_use(cli) {
            return Err(CliError::InUse(cli.to_string()));
        }
        self.cancel(cli)?;
        self.store.remove_all(cli)?;
        self.invalidate_auth(cli);
        let mut guard = self.lock_entries();
        let entry = guard.entry(cli).or_default();
        entry.state = ComponentState::Off;
        entry.installed_version = None;
        entry.available_version = None;
        entry.progress = None;
        entry.last_error = None;
        entry.generation = entry.generation.wrapping_add(1);
        Ok(())
    }

    pub fn spawn_update_loop(
        self: Arc<Self>,
        interval: Duration,
        mut stop_rx: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            self.warm_external_cache().await;
            loop {
                for cli in CliKind::ALL {
                    if *stop_rx.borrow() {
                        return;
                    }
                    let _ = self.check_update(cli).await;
                }
                tokio::select! {
                    _ = tokio::time::sleep(interval) => {}
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            return;
                        }
                    }
                }
            }
        })
    }

    fn begin_transfer(&self, cli: CliKind, target: ComponentState) -> Option<(CancelSignal, u64)> {
        let mut guard = self.lock_entries();
        let entry = guard.entry(cli).or_default();
        match target {
            ComponentState::Downloading => {
                if entry.state.is_active_transfer() || entry.state == ComponentState::Ready {
                    return None;
                }
            }
            ComponentState::Updating => {
                if entry.state != ComponentState::Ready {
                    return None;
                }
            }
            _ => return None,
        }
        let cancel = CancelSignal::new();
        entry.generation = entry.generation.wrapping_add(1);
        let generation = entry.generation;
        entry.state = target;
        entry.progress = Some(DownloadProgress { downloaded_bytes: 0, total_bytes: None });
        entry.last_error = None;
        entry.cancel = Some(cancel.clone());
        Some((cancel, generation))
    }

    fn record_checked(&self, cli: CliKind, available: Option<String>) {
        let mut guard = self.lock_entries();
        let entry = guard.entry(cli).or_default();
        entry.last_checked_at = Some(Utc::now());
        if available.is_some() {
            entry.available_version = available;
        }
    }

    fn try_prune_if_idle(&self, cli: CliKind) {
        if self.activity.is_idle() {
            let _ = self.store.prune_old_versions(cli, KEEP_PREVIOUS_VERSIONS);
        }
    }

    async fn run_transfer(self: Arc<Self>, cli: CliKind, is_update: bool, cancel: CancelSignal, generation: u64) {
        let policy = self.config.version_policy(cli);
        let manifest = match self.manifests.fetch(cli, self.platform, &policy).await {
            Ok(m) => m,
            Err(err) => {
                self.finish_error(cli, is_update, generation, err);
                return;
            }
        };
        if cancel.is_cancelled() {
            return;
        }
        self.record_checked(cli, Some(manifest.version.clone()));
        self.run_transfer_with_manifest(cli, is_update, manifest, cancel, generation).await;
    }

    async fn run_transfer_with_manifest(
        self: Arc<Self>,
        cli: CliKind,
        is_update: bool,
        manifest: crate::domain::ReleaseManifest,
        cancel: CancelSignal,
        generation: u64,
    ) {
        let required = required_disk_bytes(manifest.expected_size);
        match self.store.available_disk_bytes() {
            Ok(available) if available < required => {
                self.finish_error(cli, is_update, generation, CliError::InsufficientDiskSpace { required, available });
                return;
            }
            Ok(_) => {}
            Err(err) => {
                self.finish_error(cli, is_update, generation, err);
                return;
            }
        }

        let staging_dir = match self.store.create_staging_dir(cli) {
            Ok(dir) => dir,
            Err(err) => {
                self.finish_error(cli, is_update, generation, err);
                return;
            }
        };

        let progress_sink: ProgressSink = {
            let manager = Arc::clone(&self);
            Arc::new(move |progress| {
                let mut guard = manager.lock_entries();
                if let Some(entry) = guard.get_mut(&cli)
                    && entry.generation == generation
                {
                    entry.progress = Some(progress);
                }
            })
        };

        let outcome = match self.downloader.download(&manifest, &staging_dir, progress_sink, cancel.clone()).await {
            Ok(outcome) => outcome,
            Err(CliError::Cancelled) => {
                self.store.cleanup_staging(&staging_dir);
                return;
            }
            Err(err) => {
                self.store.cleanup_staging(&staging_dir);
                self.finish_error(cli, is_update, generation, err);
                return;
            }
        };

        if cancel.is_cancelled() {
            self.store.cleanup_staging(&staging_dir);
            return;
        }

        self.set_verifying(cli, generation);

        if let Err(err) = self.smoke.verify(cli, &outcome.staged_binary).await {
            self.store.cleanup_staging(&staging_dir);
            self.finish_error(cli, is_update, generation, err);
            return;
        }

        let committed = self.commit_transfer(cli, &manifest.version, &outcome.staged_binary, generation);
        self.store.cleanup_staging(&staging_dir);
        match committed {
            Ok(true) => {
                self.invalidate_auth(cli);
                self.try_prune_if_idle(cli);
            }
            Ok(false) => {}
            Err(err) => self.finish_error(cli, is_update, generation, err),
        }
    }

    /// Holds the entries lock while the files move, so a cancel or remove lands either before the commit or after it.
    fn commit_transfer(
        &self,
        cli: CliKind,
        version: &str,
        staged_binary: &Path,
        generation: u64,
    ) -> Result<bool, CliError> {
        let mut guard = self.lock_entries();
        let Some(entry) = guard.get_mut(&cli).filter(|entry| entry.generation == generation) else {
            return Ok(false);
        };
        let installed = self.store.commit_version(cli, version, staged_binary)?;
        entry.state = ComponentState::Ready;
        entry.installed_version = Some(installed.version);
        entry.available_version = Some(version.to_string());
        entry.progress = None;
        entry.last_error = None;
        entry.cancel = None;
        Ok(true)
    }

    fn set_verifying(&self, cli: CliKind, generation: u64) {
        let mut guard = self.lock_entries();
        if let Some(entry) = guard.get_mut(&cli)
            && entry.generation == generation
        {
            entry.state = ComponentState::Verifying;
        }
    }

    fn finish_error(&self, cli: CliKind, is_update: bool, generation: u64, err: CliError) {
        let mut guard = self.lock_entries();
        if let Some(entry) = guard.get_mut(&cli)
            && entry.generation == generation
        {
            entry.progress = None;
            entry.cancel = None;
            entry.last_error = Some(err.to_string());
            entry.state = if is_update && entry.installed_version.is_some() {
                ComponentState::Ready
            } else {
                ComponentState::Error
            };
        }
    }
}

impl CliPathProvider for CliManager {
    fn resolve(&self, cli: CliKind) -> Result<PinnedCli, CliError> {
        let (env_k, env_v) = cli.self_update_disable_env();
        let extra_env = vec![(env_k.to_string(), env_v.to_string())];
        if let Some(external_path) = self.config.external_override(cli) {
            let version = self
                .lock_external()
                .get(&cli)
                .filter(|c| c.path == external_path)
                .and_then(|c| c.version.clone())
                .unwrap_or_else(|| "external".to_string());
            return Ok(PinnedCli { cli, version, binary_path: external_path, extra_env, external: true });
        }
        let installed = self.store.current(cli)?.ok_or_else(|| CliError::NotReady(cli.to_string()))?;
        Ok(PinnedCli {
            cli,
            version: installed.version,
            binary_path: installed.binary_path,
            extra_env,
            external: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;
    use crate::application::ports::{BoxFuture, DownloadOutcome, InstalledVersion};
    use crate::domain::{ArtifactFormat, AuthStatus, Checksum, ReleaseManifest, VersionPolicy};

    #[derive(Default)]
    struct FakeConfig {
        policies: Mutex<HashMap<CliKind, VersionPolicy>>,
        overrides: Mutex<HashMap<CliKind, PathBuf>>,
    }

    impl CliConfigProvider for FakeConfig {
        fn version_policy(&self, cli: CliKind) -> VersionPolicy {
            self.policies.lock().unwrap().get(&cli).cloned().unwrap_or(VersionPolicy::Auto)
        }
        fn external_override(&self, cli: CliKind) -> Option<PathBuf> {
            self.overrides.lock().unwrap().get(&cli).cloned()
        }
    }

    struct FakeActivity {
        running: AtomicUsize,
    }

    impl FakeActivity {
        fn new(running: usize) -> Arc<Self> {
            Arc::new(Self { running: AtomicUsize::new(running) })
        }
    }

    impl ActivityProbe for FakeActivity {
        fn active_runs(&self) -> usize {
            self.running.load(Ordering::SeqCst)
        }
    }

    struct FakeStore {
        root: PathBuf,
        current: Mutex<HashMap<CliKind, InstalledVersion>>,
        pruned: AtomicUsize,
        recovered: AtomicUsize,
        free_bytes: Mutex<u64>,
    }

    impl FakeStore {
        fn new(root: PathBuf) -> Arc<Self> {
            Arc::new(Self {
                root,
                current: Mutex::new(HashMap::new()),
                pruned: AtomicUsize::new(0),
                recovered: AtomicUsize::new(0),
                free_bytes: Mutex::new(10 * 1024 * 1024 * 1024),
            })
        }
    }

    impl CliStore for FakeStore {
        fn root_dir(&self) -> &Path {
            &self.root
        }
        fn recover(&self) -> Result<(), CliError> {
            self.recovered.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn current(&self, cli: CliKind) -> Result<Option<InstalledVersion>, CliError> {
            Ok(self.current.lock().unwrap().get(&cli).cloned())
        }
        fn create_staging_dir(&self, cli: CliKind) -> Result<PathBuf, CliError> {
            let dir = self.root.join(cli.as_str()).join(".tmp-test");
            std::fs::create_dir_all(&dir).map_err(|e| CliError::Io(e.to_string()))?;
            Ok(dir)
        }
        fn cleanup_staging(&self, staging_dir: &Path) {
            let _ = std::fs::remove_dir_all(staging_dir);
        }
        fn commit_version(
            &self,
            cli: CliKind,
            version: &str,
            staged_binary: &Path,
        ) -> Result<InstalledVersion, CliError> {
            let dest = self.root.join(cli.as_str()).join(version).join(cli.binary_name());
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| CliError::Io(e.to_string()))?;
            }
            std::fs::copy(staged_binary, &dest).map_err(|e| CliError::Io(e.to_string()))?;
            let installed = InstalledVersion { version: version.to_string(), binary_path: dest };
            self.current.lock().unwrap().insert(cli, installed.clone());
            Ok(installed)
        }
        fn prune_old_versions(&self, _cli: CliKind, _keep_previous: usize) -> Result<usize, CliError> {
            self.pruned.fetch_add(1, Ordering::SeqCst);
            Ok(0)
        }
        fn remove_all(&self, cli: CliKind) -> Result<(), CliError> {
            self.current.lock().unwrap().remove(&cli);
            Ok(())
        }
        fn available_disk_bytes(&self) -> Result<u64, CliError> {
            Ok(*self.free_bytes.lock().unwrap())
        }
    }

    struct FakeManifests {
        version: Mutex<String>,
    }

    impl FakeManifests {
        fn new(version: &str) -> Arc<Self> {
            Arc::new(Self { version: Mutex::new(version.to_string()) })
        }
    }

    impl ManifestFetcher for FakeManifests {
        fn fetch<'a>(
            &'a self,
            cli: CliKind,
            _platform: Platform,
            _policy: &'a VersionPolicy,
        ) -> BoxFuture<'a, Result<ReleaseManifest, CliError>> {
            let version = self.version.lock().unwrap().clone();
            Box::pin(async move {
                Ok(ReleaseManifest {
                    cli,
                    version,
                    download_url: "https://downloads.claude.ai/fake".to_string(),
                    checksum: Checksum::sha256("a".repeat(64))?,
                    expected_size: Some(128),
                    format: ArtifactFormat::RawBinary,
                })
            })
        }
    }

    struct FakeDownloader {
        delay_ms: u64,
        fail: AtomicBool,
    }

    impl FakeDownloader {
        fn new(delay_ms: u64) -> Arc<Self> {
            Arc::new(Self { delay_ms, fail: AtomicBool::new(false) })
        }
    }

    impl ArtifactDownloader for FakeDownloader {
        fn download<'a>(
            &'a self,
            manifest: &'a ReleaseManifest,
            staging_dir: &'a Path,
            progress: ProgressSink,
            cancel: CancelSignal,
        ) -> BoxFuture<'a, Result<DownloadOutcome, CliError>> {
            let delay_ms = self.delay_ms;
            let should_fail = self.fail.load(Ordering::SeqCst);
            Box::pin(async move {
                progress(DownloadProgress { downloaded_bytes: 32, total_bytes: Some(128) });
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
                if cancel.is_cancelled() {
                    return Err(CliError::Cancelled);
                }
                if should_fail {
                    return Err(CliError::DownloadFailed("boom".to_string()));
                }
                let bin = staging_dir.join(manifest.cli.binary_name());
                std::fs::write(&bin, b"fake-binary").map_err(|e| CliError::Io(e.to_string()))?;
                progress(DownloadProgress { downloaded_bytes: 128, total_bytes: Some(128) });
                Ok(DownloadOutcome {
                    staged_binary: bin,
                    staging_dir: staging_dir.to_path_buf(),
                    bytes_downloaded: 128,
                })
            })
        }
    }

    struct FakeSmoke {
        fail: AtomicBool,
        probe_calls: AtomicUsize,
        probed_version: Mutex<Option<String>>,
    }

    impl FakeSmoke {
        fn new(fail: bool) -> Arc<Self> {
            Arc::new(Self {
                fail: AtomicBool::new(fail),
                probe_calls: AtomicUsize::new(0),
                probed_version: Mutex::new(Some("9.9.9".to_string())),
            })
        }
    }

    impl SmokeChecker for FakeSmoke {
        fn verify<'a>(&'a self, _cli: CliKind, _binary: &'a Path) -> BoxFuture<'a, Result<String, CliError>> {
            let fail = self.fail.load(Ordering::SeqCst);
            Box::pin(async move {
                if fail {
                    Err(CliError::SmokeCheckFailed("missing --json-schema".to_string()))
                } else {
                    Ok("1.0.0".to_string())
                }
            })
        }

        fn probe_version<'a>(&'a self, _cli: CliKind, _binary: &'a Path) -> BoxFuture<'a, Option<String>> {
            self.probe_calls.fetch_add(1, Ordering::SeqCst);
            let ver = self.probed_version.lock().unwrap().clone();
            Box::pin(async move { ver })
        }
    }

    struct FakeAuth {
        calls: AtomicUsize,
    }

    impl FakeAuth {
        fn new() -> Arc<Self> {
            Arc::new(Self { calls: AtomicUsize::new(0) })
        }
    }

    impl AuthProbe for FakeAuth {
        fn check<'a>(&'a self, _cli: CliKind, _binary: Option<&'a Path>) -> BoxFuture<'a, AuthStatus> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { AuthStatus::ready("ok") })
        }
    }

    async fn wait_until_idle(manager: &CliManager, cli: CliKind) {
        for _ in 0..100 {
            if !manager.status(cli).await.state.is_active_transfer() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {cli} transfer to settle");
    }

    #[tokio::test]
    async fn parallel_install_is_idempotent_deduped_and_resolves_pinned_path() {
        let dir = tempfile::tempdir().unwrap();
        let store = FakeStore::new(dir.path().to_path_buf());
        let manager = CliManager::new(
            Platform::LinuxX64,
            store.clone(),
            FakeManifests::new("2.1.114"),
            FakeDownloader::new(20),
            FakeSmoke::new(false),
            FakeAuth::new(),
            Arc::new(FakeConfig::default()),
            FakeActivity::new(0),
        );
        assert_eq!(store.recovered.load(Ordering::SeqCst), 1);

        let started = manager.install(&[CliKind::Claude, CliKind::Claude, CliKind::Agy]).unwrap();
        assert_eq!(started, vec![CliKind::Claude, CliKind::Agy]);
        let second = manager.install(&[CliKind::Claude]).unwrap();
        assert!(second.is_empty(), "second install while downloading must be a no-op");

        wait_until_idle(&manager, CliKind::Claude).await;
        wait_until_idle(&manager, CliKind::Agy).await;

        let claude = manager.status(CliKind::Claude).await;
        assert_eq!(claude.state, ComponentState::Ready);
        assert_eq!(claude.installed_version.as_deref(), Some("2.1.114"));

        let pinned = manager.resolve(CliKind::Claude).unwrap();
        assert_eq!(pinned.version, "2.1.114");
        assert!(pinned.binary_path.to_string_lossy().contains("2.1.114"));
        assert_eq!(pinned.extra_env, vec![("DISABLE_AUTOUPDATER".to_string(), "1".to_string())]);
    }

    #[tokio::test]
    async fn install_validates_all_entries_before_spawning_any() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Arc::new(FakeConfig::default());
        cfg.overrides.lock().unwrap().insert(CliKind::Agy, PathBuf::from("/opt/agy"));
        let manager = CliManager::new(
            Platform::LinuxX64,
            FakeStore::new(dir.path().to_path_buf()),
            FakeManifests::new("2.1.114"),
            FakeDownloader::new(50),
            FakeSmoke::new(false),
            FakeAuth::new(),
            cfg,
            FakeActivity::new(0),
        );

        let err = manager.install(&[CliKind::Claude, CliKind::Agy]).unwrap_err();
        assert!(matches!(err, CliError::ExternallyManaged(_)));
        assert_eq!(manager.status(CliKind::Claude).await.state, ComponentState::Off);
    }

    #[tokio::test]
    async fn cancel_during_download_returns_component_to_off() {
        let dir = tempfile::tempdir().unwrap();
        let manager = CliManager::new(
            Platform::LinuxX64,
            FakeStore::new(dir.path().to_path_buf()),
            FakeManifests::new("2.1.114"),
            FakeDownloader::new(150),
            FakeSmoke::new(false),
            FakeAuth::new(),
            Arc::new(FakeConfig::default()),
            FakeActivity::new(0),
        );

        manager.install(&[CliKind::Claude]).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        manager.cancel(CliKind::Claude).unwrap();
        assert_eq!(manager.status(CliKind::Claude).await.state, ComponentState::Off);
    }

    #[tokio::test]
    async fn an_install_that_finishes_after_a_remove_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let store = FakeStore::new(dir.path().to_path_buf());
        let manager = CliManager::new(
            Platform::LinuxX64,
            store.clone(),
            FakeManifests::new("2.1.114"),
            FakeDownloader::new(0),
            FakeSmoke::new(false),
            FakeAuth::new(),
            Arc::new(FakeConfig::default()),
            FakeActivity::new(0),
        );
        let staged = dir.path().join("staged");
        std::fs::write(&staged, b"fake-binary").unwrap();

        let (_, generation) = manager.begin_transfer(CliKind::Claude, ComponentState::Downloading).unwrap();
        manager.remove(CliKind::Claude).unwrap();
        assert!(!manager.commit_transfer(CliKind::Claude, "2.1.114", &staged, generation).unwrap());
        assert!(store.current(CliKind::Claude).unwrap().is_none());
        assert_eq!(manager.status(CliKind::Claude).await.state, ComponentState::Off);

        let (_, generation) = manager.begin_transfer(CliKind::Claude, ComponentState::Downloading).unwrap();
        assert!(manager.commit_transfer(CliKind::Claude, "2.1.114", &staged, generation).unwrap());
        assert_eq!(manager.status(CliKind::Claude).await.state, ComponentState::Ready);
    }

    #[tokio::test]
    async fn failed_update_smoke_check_preserves_previous_ready_version() {
        let dir = tempfile::tempdir().unwrap();
        let store = FakeStore::new(dir.path().to_path_buf());
        let manifests = FakeManifests::new("2.1.114");
        let smoke = FakeSmoke::new(false);
        let manager = CliManager::new(
            Platform::LinuxX64,
            store,
            manifests.clone(),
            FakeDownloader::new(0),
            smoke.clone(),
            FakeAuth::new(),
            Arc::new(FakeConfig::default()),
            FakeActivity::new(0),
        );

        manager.install(&[CliKind::Claude]).unwrap();
        wait_until_idle(&manager, CliKind::Claude).await;
        assert_eq!(manager.status(CliKind::Claude).await.installed_version.as_deref(), Some("2.1.114"));

        *manifests.version.lock().unwrap() = "2.1.115".to_string();
        smoke.fail.store(true, Ordering::SeqCst);
        let started = manager.check_update(CliKind::Claude).await.unwrap();
        assert!(started);
        wait_until_idle(&manager, CliKind::Claude).await;

        let status = manager.status(CliKind::Claude).await;
        assert_eq!(status.state, ComponentState::Ready);
        assert_eq!(status.installed_version.as_deref(), Some("2.1.114"));
        assert!(status.last_error.as_deref().unwrap_or("").contains("smoke check failed"));
    }

    #[tokio::test]
    async fn remove_refuses_while_runs_active_and_pruning_skips_when_busy() {
        let dir = tempfile::tempdir().unwrap();
        let store = FakeStore::new(dir.path().to_path_buf());
        let activity = FakeActivity::new(1);
        let manager = CliManager::new(
            Platform::LinuxX64,
            store.clone(),
            FakeManifests::new("2.1.114"),
            FakeDownloader::new(0),
            FakeSmoke::new(false),
            FakeAuth::new(),
            Arc::new(FakeConfig::default()),
            activity.clone(),
        );

        manager.install(&[CliKind::Claude]).unwrap();
        wait_until_idle(&manager, CliKind::Claude).await;
        assert_eq!(store.pruned.load(Ordering::SeqCst), 0, "must not prune while runs active");
        assert!(matches!(manager.remove(CliKind::Claude), Err(CliError::InUse(_))));

        activity.running.store(0, Ordering::SeqCst);
        manager.remove(CliKind::Claude).unwrap();
        assert_eq!(manager.status(CliKind::Claude).await.state, ComponentState::Off);
    }

    #[tokio::test]
    async fn external_override_caches_probed_version_and_feeds_resolve() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Arc::new(FakeConfig::default());
        cfg.overrides.lock().unwrap().insert(CliKind::Claude, PathBuf::from("/opt/custom/claude"));
        let smoke = FakeSmoke::new(false);
        let manager = CliManager::new(
            Platform::LinuxX64,
            FakeStore::new(dir.path().to_path_buf()),
            FakeManifests::new("2.1.114"),
            FakeDownloader::new(0),
            smoke.clone(),
            FakeAuth::new(),
            cfg.clone(),
            FakeActivity::new(0),
        );

        let status1 = manager.status(CliKind::Claude).await;
        let status2 = manager.status(CliKind::Claude).await;
        assert_eq!(status1.state, ComponentState::External);
        assert_eq!(status1.external_path.as_deref(), Some("/opt/custom/claude"));
        assert_eq!(status1.installed_version.as_deref(), Some("9.9.9"));
        assert_eq!(status2.installed_version.as_deref(), Some("9.9.9"));
        assert_eq!(smoke.probe_calls.load(Ordering::SeqCst), 1, "external version must be cached across polls");

        let pinned = manager.resolve(CliKind::Claude).unwrap();
        assert!(pinned.external);
        assert_eq!(pinned.version, "9.9.9");
        assert_eq!(pinned.binary_path, PathBuf::from("/opt/custom/claude"));

        *smoke.probed_version.lock().unwrap() = None;
        cfg.overrides.lock().unwrap().insert(CliKind::Claude, PathBuf::from("/opt/other/claude"));
        let status3 = manager.status(CliKind::Claude).await;
        assert_eq!(smoke.probe_calls.load(Ordering::SeqCst), 2, "override change must re-probe");
        assert!(status3.installed_version.is_none());
        assert_eq!(manager.resolve(CliKind::Claude).unwrap().version, "external");
    }

    #[tokio::test]
    async fn auth_probe_is_cached_and_invalidated_on_install_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let auth = FakeAuth::new();
        let manager = CliManager::new(
            Platform::LinuxX64,
            FakeStore::new(dir.path().to_path_buf()),
            FakeManifests::new("2.1.114"),
            FakeDownloader::new(0),
            FakeSmoke::new(false),
            auth.clone(),
            Arc::new(FakeConfig::default()),
            FakeActivity::new(0),
        );

        let _ = manager.status(CliKind::Agy).await;
        let _ = manager.status(CliKind::Agy).await;
        assert_eq!(auth.calls.load(Ordering::SeqCst), 1);

        manager.install(&[CliKind::Agy]).unwrap();
        wait_until_idle(&manager, CliKind::Agy).await;
        let _ = manager.status(CliKind::Agy).await;
        assert_eq!(auth.calls.load(Ordering::SeqCst), 2);

        manager.remove(CliKind::Agy).unwrap();
        let _ = manager.status(CliKind::Agy).await;
        assert_eq!(auth.calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn frozen_agy_policy_skips_updates() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Arc::new(FakeConfig::default());
        let manifests = FakeManifests::new("1.0.0");
        let manager = CliManager::new(
            Platform::LinuxX64,
            FakeStore::new(dir.path().to_path_buf()),
            manifests.clone(),
            FakeDownloader::new(0),
            FakeSmoke::new(false),
            FakeAuth::new(),
            cfg.clone(),
            FakeActivity::new(0),
        );

        manager.install(&[CliKind::Agy]).unwrap();
        wait_until_idle(&manager, CliKind::Agy).await;

        cfg.policies.lock().unwrap().insert(CliKind::Agy, VersionPolicy::Frozen);
        *manifests.version.lock().unwrap() = "2.0.0".to_string();
        assert!(!manager.check_update(CliKind::Agy).await.unwrap());
        assert_eq!(manager.status(CliKind::Agy).await.installed_version.as_deref(), Some("1.0.0"));
    }

    #[tokio::test]
    async fn insufficient_disk_space_transitions_to_error() {
        let dir = tempfile::tempdir().unwrap();
        let store = FakeStore::new(dir.path().to_path_buf());
        *store.free_bytes.lock().unwrap() = 10;
        let manager = CliManager::new(
            Platform::LinuxX64,
            store,
            FakeManifests::new("2.1.114"),
            FakeDownloader::new(0),
            FakeSmoke::new(false),
            FakeAuth::new(),
            Arc::new(FakeConfig::default()),
            FakeActivity::new(0),
        );

        manager.install(&[CliKind::Claude]).unwrap();
        wait_until_idle(&manager, CliKind::Claude).await;
        let status = manager.status(CliKind::Claude).await;
        assert_eq!(status.state, ComponentState::Error);
        assert!(status.last_error.as_deref().unwrap_or("").contains("insufficient disk space"));
    }
}

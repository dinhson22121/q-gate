use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use reqwest::StatusCode;
use tokio::net::TcpListener;

use super::{ClisApiState, REQUEST_HEADER_VALUE, router};
use crate::application::{
    ActivityProbe, ArtifactDownloader, AuthProbe, BoxFuture, CancelSignal, CliConfigProvider, CliManager,
    DownloadOutcome, ManifestFetcher, ProgressSink, SmokeChecker,
};
use crate::domain::{
    ArtifactFormat, AuthStatus, Checksum, CliError, CliKind, Platform, ReleaseManifest, VersionPolicy,
};
use crate::infrastructure::FsCliStore;
use qgate_web::{ApiToken, REQUEST_HEADER, TOKEN_HEADER};

struct StubConfig;
impl CliConfigProvider for StubConfig {
    fn version_policy(&self, _cli: CliKind) -> VersionPolicy {
        VersionPolicy::Auto
    }
    fn external_override(&self, _cli: CliKind) -> Option<PathBuf> {
        None
    }
}

struct StubActivity(AtomicUsize);
impl ActivityProbe for StubActivity {
    fn active_runs(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

struct StubManifests(Mutex<String>);
impl ManifestFetcher for StubManifests {
    fn fetch<'a>(
        &'a self,
        cli: CliKind,
        _platform: Platform,
        _policy: &'a VersionPolicy,
    ) -> BoxFuture<'a, Result<ReleaseManifest, CliError>> {
        let ver = self.0.lock().unwrap().clone();
        Box::pin(async move {
            Ok(ReleaseManifest {
                cli,
                version: ver,
                download_url: "https://downloads.claude.ai/fake".to_string(),
                checksum: Checksum::sha256("a".repeat(64))?,
                expected_size: Some(16),
                format: ArtifactFormat::RawBinary,
            })
        })
    }
}

struct StubDownloader;
impl ArtifactDownloader for StubDownloader {
    fn download<'a>(
        &'a self,
        manifest: &'a ReleaseManifest,
        staging_dir: &'a Path,
        _progress: ProgressSink,
        _cancel: CancelSignal,
    ) -> BoxFuture<'a, Result<DownloadOutcome, CliError>> {
        Box::pin(async move {
            let bin = staging_dir.join(manifest.cli.binary_name());
            std::fs::write(&bin, b"ok").map_err(|e| CliError::Io(e.to_string()))?;
            Ok(DownloadOutcome { staged_binary: bin, staging_dir: staging_dir.to_path_buf(), bytes_downloaded: 2 })
        })
    }
}

struct StubSmoke;
impl SmokeChecker for StubSmoke {
    fn verify<'a>(&'a self, _cli: CliKind, _binary: &'a Path) -> BoxFuture<'a, Result<String, CliError>> {
        Box::pin(async move { Ok("1.0.0".to_string()) })
    }
    fn probe_version<'a>(&'a self, _cli: CliKind, _binary: &'a Path) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move { Some("1.0.0".to_string()) })
    }
}

struct StubAuth;
impl AuthProbe for StubAuth {
    fn check<'a>(&'a self, _cli: CliKind, _binary: Option<&'a Path>) -> BoxFuture<'a, AuthStatus> {
        Box::pin(async move { AuthStatus::ready("ok") })
    }
}

async fn spawn_test_server(activity: Arc<StubActivity>) -> (String, ApiToken, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let manager = CliManager::new(
        Platform::LinuxX64,
        Arc::new(FsCliStore::new(dir.path().join("clis"))),
        Arc::new(StubManifests(Mutex::new("2.1.114".to_string()))),
        Arc::new(StubDownloader),
        Arc::new(StubSmoke),
        Arc::new(StubAuth),
        Arc::new(StubConfig),
        activity,
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = ApiToken::generate().unwrap();
    let state = ClisApiState::new(manager, vec!["127.0.0.1".to_string()], token.clone());
    let app = router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), token, dir)
}

#[tokio::test]
async fn mutation_guard_rejects_unauthenticated_post() {
    let (base, _token, _dir) = spawn_test_server(Arc::new(StubActivity(AtomicUsize::new(0)))).await;
    let client = reqwest::Client::new();
    let res = client
        .post(format!("{base}/api/clis/install"))
        .json(&serde_json::json!({ "clis": ["claude"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn list_install_check_update_and_remove_conflict_when_active() {
    let activity = Arc::new(StubActivity(AtomicUsize::new(0)));
    let (base, token, _dir) = spawn_test_server(activity.clone()).await;
    let client = reqwest::Client::new();

    let res = client.get(format!("{base}/api/clis")).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let res = client
        .post(format!("{base}/api/clis/install"))
        .header("origin", &base)
        .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
        .header(TOKEN_HEADER, token.expose())
        .json(&serde_json::json!({ "clis": ["claude"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::ACCEPTED);

    tokio::time::sleep(std::time::Duration::from_millis(40)).await;

    let res = client
        .post(format!("{base}/api/clis/claude/check-update"))
        .header("origin", &base)
        .header("content-type", "application/json")
        .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
        .header(TOKEN_HEADER, token.expose())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    activity.0.store(1, Ordering::SeqCst);
    let res = client
        .delete(format!("{base}/api/clis/claude"))
        .header("origin", &base)
        .header("content-type", "application/json")
        .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
        .header(TOKEN_HEADER, token.expose())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CONFLICT);

    activity.0.store(0, Ordering::SeqCst);
    let res = client
        .delete(format!("{base}/api/clis/claude"))
        .header("origin", &base)
        .header("content-type", "application/json")
        .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
        .header(TOKEN_HEADER, token.expose())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let text = res.text().await.unwrap();
    assert!(text.contains("\"state\":\"off\""));
}

#[tokio::test]
async fn unknown_cli_returns_404_and_empty_install_returns_400() {
    let (base, token, _dir) = spawn_test_server(Arc::new(StubActivity(AtomicUsize::new(0)))).await;
    let client = reqwest::Client::new();

    let res = client
        .post(format!("{base}/api/clis/install"))
        .header("origin", &base)
        .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
        .header(TOKEN_HEADER, token.expose())
        .json(&serde_json::json!({ "clis": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);

    let res = client
        .delete(format!("{base}/api/clis/unknown"))
        .header("origin", &base)
        .header("content-type", "application/json")
        .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
        .header(TOKEN_HEADER, token.expose())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

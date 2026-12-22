use std::path::PathBuf;

use chrono::Utc;
use reqwest::StatusCode;
use serde_json::Value;
use tokio::net::TcpListener;

use super::*;
use crate::application::StartRun;
use crate::infrastructure::{FsEvidenceFolder, SqliteRunStore};

struct Server {
    base: String,
    runs: Arc<RecordRuns>,
    _dir: tempfile::TempDir,
}

async fn start(evidence: Option<PathBuf>) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let root = evidence.unwrap_or_else(|| dir.path().join("evidence"));
    let store = Arc::new(SqliteRunStore::open(dir.path().join("qgate.db")).unwrap());
    let folder = Arc::new(FsEvidenceFolder::new(root, Some("/home/me/.qgate/evidence".into())));
    let runs = Arc::new(RecordRuns::new(store, folder));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = runs_router(RunsApiState::new(runs.clone()));
    tokio::spawn(async move { axum::serve(listener, app).await });
    Server { base, runs, _dir: dir }
}

async fn get_json(server: &Server, path: &str) -> (StatusCode, Value) {
    let response = reqwest::get(format!("{}{path}", server.base)).await.unwrap();
    let status = response.status();
    (status, response.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn storage_reports_a_missing_mount_with_guidance() {
    let server = start(None).await;
    let (status, body) = get_json(&server, "/api/evidence/storage").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!((body["status"].as_str(), body["ready"].as_bool()), (Some("missing"), Some(false)));
    assert!(body["message"].as_str().unwrap().contains("PLAYWRIGHT_EVIDENCE_PATH"));
    assert_eq!(body["host_path"], "/home/me/.qgate/evidence");
}

#[tokio::test]
async fn runs_are_listed_and_shown() {
    let evidence = tempfile::tempdir().unwrap();
    let server = start(Some(evidence.path().to_path_buf())).await;
    let request = StartRun { ticket: "SHOP-12".into(), environment: "dev".into(), parts: vec!["E2E".into()] };
    let run = server.runs.start(request, Utc::now()).unwrap();

    let (status, listed) = get_json(&server, "/api/evidence/runs?limit=5").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed[0]["ticket"], "SHOP-12");
    assert_eq!(listed[0]["parts"][0]["label"], "E2E");

    let (status, shown) = get_json(&server, &format!("/api/evidence/runs/{}", run.id())).await;
    assert_eq!((status, shown["status"].as_str()), (StatusCode::OK, Some("running")));
    assert!(evidence.path().join(run.folder()).join("summary.json").is_file());
}

#[tokio::test]
async fn bad_ids_and_unknown_runs_are_rejected() {
    let server = start(None).await;
    assert_eq!(get_json(&server, "/api/evidence/runs/abc").await.0, StatusCode::BAD_REQUEST);
    let (status, body) = get_json(&server, "/api/evidence/runs/42").await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::NOT_FOUND, Some("evidence run not found")));
    assert_eq!(get_json(&server, "/api/evidence/runs?limit=x").await.0, StatusCode::BAD_REQUEST);
}

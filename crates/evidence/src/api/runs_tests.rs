use std::path::PathBuf;

use chrono::Utc;
use reqwest::StatusCode;
use serde_json::Value;
use tokio::net::TcpListener;

use super::*;
use crate::application::StartRun;
use crate::domain::run::PartOutcome;
use crate::infrastructure::{FsEvidenceFolder, SqliteRunStore};

struct Server {
    base: String,
    runs: Arc<RecordRuns>,
    token: ApiToken,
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
    let token = ApiToken::generate().unwrap();
    let app = runs_router(RunsApiState::new(runs.clone(), &["127.0.0.1".to_string()], token.clone()));
    tokio::spawn(async move { axum::serve(listener, app).await });
    Server { base, runs, token, _dir: dir }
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
async fn starting_a_run_needs_the_token_and_a_small_body() {
    let server = start(None).await;
    let post = |body: String| {
        reqwest::Client::new()
            .post(format!("{}/api/evidence/runs", server.base))
            .header("content-type", "application/json")
            .header(qgate_web::REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .body(body)
    };
    let without_token = post("{}".into()).send().await.unwrap();
    assert_eq!(without_token.status(), StatusCode::UNAUTHORIZED);
    let large = post(" ".repeat(MAX_BODY_BYTES + 1));
    let too_large = large.header(qgate_web::TOKEN_HEADER, server.token.expose()).send().await.unwrap();
    assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn bad_ids_and_unknown_runs_are_rejected() {
    let server = start(None).await;
    assert_eq!(get_json(&server, "/api/evidence/runs/abc").await.0, StatusCode::BAD_REQUEST);
    let (status, body) = get_json(&server, "/api/evidence/runs/42").await;
    assert_eq!((status, body["error"].as_str()), (StatusCode::NOT_FOUND, Some("evidence run not found")));
    assert_eq!(get_json(&server, "/api/evidence/runs?limit=x").await.0, StatusCode::BAD_REQUEST);
}

async fn started_with_files(evidence: &tempfile::TempDir) -> (Server, i64) {
    let server = start(Some(evidence.path().to_path_buf())).await;
    let request = StartRun { ticket: "SHOP-12".into(), environment: "dev".into(), parts: vec!["SHOP-13".into()] };
    let run = server.runs.start(request, Utc::now()).unwrap();
    let output = tempfile::tempdir().unwrap();
    std::fs::write(output.path().join("01-open.png"), b"png-bytes").unwrap();
    std::fs::write(output.path().join("02-api.json"), br#"{"ok":true}"#).unwrap();
    std::fs::write(output.path().join("video.webm"), vec![7_u8; 200_000]).unwrap();
    std::fs::write(output.path().join("trace.zip"), b"zip-bytes").unwrap();
    std::fs::write(output.path().join("notes.txt"), b"skipped").unwrap();
    server.runs.record_part(run.id(), 0, PartOutcome::Passed, output.path()).unwrap();
    (server, run.id())
}

#[tokio::test]
async fn run_files_are_listed_per_part_with_outcome() {
    let evidence = tempfile::tempdir().unwrap();
    let (server, id) = started_with_files(&evidence).await;

    let (status, body) = get_json(&server, &format!("/api/evidence/runs/{id}/files")).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!((body[0]["label"].as_str(), body[0]["outcome"].as_str()), (Some("SHOP-13"), Some("passed")));
    let names: Vec<_> =
        body[0]["files"].as_array().unwrap().iter().map(|file| file["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["01-open.png", "02-api.json", "trace.zip", "video.webm"]);
    assert_eq!(body[0]["files"][3]["kind"], "webm");
    assert_eq!(body[0]["files"][3]["size"], 200_000);
}

#[tokio::test]
async fn an_allowed_file_streams_with_its_type_and_hardening_headers() {
    let evidence = tempfile::tempdir().unwrap();
    let (server, id) = started_with_files(&evidence).await;

    let png = reqwest::get(format!("{}/api/evidence/runs/{id}/files/SHOP-13/01-open.png", server.base)).await.unwrap();
    assert_eq!(png.status(), StatusCode::OK);
    assert_eq!(png.headers()["content-type"], "image/png");
    assert_eq!(png.headers()["x-content-type-options"], "nosniff");
    assert_eq!(png.headers()["content-disposition"], "inline; filename=\"01-open.png\"");
    assert_eq!(png.bytes().await.unwrap().as_ref(), b"png-bytes");

    let zip = reqwest::get(format!("{}/api/evidence/runs/{id}/files/SHOP-13/trace.zip", server.base)).await.unwrap();
    assert_eq!(zip.headers()["content-type"], "application/zip");
    assert_eq!(zip.headers()["content-disposition"], "attachment; filename=\"trace.zip\"");
    assert_eq!(zip.bytes().await.unwrap().as_ref(), b"zip-bytes");

    let json = reqwest::get(format!("{}/api/evidence/runs/{id}/files/SHOP-13/02-api.json", server.base)).await.unwrap();
    assert_eq!(json.headers()["content-type"], "application/json");
    assert!(json.headers()["content-disposition"].to_str().unwrap().starts_with("attachment"));
}

#[tokio::test]
async fn a_large_video_is_streamed_in_full() {
    let evidence = tempfile::tempdir().unwrap();
    let (server, id) = started_with_files(&evidence).await;

    let video = reqwest::get(format!("{}/api/evidence/runs/{id}/files/SHOP-13/video.webm", server.base)).await.unwrap();

    assert_eq!(video.headers()["content-type"], "video/webm");
    assert_eq!(video.headers()["content-length"], "200000");
    assert_eq!(video.bytes().await.unwrap().len(), 200_000);
}

#[tokio::test]
async fn unknown_parts_and_files_are_not_found_and_bad_names_are_rejected() {
    let evidence = tempfile::tempdir().unwrap();
    let (server, id) = started_with_files(&evidence).await;
    let base = format!("{}/api/evidence/runs/{id}/files", server.base);
    let status = |path: &str| {
        let url = format!("{base}{path}");
        async move { reqwest::get(url).await.unwrap().status() }
    };

    assert_eq!(status("/SHOP-99/01-open.png").await, StatusCode::NOT_FOUND);
    assert_eq!(status("/SHOP-13/absent.png").await, StatusCode::NOT_FOUND);
    assert_eq!(status("/SHOP-13/01-open.html").await, StatusCode::BAD_REQUEST);
    assert_eq!(status("/SHOP-13/..%2F..%2Fqgate.db").await, StatusCode::BAD_REQUEST);
    assert_eq!(status("/SHOP-13/.hidden.png").await, StatusCode::BAD_REQUEST);
    assert_eq!(status("/..%2F/01-open.png").await, StatusCode::NOT_FOUND);
    assert_eq!(
        reqwest::get(format!("{}/api/evidence/runs/9/files", server.base)).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        reqwest::get(format!("{}/api/evidence/runs/abc/files", server.base)).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(status("/SHOP-13/01-open.png").await, StatusCode::OK);
}

#[tokio::test]
async fn a_symlinked_file_inside_the_run_is_not_served() {
    let evidence = tempfile::tempdir().unwrap();
    let (server, id) = started_with_files(&evidence).await;
    let run_dir = evidence.path().join(server.runs.get(id).unwrap().folder());
    let secret = evidence.path().join("secret.txt");
    std::fs::write(&secret, b"secret").unwrap();
    std::os::unix::fs::symlink(&secret, run_dir.join("SHOP-13").join("leak.png")).unwrap();

    let response =
        reqwest::get(format!("{}/api/evidence/runs/{id}/files/SHOP-13/leak.png", server.base)).await.unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(!response.text().await.unwrap().contains("secret"));
}

#[tokio::test]
async fn the_run_page_is_served_without_external_resources_or_html_sinks() {
    let server = start(None).await;

    let response = reqwest::get(format!("{}/evidence/runs/1", server.base)).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let html = response.text().await.unwrap();
    for forbidden in [
        "://",
        "http",
        "@import",
        "<link",
        "src=",
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "eval(",
        "new Function",
        "javascript:",
    ] {
        assert!(!html.contains(forbidden), "page must not contain {forbidden}");
    }
    assert!(html.contains("/api/evidence/runs/") && html.contains("/files"));
}

#[tokio::test]
async fn the_run_page_offers_copy_buttons_and_step_results() {
    let server = start(None).await;

    let response = reqwest::get(format!("{}/evidence/runs/1", server.base)).await.unwrap();

    let html = response.text().await.unwrap();
    for required in [
        "Copy path",
        "Copy summary",
        "Relative to the folder of your compose.yml",
        "aria-live",
        "result.json",
        "const FETCH_TIMEOUT_MS = 10000;",
        "/api/evidence/storage",
    ] {
        assert!(html.contains(required), "run page must contain {required}");
    }
}

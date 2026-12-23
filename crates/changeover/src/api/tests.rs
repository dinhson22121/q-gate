use std::net::SocketAddr;
use std::sync::Arc;

use futures::future::BoxFuture;
use reqwest::StatusCode;
use reqwest::header::{CONTENT_TYPE, ORIGIN};
use serde_json::Value;
use tokio::net::TcpListener;

use super::*;
use crate::application::{AppliedChange, ChangeApplier, ChangeLimits, ChangeNotifier, ChangeoverService, RunActivity};
use crate::domain::Job;
use crate::infrastructure::SqliteJobStore;
use qgate_web::{REQUEST_HEADER, TOKEN_HEADER};

struct Ok1;

impl ChangeApplier for Ok1 {
    fn apply<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, Result<AppliedChange, String>> {
        Box::pin(async { Ok(AppliedChange::default()) })
    }
}

struct Quiet;

impl ChangeNotifier for Quiet {
    fn notify<'a>(&'a self, _title: &'a str, _body: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

struct Server {
    addr: SocketAddr,
    token: ApiToken,
    service: Arc<ChangeoverService>,
    activity: Arc<RunActivity>,
    client: reqwest::Client,
    _dir: tempfile::TempDir,
}

async fn start() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let activity = RunActivity::new();
    let service = Arc::new(ChangeoverService::new(
        Arc::new(SqliteJobStore::open(dir.path().join("qgate.db")).unwrap()),
        Arc::new(Ok1),
        Arc::new(Quiet),
        activity.clone(),
        Arc::new(|| chrono::Utc::now().timestamp()),
        Arc::new(|| ChangeLimits { drain_timeout_secs: 600, restart_cooldown_secs: 30 }),
    ));
    let token = ApiToken::generate().unwrap();
    let app =
        router(ChangeoverApiState::new(service.clone(), vec!["localhost".into(), "127.0.0.1".into()], token.clone()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server { addr, token, service, activity, client: reqwest::Client::new(), _dir: dir }
}

impl Server {
    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.client
            .post(format!("http://{}{path}", self.addr))
            .header(CONTENT_TYPE, "application/json")
            .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .header(ORIGIN, format!("http://localhost:{}", self.addr.port()))
            .header(TOKEN_HEADER, self.token.expose())
    }

    fn get(&self, path: &str, with_token: bool) -> reqwest::RequestBuilder {
        let request = self.client.get(format!("http://{}{path}", self.addr));
        if with_token { request.header(TOKEN_HEADER, self.token.expose()) } else { request }
    }
}

#[tokio::test]
async fn reads_need_the_token_and_mutations_need_the_full_guard() {
    let s = start().await;
    assert_eq!(s.get("/api/settings/changes/status", false).send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(s.get("/api/settings/changes/status", true).send().await.unwrap().status(), StatusCode::OK);

    let head = s.client.head(format!("http://{}/api/settings/changes/status", s.addr)).send().await.unwrap();
    assert_eq!(head.status(), StatusCode::UNAUTHORIZED);

    let no_token = s
        .client
        .post(format!("http://{}/api/settings/restart", s.addr))
        .header(CONTENT_TYPE, "application/json")
        .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
        .send()
        .await
        .unwrap();
    assert_eq!(no_token.status(), StatusCode::UNAUTHORIZED);
    let evil = s
        .client
        .post(format!("http://{}/api/settings/restart", s.addr))
        .header(CONTENT_TYPE, "application/json")
        .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
        .header(ORIGIN, "http://evil.example")
        .header(TOKEN_HEADER, s.token.expose())
        .send()
        .await
        .unwrap();
    assert_eq!(evil.status(), StatusCode::FORBIDDEN);
    let no_header = s
        .client
        .post(format!("http://{}/api/settings/restart", s.addr))
        .header(CONTENT_TYPE, "application/json")
        .header(TOKEN_HEADER, s.token.expose())
        .send()
        .await
        .unwrap();
    assert_eq!(no_header.status(), StatusCode::FORBIDDEN);
    assert!(s.service.status().unwrap().job.is_none(), "rejected requests queue nothing");
}

#[tokio::test]
async fn a_restart_is_queued_paused_cancellable_and_visible_in_status_and_history() {
    let s = start().await;
    let guard = s.activity.begin().await;
    let queued: Value = s.post("/api/settings/restart").send().await.unwrap().json().await.unwrap();
    assert_eq!((queued["kind"].as_str(), queued["status"].as_str()), (Some("restart"), Some("pending")));
    assert!(s.activity.is_paused());

    let again = s.post("/api/settings/restart").send().await.unwrap();
    assert_eq!(again.status(), StatusCode::CONFLICT);

    let status: Value = s.get("/api/settings/changes/status", true).send().await.unwrap().json().await.unwrap();
    assert_eq!((status["running"].as_u64(), status["job"]["status"].as_str()), (Some(1), Some("pending")));

    let cancelled: Value = s.post("/api/settings/changes/cancel").send().await.unwrap().json().await.unwrap();
    assert_eq!(cancelled["status"], "cancelled");
    assert!(!s.activity.is_paused());
    assert_eq!(s.post("/api/settings/changes/cancel").send().await.unwrap().status(), StatusCode::CONFLICT);

    let history: Value = s.get("/api/settings/changes/history", true).send().await.unwrap().json().await.unwrap();
    assert_eq!(history.as_array().unwrap().len(), 1);
    assert!(history[0].get("payload").is_none());
    drop(guard);
}

#[tokio::test]
async fn the_restart_cooldown_answers_429() {
    let s = start().await;
    s.post("/api/settings/restart").send().await.unwrap();
    s.service.tick().await.unwrap();
    let response = s.post("/api/settings/restart").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let body: Value = response.json().await.unwrap();
    assert!(body["error"].as_str().unwrap().contains("try again in"));
}

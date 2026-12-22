use std::path::Path;
use std::sync::Arc;

use axum::body::to_bytes;
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use reqwest::Method;
use serde_json::Value;
use tokio::net::TcpListener;

use super::*;
use crate::application::test_support::fixed_clock;
use crate::application::{
    BaseRepo, EvalError, LearnEnvironment, Learned, LearnedCaseStore, RuleCaseModel, RuleLearner,
};
use crate::infrastructure::FsRuleCaseStore;
use qgate_web::{REQUEST_HEADER, TOKEN_HEADER};

const REPO: &str = "/repos/shop";

struct NoRules;

impl RuleLearner for NoRules {
    fn learn<'a>(&'a self, _repo: &'a Path) -> BoxFuture<'a, Result<Learned, EvalError>> {
        Box::pin(async { Ok(Learned { cost_usd: 0.25, ..Learned::default() }) })
    }

    fn current<'a>(&'a self, _repo: &'a Path) -> BoxFuture<'a, Result<Learned, EvalError>> {
        Box::pin(async { Ok(Learned::default()) })
    }

    fn built_at<'a>(&'a self, _repo: &'a Path) -> BoxFuture<'a, Result<Option<DateTime<Utc>>, EvalError>> {
        Box::pin(async { Ok(None) })
    }
}

struct OneRepo(tempfile::TempDir);

impl LearnEnvironment for OneRepo {
    fn repos(&self) -> BoxFuture<'_, Result<Vec<BaseRepo>, EvalError>> {
        Box::pin(async { Ok(vec![BaseRepo { name: "shop".into(), path: REPO.into() }]) })
    }

    fn model(&self) -> Result<Arc<dyn RuleCaseModel>, EvalError> {
        Err(EvalError::Runner("no model".into()))
    }

    fn store(&self, repo_name: &str) -> Arc<dyn LearnedCaseStore> {
        Arc::new(FsRuleCaseStore::new(self.0.path(), repo_name))
    }

    fn is_automatic(&self) -> bool {
        false
    }
}

struct Server {
    base: String,
    token: ApiToken,
}

impl Server {
    async fn start() -> Self {
        let environment = Arc::new(OneRepo(tempfile::tempdir().unwrap()));
        let service = Arc::new(LearnFromRepo::new(Arc::new(NoRules), environment, fixed_clock()));
        let token = ApiToken::generate().unwrap();
        let state = LearnApiState::new(service, &["127.0.0.1".to_string()], token.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api/eval/learn", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, learn_router(state)).await });
        Self { base, token }
    }

    async fn get(&self, repo: &str) -> (StatusCode, Value) {
        let response = reqwest::get(format!("{}?repo={repo}", self.base)).await.unwrap();
        (response.status(), response.json().await.unwrap())
    }

    async fn post(&self, body: &str, token: &str) -> StatusCode {
        reqwest::Client::new()
            .request(Method::POST, &self.base)
            .header(CONTENT_TYPE, "application/json")
            .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .header(TOKEN_HEADER, token)
            .body(body.to_string())
            .send()
            .await
            .unwrap()
            .status()
    }
}

#[tokio::test]
async fn learning_runs_in_the_background_and_reports_its_cost() {
    let server = Server::start().await;
    let (status, before) = server.get(REPO).await;
    assert_eq!(status, StatusCode::OK);
    assert!(before["learned_at"].is_null() && before["step"].is_null());

    let body = format!("{{\"repo\":\"{REPO}\"}}");
    assert_eq!(server.post(&body, server.token.expose()).await, StatusCode::ACCEPTED);
    for _ in 0..200 {
        let (_, view) = server.get(REPO).await;
        if !view["learned_at"].is_null() {
            assert_eq!((&view["rules_cost_usd"], &view["cases"]), (&Value::from(0.25), &Value::from(0)));
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("learning never finished");
}

#[tokio::test]
async fn requests_need_the_token_a_known_repository_and_a_valid_body() {
    let server = Server::start().await;
    let token = server.token.expose();
    let body = format!("{{\"repo\":\"{REPO}\"}}");
    assert_eq!(server.post(&body, "wrong").await, StatusCode::UNAUTHORIZED);
    assert_eq!(server.post("{\"repo\":\"/etc\"}", token).await, StatusCode::NOT_FOUND);
    assert_eq!(server.post("{}", token).await, StatusCode::BAD_REQUEST);
    assert_eq!(server.get("/etc").await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn internal_failures_do_not_leak_details() {
    let response = ApiError::from(EvalError::Storage("secret path".into())).into_response();
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    assert!(!String::from_utf8_lossy(&body).contains("secret"));
}

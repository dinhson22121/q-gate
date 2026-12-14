use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use reqwest::StatusCode;
use serde_json::{Value, json as value};
use tokio::net::TcpListener;

use super::*;
use crate::application::test_support::{MemoryStore, fixed_clock, provenance, sample_run};
use crate::application::{
    BaseEnvironment, BaseModel, BaseRefreshConfig, BaseRefreshSettings, BaseRepo, BaseStore, EvalError, FailedBuilds,
    RefreshEvalBases, RepoModel,
};
use crate::infrastructure::{ClaudeBaseModel, FsBaseStore, GitCodebase};
use qgate_history::application::RunProvenance;
use qgate_llm::{FakeModel, LlmError};
use qgate_web::{REQUEST_HEADER, TOKEN_HEADER};

fn token() -> ApiToken {
    ApiToken::generate().unwrap()
}

/// One project in `root`; its model answers come from the given script.
struct FakeBases {
    root: PathBuf,
    model: Arc<FakeModel>,
}

impl BaseEnvironment for FakeBases {
    fn repos(&self) -> BoxFuture<'_, Result<Vec<BaseRepo>, EvalError>> {
        Box::pin(async { Ok(vec![BaseRepo { name: "shop".into(), path: self.root.join("repo") }]) })
    }

    fn base_branch(&self) -> String {
        "main".into()
    }

    fn model(&self) -> Result<Arc<dyn BaseModel>, EvalError> {
        Ok(Arc::new(ClaudeBaseModel::new(self.model.clone())))
    }

    fn store(&self, repo_name: &str) -> Arc<dyn BaseStore> {
        Arc::new(FsBaseStore::new(&self.root.join("bases"), repo_name))
    }
}

fn bases(root: PathBuf, replies: Vec<Result<Value, LlmError>>) -> Arc<EvalBaseService> {
    let model = Arc::new(FakeModel::new(replies));
    Arc::new(EvalBaseService::new(Arc::new(GitCodebase), Arc::new(FakeBases { root, model }), fixed_clock()))
}

struct ManualBuilds;

impl BaseRefreshConfig for ManualBuilds {
    fn current(&self) -> BaseRefreshSettings {
        BaseRefreshSettings { enabled: false, refresh_days: 7, max_sections: 12 }
    }
}

fn manual_builds() -> Arc<dyn BaseRefreshConfig> {
    Arc::new(ManualBuilds)
}

fn no_bases() -> Arc<EvalBaseService> {
    bases(PathBuf::from("/nowhere"), Vec::new())
}

struct FixedProvenance(RunProvenance);

impl CurrentProvenance for FixedProvenance {
    fn current<'a>(&'a self) -> BoxFuture<'a, RunProvenance> {
        Box::pin(async { self.0.clone() })
    }
}

struct FixedRepoModels(Vec<RepoModel>);

impl RepoModels for FixedRepoModels {
    fn list<'a>(&'a self) -> BoxFuture<'a, Vec<RepoModel>> {
        Box::pin(async { self.0.clone() })
    }
}

async fn serve(store: Arc<MemoryStore>, current: RunProvenance) -> String {
    serve_with(store, current, Vec::new()).await
}

async fn serve_with(store: Arc<MemoryStore>, current: RunProvenance, repo_models: Vec<RepoModel>) -> String {
    let state = EvalApiState::new(
        store,
        Arc::new(FixedProvenance(current)),
        Arc::new(FixedRepoModels(repo_models)),
        no_bases(),
        manual_builds(),
        &[],
        token(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router(state)).await });
    format!("http://{addr}")
}

async fn json(base: &str, path: &str) -> (StatusCode, Value) {
    let response = reqwest::get(format!("{base}{path}")).await.unwrap();
    (response.status(), response.json().await.unwrap())
}

fn two_runs() -> Arc<MemoryStore> {
    let store = Arc::new(MemoryStore::default());
    store.save(&sample_run(&[true, true])).unwrap();
    store.save(&sample_run(&[true, false])).unwrap();
    store
}

#[tokio::test]
async fn lists_runs_newest_first_with_a_regression_flag_and_summary() {
    let base = serve(two_runs(), provenance()).await;

    let (status, body) = json(&base, "/api/eval/runs").await;

    assert_eq!(status, StatusCode::OK);
    let runs = body["runs"].as_array().unwrap();
    assert_eq!(runs.iter().map(|r| r["id"].as_i64().unwrap()).collect::<Vec<_>>(), [2, 1]);
    assert_eq!(runs[0]["regression"], true);
    assert_eq!(runs[1]["regression"], false);
    assert_eq!(runs[0]["provenance"]["model"], "m");
    assert_eq!(runs[0]["summary"]["counts"]["fn"], 1);
    assert_eq!(runs[1]["summary"]["recall"], 1.0);
    assert!(runs[0].get("results").is_none(), "list items stay small");
}

#[tokio::test]
async fn limit_is_validated() {
    let base = serve(two_runs(), provenance()).await;

    assert_eq!(json(&base, "/api/eval/runs?limit=1").await.1["runs"].as_array().unwrap().len(), 1);
    let (status, body) = json(&base, "/api/eval/runs?limit=abc").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid limit");
}

#[tokio::test]
async fn a_run_has_full_metrics_results_and_a_comparison_to_the_previous_run() {
    let base = serve(two_runs(), provenance()).await;

    let (status, body) = json(&base, "/api/eval/runs/2").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], 2);
    assert_eq!(body["previous_id"], 1);
    assert_eq!(body["regression"], true);
    assert_eq!(body["comparison"]["regressed"], true);
    assert_eq!(body["comparison"]["lost_catches"][0]["case_id"], "a");
    assert_eq!(body["metrics"]["cases"][0]["case_id"], "a");
    assert_eq!(body["results"][0]["case_id"], "a");
    let (_, first) = json(&base, "/api/eval/runs/1").await;
    assert!(first["comparison"].is_null() && first["previous_id"].is_null());
}

#[tokio::test]
async fn unknown_runs_are_not_found() {
    let base = serve(two_runs(), provenance()).await;

    let (status, body) = json(&base, "/api/eval/runs/99").await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "not found");
    assert_eq!(reqwest::get(format!("{base}/api/eval/runs/abc")).await.unwrap().status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn status_says_whether_the_latest_eval_matches_the_current_setup() {
    let matching = serve(two_runs(), provenance()).await;
    let stale = serve(two_runs(), RunProvenance { prompt_hash: "new".into(), ..provenance() }).await;
    let empty = serve(Arc::new(MemoryStore::default()), provenance()).await;

    let (_, current) = json(&matching, "/api/eval/status").await;
    let (_, outdated) = json(&stale, "/api/eval/status").await;
    let (_, none) = json(&empty, "/api/eval/status").await;

    assert_eq!(current["matches_current"], true);
    assert_eq!(current["regression"], true);
    assert_eq!(current["latest"]["id"], 2);
    assert!(current["note"].is_null());
    assert_eq!(outdated["matches_current"], false);
    assert_eq!(outdated["note"], "no eval for the current model/prompt");
    assert_eq!(outdated["current_provenance"]["prompt_hash"], "new");
    assert!(none["latest"].is_null());
    assert_eq!(none["note"], "no eval has been run yet");
}

#[tokio::test]
async fn partial_runs_are_flagged_and_do_not_replace_the_latest_status_run() {
    let store = two_runs();
    store.save(&sample_run(&[true]).with_partial(true)).unwrap();
    let base = serve(store, provenance()).await;

    let (_, status) = json(&base, "/api/eval/status").await;
    let (_, runs) = json(&base, "/api/eval/runs").await;
    let (_, detail) = json(&base, "/api/eval/runs/3").await;

    assert_eq!(status["latest"]["id"], 2);
    assert_eq!(status["latest"]["partial"], false);
    assert_eq!(runs["runs"][0]["partial"], true);
    assert_eq!(runs["runs"][1]["partial"], false);
    assert_eq!(detail["previous_id"], 2);
}

#[tokio::test]
async fn status_lists_every_model_in_use_and_whether_it_has_an_eval() {
    let repo_models = vec![
        RepoModel { repo: "api".into(), model: "m".into() },
        RepoModel { repo: "web".into(), model: "opus".into() },
    ];
    let base = serve_with(two_runs(), provenance(), repo_models).await;

    let (_, body) = json(&base, "/api/eval/status").await;

    let models = body["models"].as_array().unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0]["model"], "m");
    assert_eq!(models[0]["repos"][0], "api");
    assert_eq!(models[0]["has_eval"], true);
    assert_eq!(models[0]["latest_eval_id"], 2);
    assert_eq!(models[1]["model"], "opus");
    assert_eq!(models[1]["has_eval"], false);
    assert!(models[1]["latest_eval_id"].is_null());
}

#[tokio::test]
async fn storage_failures_do_not_leak_details() {
    struct Broken;
    impl crate::application::EvalStore for Broken {
        fn save(&self, _: &crate::domain::run::EvalRun) -> Result<i64, EvalError> {
            Err(EvalError::Storage("secret path".into()))
        }
        fn get(&self, _: i64) -> Result<Option<crate::domain::run::EvalRun>, EvalError> {
            Err(EvalError::Storage("secret path".into()))
        }
        fn latest(&self) -> Result<Option<crate::domain::run::EvalRun>, EvalError> {
            Err(EvalError::Storage("secret path".into()))
        }
        fn latest_full_for(&self, _: &RunProvenance) -> Result<Option<crate::domain::run::EvalRun>, EvalError> {
            Err(EvalError::Storage("secret path".into()))
        }
        fn latest_full_with(&self, _: &str, _: &str) -> Result<Option<crate::domain::run::EvalRun>, EvalError> {
            Err(EvalError::Storage("secret path".into()))
        }
        fn latest_full(&self) -> Result<Option<crate::domain::run::EvalRun>, EvalError> {
            Err(EvalError::Storage("secret path".into()))
        }
        fn previous_full_to(&self, _: i64) -> Result<Option<crate::domain::run::EvalRun>, EvalError> {
            Err(EvalError::Storage("secret path".into()))
        }
        fn list(&self, _: u32) -> Result<Vec<crate::domain::run::EvalRun>, EvalError> {
            Err(EvalError::Storage("secret path".into()))
        }
    }
    let state = EvalApiState::new(
        Arc::new(Broken),
        Arc::new(FixedProvenance(provenance())),
        Arc::new(FixedRepoModels(Vec::new())),
        no_bases(),
        manual_builds(),
        &[],
        token(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router(state)).await });

    for path in ["/api/eval/runs", "/api/eval/runs/1", "/api/eval/status"] {
        let (status, body) = json(&base, path).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{path}");
        assert_eq!(body["error"], "internal error");
    }
}

#[tokio::test]
async fn the_page_is_served_and_has_no_external_resources_or_html_sinks() {
    let base = serve(two_runs(), provenance()).await;

    let response = reqwest::get(format!("{base}/eval")).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let html = response.text().await.unwrap();
    for forbidden in [
        "://",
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
        "__QGATE_TOKEN__",
    ] {
        assert!(!html.contains(forbidden), "page must not contain {forbidden}");
    }
    assert!(html.contains("/api/eval/status") && html.contains("qgate eval"));
}

fn git(repo: &Path, args: &[&str]) {
    let identity = ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"];
    let status = std::process::Command::new("git").args(identity).args(args).current_dir(repo).status().unwrap();
    assert!(status.success(), "git {args:?}");
}

fn git_project(root: &Path) {
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(repo.join("login.go"), "package app\ncheck(password)\n").unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
}

fn one_part_build() -> Vec<Result<Value, LlmError>> {
    vec![
        Ok(value!({ "parts": [{ "id": "login", "title": "Login", "files": ["login.go"], "context": [] }] })),
        Ok(value!({ "criteria": [
            { "text": "The password is checked", "expect": "met", "file": "login.go", "quote": "check(password)" }
        ] })),
        Ok(value!({ "judgments": [{ "number": 1, "reason": "r", "status": "met" }] })),
    ]
}

struct BaseServer {
    base: String,
    token: ApiToken,
    _dir: tempfile::TempDir,
}

impl BaseServer {
    async fn start(replies: Vec<Result<Value, LlmError>>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        git_project(dir.path());
        let token = token();
        let state = EvalApiState::new(
            two_runs(),
            Arc::new(FixedProvenance(provenance())),
            Arc::new(FixedRepoModels(Vec::new())),
            bases(dir.path().to_path_buf(), replies),
            manual_builds(),
            &["127.0.0.1".to_string()],
            token.clone(),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router(state)).await });
        Self { base: format!("http://{addr}"), token, _dir: dir }
    }

    fn build(&self, repo: &str, body: &str) -> reqwest::RequestBuilder {
        reqwest::Client::new()
            .post(format!("{}/api/eval/bases/{repo}/build", self.base))
            .header("content-type", "application/json")
            .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .header(TOKEN_HEADER, self.token.expose())
            .body(body.to_string())
    }

    async fn finished(&self) -> Value {
        for _ in 0..200 {
            let (_, view) = json(&self.base, "/api/eval/bases/shop").await;
            if view["building"] == false {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the build did not finish");
    }
}

#[tokio::test]
async fn the_button_builds_the_base_in_the_background_and_then_is_up_to_date() {
    let server = BaseServer::start(one_part_build()).await;
    let (_, before) = json(&server.base, "/api/eval/bases/shop").await;

    let started = server.build("shop", "{}").send().await.unwrap().status();
    let after = server.finished().await;

    assert_eq!(json(&server.base, "/api/eval/bases").await.1["repos"], value!(["shop"]));
    assert_eq!((before["checkpoint"].is_null(), before["source_files"].as_u64()), (true, Some(1)));
    assert_eq!(started, StatusCode::ACCEPTED);
    assert!(after["last_error"].is_null(), "{after}");
    assert_eq!(after["sections"][0]["case_id"], "shop-login");
    assert_eq!(after["sections"][0]["state"], "built");
    assert_eq!((after["pending"].as_u64(), after["new_files"].as_u64()), (Some(0), Some(0)));
    assert_eq!(after["last_summary"]["built"], 1);
    assert_eq!(after["auto_build"], false);
}

#[tokio::test]
async fn a_failed_build_is_shown_on_the_page() {
    let server = BaseServer::start(vec![Err(LlmError::Unavailable("down".into()))]).await;

    server.build("shop", "{}").send().await.unwrap();
    let view = server.finished().await;

    assert!(view["last_error"].as_str().unwrap().contains("down"));
    assert!(view["checkpoint"].is_null());
}

#[tokio::test]
async fn a_build_needs_the_page_token_a_known_project_and_a_valid_body() {
    let server = BaseServer::start(Vec::new()).await;

    let without_token = reqwest::Client::new()
        .post(format!("{}/api/eval/bases/shop/build", server.base))
        .header("content-type", "application/json")
        .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
        .body("{}")
        .send()
        .await
        .unwrap();

    assert_eq!(without_token.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(server.build("other", "{}").send().await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(server.build("shop", "{\"x\":1}").send().await.unwrap().status(), StatusCode::BAD_REQUEST);
    let page = reqwest::get(format!("{}/eval", server.base)).await.unwrap().text().await.unwrap();
    assert!(page.contains(server.token.expose()) && page.contains("base-build"));
}

struct AutomaticBuilds;

impl BaseRefreshConfig for AutomaticBuilds {
    fn current(&self) -> BaseRefreshSettings {
        BaseRefreshSettings { enabled: true, refresh_days: 7, max_sections: 12 }
    }
}

fn refresher(
    root: &Path,
    config: Arc<dyn BaseRefreshConfig>,
    replies: Vec<Result<Value, LlmError>>,
) -> RefreshEvalBases {
    RefreshEvalBases::new(bases(root.to_path_buf(), replies), config, fixed_clock(), Duration::from_secs(60))
}

#[tokio::test]
async fn automatic_builds_make_a_missing_base_once() {
    let dir = tempfile::tempdir().unwrap();
    git_project(dir.path());
    let refresher = refresher(dir.path(), Arc::new(AutomaticBuilds), one_part_build());
    let mut failed = FailedBuilds::new();

    assert_eq!(refresher.poll(&mut failed).await, ["shop"]);
    assert!(refresher.poll(&mut failed).await.is_empty());
}

#[tokio::test]
async fn nothing_is_built_while_automatic_builds_are_off() {
    let dir = tempfile::tempdir().unwrap();
    git_project(dir.path());

    let built = refresher(dir.path(), manual_builds(), Vec::new()).poll(&mut FailedBuilds::new()).await;

    assert!(built.is_empty());
}

#[tokio::test]
async fn a_failed_automatic_build_is_not_repeated_at_the_next_poll() {
    let dir = tempfile::tempdir().unwrap();
    git_project(dir.path());
    let one_failure = vec![Err(LlmError::Unavailable("limit".into()))];
    let refresher = refresher(dir.path(), Arc::new(AutomaticBuilds), one_failure);
    let mut failed = FailedBuilds::new();

    assert!(refresher.poll(&mut failed).await.is_empty());
    assert!(failed.contains_key("shop"));
    assert!(refresher.poll(&mut failed).await.is_empty());
}

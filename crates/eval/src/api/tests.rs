use std::sync::Arc;

use futures::future::BoxFuture;
use reqwest::StatusCode;
use serde_json::{Value, json as value};
use tokio::net::TcpListener;

use super::*;
use crate::application::test_support::{MemoryStore, fixed_clock, provenance, sample_run};
use crate::application::{EvalError, RepoModel};
use qgate_history::application::RunProvenance;

fn token() -> ApiToken {
    ApiToken::generate().unwrap()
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
        &[],
        token(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router(state)).await });

    for path in ["/api/eval/runs", "/api/eval/runs/1", "/api/eval/rules", "/api/eval/status"] {
        let (status, body) = json(&base, path).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{path}");
        assert_eq!(body["error"], "internal error");
    }
}

#[tokio::test]
async fn rule_results_endpoint_returns_rules_baseline_and_last_run() {
    use crate::domain::case::{CaseRule, CaseRuleScope};
    use crate::domain::run::EvalRun;
    use crate::domain::scoring::{CaseScore, CaseSource, ExpectedOutcome};
    use qgate_review::application::Category;

    let store = Arc::new(MemoryStore::default());
    let run = EvalRun::new(
        fixed_clock()(),
        provenance(),
        1,
        false,
        vec![
            CaseScore {
                case_id: "g1".into(),
                repetition: 0,
                content_hash: String::new(),
                source: CaseSource::Shipped,
                expected: vec![ExpectedOutcome {
                    label: "a.rs:1".into(),
                    category: Category::Architecture,
                    caught: true,
                    matched_line: Some(1),
                }],
                forbidden_hits: Vec::new(),
                unlabeled: Vec::new(),
                criteria: Vec::new(),
                duration_ms: 1,
                cost_usd: 0.0,
                tests: None,
                rule: Some(CaseRule { scope: CaseRuleScope::Global, title: "No unwrap".into(), repo: None }),
            },
            CaseScore {
                case_id: "base1".into(),
                repetition: 0,
                content_hash: String::new(),
                source: CaseSource::Shipped,
                expected: vec![ExpectedOutcome {
                    label: "b.rs:1".into(),
                    category: Category::Security,
                    caught: true,
                    matched_line: Some(1),
                }],
                forbidden_hits: Vec::new(),
                unlabeled: Vec::new(),
                criteria: Vec::new(),
                duration_ms: 1,
                cost_usd: 0.0,
                tests: None,
                rule: None,
            },
        ],
    );
    store.save(&run).unwrap();
    let base = serve(store, provenance()).await;

    let (status, body) = json(&base, "/api/eval/rules?repo=/repos/shop").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["rules"][0]["scope"], "global");
    assert_eq!(body["rules"][0]["title"], "No unwrap");
    assert_eq!(body["rules"][0]["caught"], 1);
    assert_eq!(body["rules"][0]["total"], 1);
    assert_eq!(body["rules"][0]["run_id"], 1);
    assert_eq!(body["baseline"]["security"]["caught"], 1);
    assert_eq!(body["baseline"]["security"]["total"], 1);
    assert_eq!(body["baseline"]["bugs"]["total"], 0);
    assert_eq!(body["baseline"]["false_alarms"], 0);
    assert_eq!(body["last_run"]["id"], 1);
    assert_eq!(body["last_run"]["model"], "m");
}

#[tokio::test]
async fn post_eval_runs_requires_confirm_cost_prevents_overlap_and_updates_status() {
    use crate::application::EvalExecutor;
    use tokio::sync::Notify;

    struct HoldingExecutor {
        gate: Arc<Notify>,
        fail: Option<String>,
    }

    impl EvalExecutor for HoldingExecutor {
        fn run(&self, _repo: Option<String>) -> BoxFuture<'_, Result<(), EvalError>> {
            let gate = self.gate.clone();
            let fail = self.fail.clone();
            Box::pin(async move {
                gate.notified().await;
                match fail {
                    Some(err) => Err(EvalError::Runner(err)),
                    None => Ok(()),
                }
            })
        }
    }

    let gate = Arc::new(Notify::new());
    let runner = Arc::new(BackgroundEvalRunner::new(Arc::new(HoldingExecutor {
        gate: gate.clone(),
        fail: Some("boom".into()),
    })));
    let api_token = token();
    let state = EvalApiState::new(
        Arc::new(MemoryStore::default()),
        Arc::new(FixedProvenance(provenance())),
        Arc::new(FixedRepoModels(Vec::new())),
        &[],
        api_token.clone(),
    )
    .with_runner(runner);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router(state)).await });

    let client = reqwest::Client::new();
    let post = |payload: Value| {
        client
            .post(format!("{base}/api/eval/runs"))
            .header(qgate_web::TOKEN_HEADER, api_token.expose())
            .header("x-qgate-request", REQUEST_HEADER_VALUE)
            .json(&payload)
            .send()
    };

    let rejected = post(value!({ "repo": null, "confirm_cost": false })).await.unwrap();
    assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let accepted = post(value!({ "repo": "/repos/shop", "confirm_cost": true })).await.unwrap();
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    assert_eq!(accepted.json::<Value>().await.unwrap(), value!({ "running": true }));

    let conflict = post(value!({ "repo": null, "confirm_cost": true })).await.unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);

    let (_, while_running) = json(&base, "/api/eval/status").await;
    assert_eq!(while_running["running"], true);
    assert!(while_running["last_error"].is_null());

    gate.notify_one();
    let mut after = Value::Null;
    for _ in 0..50 {
        after = json(&base, "/api/eval/status").await.1;
        if after["running"] == false {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(after["running"], false);
    assert_eq!(after["last_error"], "boom");
}

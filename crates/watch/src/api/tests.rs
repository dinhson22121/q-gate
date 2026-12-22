use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use reqwest::StatusCode;
use reqwest::header::{CONTENT_TYPE, ORIGIN};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use super::*;
use crate::application::manage_repos::MAX_IMPORTED_REPOS;
use crate::application::pick_ticket::{MainTicketList, PickError, TicketScan};
use crate::application::ports::RepoSource;
use crate::domain::main_tickets::{LandedTicket, LandingStyle};
use crate::domain::open_tickets::{OpenBranch, OpenTicket};
use crate::infrastructure::git::test_support::init_repo;
use crate::infrastructure::toml_registry::TomlRepoRegistry;
use qgate_history::api::{DashboardState, serve_on_with};
use qgate_history::infrastructure::SqliteRunRepository;
use qgate_web::{REQUEST_HEADER, TOKEN_HEADER};

type Scans = Arc<std::sync::Mutex<Vec<(PathBuf, String, Option<String>)>>>;

const TICKET_QUERY_FAILURE: &str = "boom";
const GIT_QUERY_FAILURE: &str = "git-boom";

struct RecordingScanner(Scans);

impl crate::application::pick_ticket::ManualScanner for RecordingScanner {
    fn tickets<'a>(&'a self, _repo: &'a Path, query: &'a str) -> BoxFuture<'a, Result<MainTicketList, PickError>> {
        Box::pin(async move {
            if query == TICKET_QUERY_FAILURE {
                return Err(PickError::NoBaseBranch("origin/main".into()));
            }
            if query == GIT_QUERY_FAILURE {
                return Err(PickError::Git("fatal: secret detail".into()));
            }
            let ticket = LandedTicket {
                key: "KAN-12".into(),
                branch: Some("KAN-12-login".into()),
                sha: "0123456789abcdef".into(),
                subject: "Merge branch 'KAN-12-login'".into(),
                author: "Dev".into(),
                committed_at: 1_700_000_000,
                style: LandingStyle::Merge,
                parents: vec!["main1".into(), "tip".into()],
            };
            let open = OpenTicket {
                key: "KAN-13".into(),
                tip: OpenBranch {
                    branch: "feature/KAN-13-invoice".into(),
                    sha: "fedcba9876543210".into(),
                    subject: "invoice lookup".into(),
                    author: "Dev".into(),
                    committed_at: 1_700_000_100,
                },
            };
            Ok(MainTicketList { base_ref: "origin/main".into(), open: vec![open], tickets: vec![ticket] })
        })
    }

    fn scan<'a>(
        &'a self,
        repo: &'a Path,
        key: &'a str,
        open_branch: Option<&'a str>,
    ) -> BoxFuture<'a, Result<TicketScan, PickError>> {
        Box::pin(async move {
            if key == "NOPE-1" {
                return Err(PickError::NotOnMain { key: key.into(), base_ref: "origin/main".into() });
            }
            self.0.lock().unwrap().push((repo.to_path_buf(), key.to_owned(), open_branch.map(str::to_owned)));
            Ok(TicketScan {
                key: key.to_owned(),
                branch: open_branch.map(str::to_owned),
                base: "base1".into(),
                head: "head1".into(),
                base_ref: "origin/main".into(),
                included_commits: Vec::new(),
                excluded_commits: Vec::new(),
            })
        })
    }
}

struct TestServer {
    addr: SocketAddr,
    client: reqwest::Client,
    registry: TomlRepoRegistry,
    base: PathBuf,
    token: ApiToken,
    scans: Scans,
    _stop: oneshot::Sender<()>,
    _dir: tempfile::TempDir,
}

impl TestServer {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(dir.path()).unwrap().join("repos");
        for name in ["one", "two"] {
            std::fs::create_dir_all(base.join(name)).unwrap();
            init_repo(&base.join(name));
        }
        std::fs::create_dir_all(base.join("plain")).unwrap();
        let registry = TomlRepoRegistry::new(dir.path().join("config").join("repos.toml"));
        let runs = Arc::new(SqliteRunRepository::open(dir.path().join("qgate.db")).unwrap());
        let hosts = vec!["localhost".to_string(), "127.0.0.1".to_string()];
        let token = ApiToken::generate().unwrap();
        let scans: Scans = Arc::new(std::sync::Mutex::new(Vec::new()));
        let extra = router(
            ReposApiState::new(registry.clone(), base.clone(), hosts.clone(), token.clone())
                .with_scanner(Arc::new(RecordingScanner(scans.clone()))),
        );
        let dashboard = DashboardState::with_allowed_hosts(runs, hosts);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(serve_on_with(listener, dashboard, extra, async {
            let _ = stopped.await;
        }));
        Self { addr, client: reqwest::Client::new(), registry, base, token, scans, _stop: stop, _dir: dir }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn page_request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, self.url(path))
            .header(CONTENT_TYPE, "application/json")
            .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .header(ORIGIN, format!("http://localhost:{}", self.addr.port()))
    }

    fn mutate(&self, method: reqwest::Method, path: &str, body: Value) -> reqwest::RequestBuilder {
        self.page_request(method, path).header(TOKEN_HEADER, self.token.expose()).body(body.to_string())
    }

    async fn send(request: reqwest::RequestBuilder) -> (StatusCode, Value) {
        let response = request.send().await.unwrap();
        (response.status(), response.json().await.unwrap_or(Value::Null))
    }

    async fn import(&self, name: &str) -> (StatusCode, Value) {
        let path = self.base.join(name);
        Self::send(self.mutate(reqwest::Method::POST, "/api/repos/import", json!({ "path": path }))).await
    }

    async fn get_json(&self, path: &str) -> (StatusCode, Value) {
        Self::send(self.client.get(self.url(path))).await
    }

    async fn tickets(&self, repo: &Path, query: &str) -> (StatusCode, Value) {
        let url = reqwest::Url::parse_with_params(
            &self.url("/api/repos/tickets"),
            [("path", repo.to_string_lossy().as_ref()), ("q", query)],
        )
        .unwrap();
        Self::send(self.client.get(url)).await
    }
}

#[tokio::test]
async fn page_is_self_contained_and_carries_the_token() {
    let server = TestServer::start().await;
    let response = server.client.get(server.url("/repos")).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().get("content-security-policy").is_some());
    let html = response.text().await.unwrap();
    for forbidden in ["innerHTML", "outerHTML", "insertAdjacentHTML", "document.write", "https://", "http://", "eval("]
    {
        assert!(!html.contains(forbidden), "page must not contain {forbidden}");
    }
    assert!(html.contains(&format!(r#"<meta name="qgate-token" content="{}">"#, server.token.expose())));
    assert!(html.contains(r#""X-Qgate-Request": "repos""#) && html.contains(r#""X-Qgate-Token": TOKEN"#));
    assert!(!html.contains("__QGATE_TOKEN__"));
}

#[tokio::test]
async fn discover_lists_every_repository_when_the_query_is_empty() {
    let server = TestServer::start().await;
    let (status, body) = server.get_json("/api/repos/discover").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["base"], json!(server.base));
    let names: Vec<&str> = body["repos"].as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["one", "two"]);

    let (status, body) = server.get_json("/api/repos/discover?q=o").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], json!(2));

    let long_q = "a".repeat(101);
    let (status, _) = server.get_json(&format!("/api/repos/discover?q={long_q}")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, _) = server.get_json("/api/repos/browse").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn discover_searches_paginates_flags_imported_and_refreshes() {
    let server = TestServer::start().await;
    for idx in 1..=12 {
        let dir = server.base.join(format!("team/app-{idx:02}"));
        std::fs::create_dir_all(&dir).unwrap();
        init_repo(&dir);
    }
    for skipped in ["node_modules/app-ignored", ".hidden/app-secret"] {
        let dir = server.base.join(skipped);
        std::fs::create_dir_all(&dir).unwrap();
        init_repo(&dir);
    }

    let (status, page1) = server.get_json("/api/repos/discover?q=app&page=1&refresh=1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page1["total"], 12);
    assert_eq!(page1["page"], 1);
    assert_eq!(page1["page_size"], 10);
    assert_eq!(page1["total_pages"], 2);
    assert_eq!(page1["repos"].as_array().unwrap().len(), 10);

    let (status, page2) = server.get_json("/api/repos/discover?q=app&page=2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page2["page"], 2);
    assert_eq!(page2["repos"].as_array().unwrap().len(), 2);

    let (status, narrow) = server.get_json("/api/repos/discover?q=TEAM/APP-01").await;
    assert_eq!(status, StatusCode::OK);
    let found = narrow["repos"].as_array().unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["rel_path"], "team/app-01");
    assert_eq!(found[0]["imported"], false);

    server.import("team/app-01").await;
    let (status, narrow_after) = server.get_json("/api/repos/discover?q=team/app-01").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(narrow_after["repos"][0]["imported"], true);

    let added = server.base.join("team/app-13");
    std::fs::create_dir_all(&added).unwrap();
    init_repo(&added);
    let (_, cached) = server.get_json("/api/repos/discover?q=app-13").await;
    assert_eq!(cached["total"], 0);
    let (_, refreshed) = server.get_json("/api/repos/discover?q=app-13&refresh=1").await;
    assert_eq!(refreshed["total"], 1);
}

#[tokio::test]
async fn import_many_is_atomic_and_validates_all_paths() {
    let server = TestServer::start().await;
    let one = server.base.join("one");
    let two = server.base.join("two");
    let plain = server.base.join("plain");

    let (status, _) =
        TestServer::send(server.mutate(reqwest::Method::POST, "/api/repos/import", json!({ "paths": [one, plain] })))
            .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(server.registry.list().await.unwrap().is_empty(), "invalid batch must not import partial repos");

    let (status, _) =
        TestServer::send(server.mutate(reqwest::Method::POST, "/api/repos/import", json!({ "paths": [] }))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, body) =
        TestServer::send(server.mutate(reqwest::Method::POST, "/api/repos/import", json!({ "paths": [one, two] })))
            .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["repos"].as_array().unwrap().len(), 2);
    assert_eq!(server.registry.list().await.unwrap().len(), 2);
}

#[tokio::test]
async fn import_is_additive_idempotent_and_removal_keeps_the_others() {
    let server = TestServer::start().await;
    let (status, body) = server.import("one").await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["repo"]["name"], "one");
    let (status, body) = server.import("two").await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["repo"]["name"], "two");
    assert_eq!(server.import("one").await.0, StatusCode::CREATED);

    let (status, body) = server.get_json("/api/repos").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["max_repos"], MAX_IMPORTED_REPOS);
    let repos = body["repos"].as_array().unwrap();
    assert_eq!(repos.len(), 2, "both repositories are watched, re-import adds no duplicate");
    assert_eq!(repos[0]["path"], json!(server.base.join("one")));
    assert_eq!(repos[1]["path"], json!(server.base.join("two")));
    assert_eq!(repos[0]["exists"], true);
    assert_eq!(server.registry.list().await.unwrap().len(), 2, "persisted in repos.toml");

    let path = json!({ "path": server.base.join("one") });
    let removed = TestServer::send(server.mutate(reqwest::Method::DELETE, "/api/repos", path)).await;
    assert_eq!(removed.0, StatusCode::OK);
    let remaining = server.registry.list().await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].path, server.base.join("two"));
}

#[tokio::test]
async fn import_validates_the_path() {
    let server = TestServer::start().await;
    let post = |path: Value| {
        TestServer::send(server.mutate(reqwest::Method::POST, "/api/repos/import", json!({ "path": path })))
    };
    assert_eq!(post(json!(server.base.join("plain"))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(post(json!("/etc")).await.0, StatusCode::FORBIDDEN);
    assert_eq!(post(json!("../x")).await.0, StatusCode::FORBIDDEN);
    assert_eq!(post(json!("missing")).await.0, StatusCode::NOT_FOUND);
    let bad_body = server.mutate(reqwest::Method::POST, "/api/repos/import", json!({ "nope": 1 }));
    assert_eq!(TestServer::send(bad_body).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(server.registry.list().await.unwrap().is_empty(), "nothing persisted on failure");
}

#[tokio::test]
async fn remove_unregisters_and_reports_unknown() {
    let server = TestServer::start().await;
    server.import("one").await;
    let path = json!({ "path": server.base.join("one") });
    let (status, body) = TestServer::send(server.mutate(reqwest::Method::DELETE, "/api/repos", path.clone())).await;
    assert_eq!((status, &body["removed"]), (StatusCode::OK, &json!(true)));
    let (status, _) = TestServer::send(server.mutate(reqwest::Method::DELETE, "/api/repos", path)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(server.registry.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn mutations_require_header_host_and_token() {
    let server = TestServer::start().await;
    let path = json!({ "path": server.base.join("one") }).to_string();
    let send = |request: reqwest::RequestBuilder| async move { request.send().await.unwrap().status() };

    let no_token = server.page_request(reqwest::Method::POST, "/api/repos/import").body(path.clone());
    assert_eq!(send(no_token).await, StatusCode::UNAUTHORIZED);
    let wrong_token =
        server.page_request(reqwest::Method::POST, "/api/repos/import").header(TOKEN_HEADER, "00").body(path.clone());
    assert_eq!(send(wrong_token).await, StatusCode::UNAUTHORIZED);
    let wrong_header = server
        .client
        .delete(server.url("/api/repos"))
        .header(CONTENT_TYPE, "application/json")
        .header(REQUEST_HEADER, "rulebook")
        .header(TOKEN_HEADER, server.token.expose())
        .body(r#"{"path":"x"}"#);
    assert_eq!(send(wrong_header).await, StatusCode::FORBIDDEN);
    let hostile = |header: &'static str, value: &'static str| {
        server
            .client
            .post(server.url("/api/repos/import"))
            .header(CONTENT_TYPE, "application/json")
            .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .header(TOKEN_HEADER, server.token.expose())
            .header(header, value)
            .body(r#"{"path":"one"}"#)
    };
    assert_eq!(send(hostile("origin", "http://evil.example")).await, StatusCode::FORBIDDEN);
    assert_eq!(send(hostile("host", "evil.example")).await, StatusCode::FORBIDDEN);
    assert!(server.registry.list().await.unwrap().is_empty());
}

#[tokio::test]
async fn scan_triggers_only_for_imported_repos() {
    let server = TestServer::start().await;
    let path = server.base.join("one");
    let body = json!({ "path": path, "ticket": "KAN-12" });

    let (status, _) = TestServer::send(server.mutate(reqwest::Method::POST, "/api/repos/scan", body.clone())).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "a repository that is not imported cannot be scanned");
    assert!(server.scans.lock().unwrap().is_empty());

    server.import("one").await;
    let (status, reply) = TestServer::send(server.mutate(reqwest::Method::POST, "/api/repos/scan", body)).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(
        reply,
        json!({
            "started": true, "ticket": "KAN-12", "branch": null,
            "base": "base1", "head": "head1", "base_ref": "origin/main"
        })
    );
    assert_eq!(server.scans.lock().unwrap().as_slice(), &[(path, "KAN-12".to_string(), None)]);
}

#[tokio::test]
async fn scan_passes_the_chosen_open_branch_every_time() {
    let server = TestServer::start().await;
    server.import("one").await;
    let path = server.base.join("one");
    let body = json!({ "path": path, "ticket": "KAN-13", "branch": "feature/KAN-13-invoice" });

    for _ in 0..2 {
        let (status, reply) =
            TestServer::send(server.mutate(reqwest::Method::POST, "/api/repos/scan", body.clone())).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(reply["branch"], "feature/KAN-13-invoice");
    }

    let expected = (path, "KAN-13".to_string(), Some("feature/KAN-13-invoice".to_string()));
    assert_eq!(server.scans.lock().unwrap().as_slice(), &[expected.clone(), expected]);
}

#[tokio::test]
async fn scan_validates_the_ticket_key_and_body_shape() {
    let server = TestServer::start().await;
    server.import("one").await;
    let path = server.base.join("one");
    let long_key = "K".repeat(65);
    let bodies = [
        json!({ "path": path }),
        json!({ "path": path, "ticket": "" }),
        json!({ "path": path, "ticket": "KAN 12" }),
        json!({ "path": path, "ticket": "KAN/12" }),
        json!({ "path": path, "ticket": long_key }),
        json!({ "path": path, "ticket": "KAN-12", "extra": true }),
        json!({ "path": path, "ticket": "KAN-12", "branch": "" }),
        json!({ "path": path, "ticket": "KAN-12", "branch": "b".repeat(256) }),
    ];
    for body in bodies {
        let (status, reply) =
            TestServer::send(server.mutate(reqwest::Method::POST, "/api/repos/scan", body.clone())).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(
            reply["error"],
            json!(r#"body must be {"path": "<folder>", "ticket": "<KEY>"}, plus "branch" for an open branch"#)
        );
    }
    assert!(server.scans.lock().unwrap().is_empty());
}

#[tokio::test]
async fn scan_reports_a_ticket_not_on_main_as_conflict() {
    let server = TestServer::start().await;
    server.import("one").await;
    let body = json!({ "path": server.base.join("one"), "ticket": "NOPE-1" });

    let (status, reply) = TestServer::send(server.mutate(reqwest::Method::POST, "/api/repos/scan", body)).await;

    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["error"], json!("NOPE-1 is not on origin/main"));
    assert!(server.scans.lock().unwrap().is_empty());
}

#[tokio::test]
async fn tickets_lists_open_then_merged_tickets_of_an_imported_repo() {
    let server = TestServer::start().await;
    let path = server.base.join("one");
    let (status, _) = server.tickets(&path, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "only imported repositories can be picked from");

    server.import("one").await;
    let (status, reply) = server.tickets(&path, "").await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["base_ref"], "origin/main");
    let open = &reply["tickets"][0];
    assert_eq!(open["state"], "open");
    assert_eq!(open["key"], "KAN-13");
    assert_eq!(open["branch"], "feature/KAN-13-invoice");
    assert_eq!(open["short_sha"], "fedcba9");
    let ticket = &reply["tickets"][1];
    assert_eq!(ticket["state"], "merged");
    assert_eq!(ticket["key"], "KAN-12");
    assert_eq!(ticket["branch"], "KAN-12-login");
    assert_eq!(ticket["sha"], "0123456789abcdef");
    assert_eq!(ticket["short_sha"], "0123456");
    assert_eq!(ticket["style"], "merge");
    assert_eq!(ticket["author"], "Dev");
    assert_eq!(ticket["committed_at"], 1_700_000_000);
}

#[tokio::test]
async fn tickets_rejects_long_queries_and_reports_picker_failures_as_conflict() {
    let server = TestServer::start().await;
    server.import("one").await;
    let path = server.base.join("one");

    let (status, _) = server.tickets(&path, &"q".repeat(101)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, reply) = server.tickets(&path, TICKET_QUERY_FAILURE).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(reply["error"], json!("no main branch found (tried origin/main)"));
}

#[tokio::test]
async fn tickets_hides_git_failure_details_behind_a_500() {
    let server = TestServer::start().await;
    server.import("one").await;
    let path = server.base.join("one");

    let (status, reply) = server.tickets(&path, GIT_QUERY_FAILURE).await;

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(reply["error"], json!("internal error"));
}

#[tokio::test]
async fn tickets_requires_a_path() {
    let server = TestServer::start().await;

    let (status, _) = server.get_json("/api/repos/tickets?q=kan").await;

    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

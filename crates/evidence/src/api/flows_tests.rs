use std::net::SocketAddr;
use std::sync::Mutex;

use futures::future::BoxFuture;
use reqwest::header::{CONTENT_TYPE, ORIGIN};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::*;
use crate::application::{AcPart, EvidenceError, FlowGenerator, FlowRequest, ManageEnvironments, TicketAcSource};
use crate::domain::flow::Flow;
use crate::domain::flow_fixtures::{valid_flow, valid_flow_json};
use crate::domain::run::{PartLabel, TicketKey};
use crate::infrastructure::{SqliteEnvironmentStore, SqliteFlowPlanStore};
use qgate_web::{ApiToken, TOKEN_HEADER};

const LIST: &str = "/api/evidence/flows";
const TICKET: &str = "SHOP-12";

struct FakeTickets {
    criteria: Mutex<Vec<String>>,
}

impl TicketAcSource for FakeTickets {
    fn parts<'a>(&'a self, _: &'a TicketKey) -> BoxFuture<'a, Result<Vec<AcPart>, EvidenceError>> {
        Box::pin(async move {
            let criteria = self.criteria.lock().unwrap().clone();
            Ok(vec![AcPart {
                label: PartLabel::E2e,
                title: "Story".into(),
                description: String::new(),
                criteria,
                problem: None,
            }])
        })
    }
}

struct FakeGenerator;

impl FlowGenerator for FakeGenerator {
    fn generate<'a>(&'a self, _: &'a FlowRequest) -> BoxFuture<'a, Result<Flow, EvidenceError>> {
        Box::pin(async { Ok(valid_flow()) })
    }
}

struct TestServer {
    addr: SocketAddr,
    token: ApiToken,
    client: reqwest::Client,
    criteria: std::sync::Arc<FakeTickets>,
    _dir: tempfile::TempDir,
}

impl TestServer {
    async fn start(with_flows: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let token = ApiToken::generate().unwrap();
        let hosts = vec!["localhost".to_string(), "127.0.0.1".to_string()];
        let environments = std::sync::Arc::new(ManageEnvironments::new(std::sync::Arc::new(
            SqliteEnvironmentStore::open(dir.path().join("evidence.db")).unwrap(),
        )));
        let criteria = std::sync::Arc::new(FakeTickets { criteria: Mutex::new(vec!["Buy works".into()]) });
        let plans = FlowPlans::new(
            criteria.clone(),
            std::sync::Arc::new(FakeGenerator),
            std::sync::Arc::new(SqliteFlowPlanStore::open(dir.path().join("plans.db")).unwrap()),
        );
        let mut state = EvidenceApiState::new(environments, hosts, token.clone());
        if with_flows {
            state = state.with_flows(std::sync::Arc::new(plans));
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router(state)).await });
        Self { addr, token, client: reqwest::Client::new(), criteria, _dir: dir }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn authorised(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, self.url(path))
            .header(CONTENT_TYPE, "application/json")
            .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .header(ORIGIN, format!("http://localhost:{}", self.addr.port()))
            .header(TOKEN_HEADER, self.token.expose())
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut request = self.authorised(method, path);
        if let Some(body) = body {
            request = request.body(body.to_string());
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }
}

fn flow_body() -> Value {
    json!({ "flow": valid_flow_json(), "seen": valid_flow_json() })
}

fn draft_path() -> String {
    format!("{LIST}/{TICKET}/E2E")
}

#[tokio::test]
async fn generated_drafts_are_listed_edited_and_approved() {
    let server = TestServer::start(true).await;

    let (status, listed) = server.call(Method::GET, &format!("{LIST}?ticket={TICKET}"), None).await;
    assert_eq!((status, listed[0]["state"].as_str()), (StatusCode::OK, Some("missing")));
    assert_eq!(listed[0]["criteria"], json!(["Buy works"]));

    let (status, report) =
        server.call(Method::POST, &format!("{LIST}/generate"), Some(json!({"ticket": TICKET}))).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["parts"][0]["criteria"], json!(["Buy works"]));
    assert_eq!(
        (report["failures"].as_array().map(Vec::len), report["parts"][0]["state"].as_str()),
        (Some(0), Some("draft"))
    );

    let mut edited = valid_flow_json();
    edited["title"] = json!("Renamed flow");
    let (status, saved) =
        server.call(Method::PUT, &draft_path(), Some(json!({ "flow": edited, "seen": valid_flow_json() }))).await;
    assert_eq!((status, saved["flow"]["title"].as_str()), (StatusCode::OK, Some("Renamed flow")));

    let approve = format!("{}/approve", draft_path());
    let (status, body) = server.call(Method::POST, &approve, Some(json!({ "seen": valid_flow_json() }))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("changed elsewhere"), "{body}");

    let (status, approved) = server.call(Method::POST, &approve, Some(json!({ "seen": edited }))).await;
    assert_eq!((status, approved["status"].as_str()), (StatusCode::OK, Some("approved")));
}

#[tokio::test]
async fn an_invalid_flow_is_rejected_with_a_bad_request() {
    let server = TestServer::start(true).await;
    server.call(Method::POST, &format!("{LIST}/generate"), Some(json!({"ticket": TICKET}))).await;
    let mut invalid = valid_flow_json();
    invalid["steps"] = json!([]);

    let (status, body) =
        server.call(Method::PUT, &draft_path(), Some(json!({ "flow": invalid, "seen": valid_flow_json() }))).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("1-50 steps"), "{body}");
}

#[tokio::test]
async fn approval_after_the_criteria_changed_is_a_conflict() {
    let server = TestServer::start(true).await;
    server.call(Method::POST, &format!("{LIST}/generate"), Some(json!({"ticket": TICKET}))).await;
    *server.criteria.criteria.lock().unwrap() = vec!["Buy works differently".into()];

    let (status, body) = server
        .call(Method::POST, &format!("{}/approve", draft_path()), Some(json!({ "seen": valid_flow_json() })))
        .await;

    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("criteria changed"), "{body}");
}

#[tokio::test]
async fn a_part_without_a_generated_flow_is_not_found() {
    let server = TestServer::start(true).await;

    let (status, body) = server.call(Method::PUT, &draft_path(), Some(flow_body())).await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body["error"].as_str().unwrap().contains("generate the flows first"), "{body}");
}

#[tokio::test]
async fn bad_ticket_and_part_keys_are_bad_requests() {
    let server = TestServer::start(true).await;

    let (list, _) = server.call(Method::GET, &format!("{LIST}?ticket=not-a-key"), None).await;
    let (generate, _) = server.call(Method::POST, &format!("{LIST}/generate"), Some(json!({"ticket": "x"}))).await;
    let (part, _) = server.call(Method::PUT, &format!("{LIST}/{TICKET}/nope"), Some(flow_body())).await;

    assert_eq!((list, generate, part), (StatusCode::BAD_REQUEST, StatusCode::BAD_REQUEST, StatusCode::BAD_REQUEST));
}

#[tokio::test]
async fn unknown_body_fields_are_rejected() {
    let server = TestServer::start(true).await;

    let (status, _) =
        server.call(Method::POST, &format!("{LIST}/generate"), Some(json!({"ticket": TICKET, "x": 1}))).await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn mutations_need_the_evidence_header_and_token() {
    let server = TestServer::start(true).await;
    let url = server.url(&format!("{LIST}/generate"));
    let body = json!({"ticket": TICKET}).to_string();

    let without_token = server
        .client
        .post(&url)
        .header(CONTENT_TYPE, "application/json")
        .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
        .header(ORIGIN, format!("http://localhost:{}", server.addr.port()))
        .body(body.clone())
        .send()
        .await
        .unwrap();

    assert_eq!(without_token.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn without_a_configured_service_the_routes_are_unavailable() {
    let server = TestServer::start(false).await;

    let (status, body) = server.call(Method::GET, &format!("{LIST}?ticket={TICKET}"), None).await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "flow generation is not configured");
}

#[tokio::test]
async fn the_flows_page_is_served_without_external_resources_or_html_sinks() {
    let server = TestServer::start(true).await;

    let response = server.client.get(server.url("/evidence/flows")).send().await.unwrap();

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
    assert!(html.contains("/api/evidence/flows") && html.contains("/api/tickets/testable"));
    assert!(html.contains("Acceptance criteria") && html.contains("Edit as JSON") && html.contains("Discard changes"));
    assert!(html.contains("Save and approve"));
    assert!(!html.contains("qgate:sidebar") && html.contains("href=\"/settings\""), "the sidebar is rendered");
    assert!(html.contains(&server.token.expose().to_string()));
}

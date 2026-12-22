use std::net::SocketAddr;
use std::sync::Arc;

use reqwest::header::{CONTENT_TYPE, ORIGIN};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::*;
use crate::application::ManageEnvironments;
use crate::infrastructure::SqliteEnvironmentStore;
use qgate_web::TOKEN_HEADER;

const COLLECTION: &str = "/api/evidence/environments";
const JSON_TYPE: &str = "application/json";

struct TestServer {
    addr: SocketAddr,
    token: ApiToken,
    client: reqwest::Client,
    _dir: tempfile::TempDir,
}

impl TestServer {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(SqliteEnvironmentStore::open(dir.path().join("evidence.db")).unwrap());
        let token = ApiToken::generate().unwrap();
        let hosts = vec!["localhost".to_string(), "127.0.0.1".to_string()];
        let state = EvidenceApiState::new(Arc::new(ManageEnvironments::new(store)), hosts, token.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router(state)).await });
        Self { addr, token, client: reqwest::Client::new(), _dir: dir }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn local_origin(&self) -> String {
        format!("http://localhost:{}", self.addr.port())
    }

    fn authorised(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, self.url(path))
            .header(CONTENT_TYPE, JSON_TYPE)
            .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .header(ORIGIN, self.local_origin())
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

fn draft(name: &str) -> Value {
    json!({"name": name, "kind": "dev", "api_url": "https://api.example.com"})
}

#[tokio::test]
async fn creates_lists_updates_and_deletes_an_environment() {
    let server = TestServer::start().await;

    let (status, created) = server.call(Method::POST, COLLECTION, Some(draft("Dev"))).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["id"], 1);
    assert_eq!(created["name"], "Dev");

    let (status, listed) = server.call(Method::GET, COLLECTION, None).await;
    assert_eq!((status, listed.as_array().map(Vec::len)), (StatusCode::OK, Some(1)));

    let (status, updated) = server.call(Method::PUT, &format!("{COLLECTION}/1"), Some(draft("Staging"))).await;
    assert_eq!((status, &updated["name"]), (StatusCode::OK, &json!("Staging")));

    let (status, _) = server.call(Method::DELETE, &format!("{COLLECTION}/1"), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, listed) = server.call(Method::GET, COLLECTION, None).await;
    assert_eq!(listed, json!([]));
}

#[tokio::test]
async fn mutations_require_the_evidence_header_token_origin_and_json() {
    let server = TestServer::start().await;
    let body = draft("Dev").to_string();
    let url = server.url(COLLECTION);

    let no_header = server
        .client
        .post(&url)
        .header(CONTENT_TYPE, JSON_TYPE)
        .header(TOKEN_HEADER, server.token.expose())
        .header(ORIGIN, server.local_origin())
        .body(body.clone());
    assert_eq!(no_header.send().await.unwrap().status(), StatusCode::FORBIDDEN);

    let no_token = server
        .client
        .post(&url)
        .header(CONTENT_TYPE, JSON_TYPE)
        .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
        .header(ORIGIN, server.local_origin())
        .body(body.clone());
    assert_eq!(no_token.send().await.unwrap().status(), StatusCode::UNAUTHORIZED);

    let foreign = server
        .client
        .post(&url)
        .header(CONTENT_TYPE, JSON_TYPE)
        .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
        .header(ORIGIN, "http://evil.example")
        .header(TOKEN_HEADER, server.token.expose())
        .body(body.clone());
    assert_eq!(foreign.send().await.unwrap().status(), StatusCode::FORBIDDEN);

    let text = server
        .client
        .post(&url)
        .header(CONTENT_TYPE, "text/plain")
        .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
        .header(ORIGIN, server.local_origin())
        .header(TOKEN_HEADER, server.token.expose())
        .body(body);
    assert_eq!(text.send().await.unwrap().status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn reads_need_no_mutation_headers() {
    let server = TestServer::start().await;
    let response = server.client.get(server.url(COLLECTION)).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn invalid_bodies_are_rejected_with_the_field_named() {
    let server = TestServer::start().await;
    let cases = [
        (json!({"name": " ", "kind": "dev", "api_url": "https://a.example.com"}), "name"),
        (json!({"name": "Dev", "kind": "dev"}), "ui_url"),
        (json!({"name": "Dev", "kind": "dev", "api_url": "ftp://a.example.com"}), "api_url"),
        (json!({"name": "Dev", "kind": "dev", "api_url": "https://a.example.com", "x": 1}), "unknown field"),
        (json!({"name": "Dev", "kind": "martian", "api_url": "https://a.example.com"}), "martian"),
    ];
    for (body, fragment) in cases {
        let (status, error) = server.call(Method::POST, COLLECTION, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{fragment}");
        assert!(error["error"].as_str().unwrap().contains(fragment), "{error}");
    }
    let malformed = server.authorised(Method::POST, COLLECTION).body("{not json").send().await.unwrap();
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn unknown_or_malformed_ids_are_reported() {
    let server = TestServer::start().await;
    let (status, error) = server.call(Method::PUT, &format!("{COLLECTION}/99"), Some(draft("Dev"))).await;
    assert_eq!((status, &error["error"]), (StatusCode::NOT_FOUND, &json!("environment not found")));
    let (status, _) = server.call(Method::DELETE, &format!("{COLLECTION}/99"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = server.call(Method::DELETE, &format!("{COLLECTION}/abc"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_taken_name_is_a_conflict() {
    let server = TestServer::start().await;
    server.call(Method::POST, COLLECTION, Some(draft("Dev"))).await;
    let (status, error) = server.call(Method::POST, COLLECTION, Some(draft("dev"))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(error["error"].is_string());
}

#[tokio::test]
async fn bodies_over_the_limit_are_refused() {
    let server = TestServer::start().await;
    let payload = format!(r#"{{"name":"{}"}}"#, "x".repeat(MAX_BODY_BYTES));
    let response = server.authorised(Method::POST, COLLECTION).body(payload).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn evidence_page_is_self_contained_and_carries_the_token() {
    let server = TestServer::start().await;
    let response = server.client.get(server.url("/evidence")).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let html = response.text().await.unwrap();
    for forbidden in ["innerHTML", "outerHTML", "insertAdjacentHTML", "document.write", "https://", "http://", "eval("]
    {
        assert!(!html.contains(forbidden), "evidence page must not contain {forbidden}");
    }
    assert!(html.contains(&format!(r#"<meta name="qgate-token" content="{}">"#, server.token.expose())));
    assert!(html.contains(r#""X-Qgate-Request": "evidence""#) && html.contains(r#""X-Qgate-Token": TOKEN"#));
    assert!(!html.contains("__QGATE_TOKEN__"));
}

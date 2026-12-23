use std::net::SocketAddr;

use reqwest::StatusCode;
use reqwest::header::ORIGIN;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use super::*;
use crate::application::save_bundle;
use crate::domain::TokenBundle;
use crate::infrastructure::JiraOauthClient;
use qgate_settings::application::CredentialName;
use qgate_settings::application::credentials::fakes::MemoryStore;
use qgate_web::{REQUEST_HEADER, TOKEN_HEADER};

struct TestServer {
    addr: SocketAddr,
    client: reqwest::Client,
    credentials: Arc<MemoryStore>,
    token: ApiToken,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl TestServer {
    async fn start() -> Self {
        let credentials = Arc::new(MemoryStore::default());
        let token = ApiToken::generate().unwrap();
        let app = router(JiraOauthApiState::new(
            Arc::new(JiraOauthClient::new("http://127.0.0.1:1/mcp").unwrap()),
            credentials.clone(),
            &["localhost".to_string()],
            token.clone(),
        ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { addr, client: reqwest::Client::new(), credentials, token, task }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn connect_without_token(&self) -> reqwest::RequestBuilder {
        self.client
            .post(self.url("/api/jira/oauth/connect"))
            .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .header(ORIGIN, "http://localhost")
    }

    fn connect(&self) -> reqwest::RequestBuilder {
        self.connect_without_token().header(TOKEN_HEADER, self.token.expose())
    }
}

#[tokio::test]
async fn status_is_not_connected_initially() {
    let server = TestServer::start().await;
    let response = server.client.get(server.url("/api/jira/oauth/status")).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.json::<Value>().await.unwrap(), json!({ "connected": false, "site": null }));
}

#[tokio::test]
async fn status_reports_the_site_but_never_a_token() {
    let server = TestServer::start().await;
    let bundle = TokenBundle {
        client_id: "cid".into(),
        token_endpoint: "https://auth.example/token".into(),
        access_token: "access-token-value".into(),
        refresh_token: Some("refresh-token-value".into()),
        expires_at: chrono::Utc::now(),
        site_hostname: "acme.atlassian.net".into(),
    };
    save_bundle(&bundle, server.credentials.as_ref()).unwrap();
    let text = server.client.get(server.url("/api/jira/oauth/status")).send().await.unwrap().text().await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({ "connected": true, "site": "acme.atlassian.net" })
    );
    assert!(!text.contains("token-value"), "{text}");
}

#[tokio::test]
async fn connect_rejects_a_bad_site() {
    let server = TestServer::start().await;
    for site in ["http://acme.atlassian.net", "acme.atlassian.net", ""] {
        let response = server.connect().json(&json!({ "site": site })).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY, "{site}");
    }
    let wrong_body = server.connect().json(&json!({})).send().await.unwrap();
    assert_eq!(wrong_body.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn connect_requires_the_mutation_guard() {
    let server = TestServer::start().await;
    let response =
        server.connect_without_token().json(&json!({ "site": "https://acme.atlassian.net" })).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn callback_rejects_unknown_state_and_stores_nothing() {
    let server = TestServer::start().await;
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    for query in ["code=abc&state=unknown", "code=abc", ""] {
        let response = client.get(server.url(&format!("/api/jira/oauth/callback?{query}"))).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER, "{query}");
        assert_eq!(response.headers()["location"], "/settings?jira=error", "{query}");
    }
    assert!(server.credentials.get(CredentialName::JiraOauth).unwrap().is_none());
}

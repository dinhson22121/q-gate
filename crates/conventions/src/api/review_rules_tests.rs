use reqwest::StatusCode;
use reqwest::header::{CONTENT_TYPE, ORIGIN};
use serde_json::{Value, json};

use super::tests::{TestServer, encoded};
use super::*;
use qgate_web::TOKEN_HEADER;

const GLOBAL: &str = "/api/rules/global";

fn repo_view(repo: &str) -> String {
    format!("/api/rules/repo?repo={}", encoded(repo))
}

fn switch(repo: &str, id: &str) -> String {
    format!("/api/rules/repo/{}/global/{id}", encoded(repo))
}

async fn add_global(server: &TestServer, title: &str) -> Value {
    let body = json!({ "title": title, "description": "Applies everywhere" });
    let response = server.post(GLOBAL).json(&body).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.unwrap()
}

#[tokio::test]
async fn page_is_self_contained_and_marked_in_the_navigation() {
    let server = TestServer::start().await;
    let html = server.client.get(server.url("/rules")).send().await.unwrap().text().await.unwrap();
    for forbidden in ["innerHTML", "outerHTML", "insertAdjacentHTML", "document.write", "https://", "http://", "eval("]
    {
        assert!(!html.contains(forbidden), "page must not contain {forbidden}");
    }
    assert!(html.contains(r#"href="/rules" aria-current="page""#));
    assert!(html.contains(server.token.expose()) && !html.contains("__QGATE_TOKEN__"));
    assert!(!html.contains("qgate:scripts"));
    for script in ["createAssistant", "createGate", "createTesting"] {
        assert!(html.contains(&format!("function {script}(")), "{script}");
    }
}

#[tokio::test]
async fn old_addresses_lead_to_the_matching_part() {
    let server = TestServer::start().await;
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    for (old, new) in [
        ("/rulebook?repo=%2Fr", "/rules?repo=%2Fr#rules-panel"),
        ("/policy?run=5&finding=0", "/rules?run=5&finding=0#assistant"),
        ("/eval", "/rules#testing"),
    ] {
        let response = client.get(server.url(old)).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(response.headers()["location"], new);
    }
}

#[tokio::test]
async fn global_rules_are_added_edited_and_removed() {
    let server = TestServer::start().await;
    assert_eq!(server.get_json(GLOBAL).await, (StatusCode::OK, json!({ "rules": [] })));

    let added = add_global(&server, "No comments").await;
    assert_eq!(added["rules"][0]["id"], "G1");
    assert_eq!(added["rules"][0]["status"], "approved");

    let edit =
        json!({ "replaces": { "id": "G1", "title": "No comments" }, "title": "No narration", "description": "d" });
    let edited: Value = server.post(GLOBAL).json(&edit).send().await.unwrap().json().await.unwrap();
    assert_eq!(edited["rules"].as_array().unwrap().len(), 1);
    assert_eq!(edited["rules"][0]["title"], "No narration");
    assert_eq!(server.post(GLOBAL).json(&edit).send().await.unwrap().status(), StatusCode::CONFLICT);
    let blank = json!({ "title": " ", "description": "d" });
    assert_eq!(server.post(GLOBAL).json(&blank).send().await.unwrap().status(), StatusCode::UNPROCESSABLE_ENTITY);

    let remove = || {
        server
            .client
            .delete(server.url("/api/rules/global/G1"))
            .header(CONTENT_TYPE, "application/json")
            .header(REQUEST_HEADER, REQUEST_HEADER_VALUE)
            .header(ORIGIN, format!("http://localhost:{}", server.addr.port()))
    };
    assert_eq!(remove().send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    let removed = remove().header(TOKEN_HEADER, server.token.expose()).send().await.unwrap();
    assert_eq!(removed.json::<Value>().await.unwrap(), json!({ "rules": [] }));
    let again = remove().header(TOKEN_HEADER, server.token.expose()).send().await.unwrap();
    assert_eq!(again.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_repository_turns_a_global_rule_off_only_for_itself() {
    let server = TestServer::start().await;
    add_global(&server, "No comments").await;

    let off = server.post(&switch(&server.repo, "G1")).json(&json!({ "enabled": false })).send().await.unwrap();
    assert_eq!(off.status(), StatusCode::OK);
    let view: Value = off.json().await.unwrap();
    assert_eq!(view["global"][0]["enabled"], false);
    assert_eq!(view["rulebook"]["rules"].as_array().unwrap().len(), 2);

    let (status, other) = server.get_json(&repo_view("/repos/not-reviewed-yet")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(other["global"][0]["enabled"], true);
    assert_eq!(other["rulebook"], Value::Null);

    let on = server.post(&switch(&server.repo, "G1")).json(&json!({ "enabled": true })).send().await.unwrap();
    assert_eq!(on.json::<Value>().await.unwrap()["global"][0]["enabled"], true);
}

#[tokio::test]
async fn repository_requests_are_validated() {
    let server = TestServer::start().await;
    assert_eq!(server.get_json("/api/rules/repo").await.0, StatusCode::BAD_REQUEST);
    let path = switch(&server.repo, "G9");
    let unknown = server.post(&path).json(&json!({ "enabled": false })).send().await.unwrap();
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
    let garbage = server.post(&path).body("{}").send().await.unwrap();
    assert_eq!(garbage.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn a_repository_rule_is_made_global() {
    let server = TestServer::start().await;
    let (_, before) = server.get_json(&repo_view(&server.repo)).await;
    let rule = &before["rulebook"]["rules"][0];
    let path = format!("/api/rules/repo/{}/rules/{}/make-global", encoded(&server.repo), rule["id"].as_str().unwrap());

    let garbage = server.post(&path).body("{}").send().await.unwrap();
    assert_eq!(garbage.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let body = json!({ "title": rule["title"] });
    let response = server.post(&path).json(&body).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let view: Value = response.json().await.unwrap();
    assert_eq!(view["global"][0]["rule"]["title"], rule["title"]);
    assert_eq!(view["global"][0]["enabled"], true);
    assert_eq!(view["rulebook"]["rules"].as_array().unwrap().len(), 1);
    assert_eq!(server.post(&path).json(&body).send().await.unwrap().status(), StatusCode::CONFLICT);
}

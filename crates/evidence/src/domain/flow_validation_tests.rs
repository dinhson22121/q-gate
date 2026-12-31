use serde_json::{Value, json};

use super::validate;
use crate::domain::flow::Flow;
use crate::domain::flow_fixtures::{valid_flow, valid_flow_json};

fn flow_with(edits: &[(&str, Value)]) -> Flow {
    let mut value = valid_flow_json();
    for (pointer, replacement) in edits {
        let target = value.pointer_mut(pointer).unwrap_or_else(|| panic!("no value at {pointer}"));
        *target = replacement.clone();
    }
    serde_json::from_value(value).unwrap()
}

#[test]
fn accepts_the_sample_flow() {
    assert_eq!(validate(&valid_flow()), Ok(()));
}

type BrokenCase = (&'static str, &'static str, Value, &'static str);

fn structure_cases() -> Vec<BrokenCase> {
    vec![
        ("blank title", "/title", json!(" "), "title must be 1-200 characters"),
        ("long title", "/title", json!("t".repeat(201)), "title must be 1-200 characters"),
        ("no steps", "/steps", json!([]), "flow must have 1-50 steps"),
        ("blank step title", "/steps/1/title", json!(""), "title must be 1-200 characters"),
        ("bad step id", "/steps/1/id", json!("Fill Email"), "id must be 1-40 characters"),
        ("long step id", "/steps/1/id", json!("x".repeat(41)), "id must be 1-40 characters"),
        ("duplicate step id", "/steps/1/id", json!("open_shop"), "id is already used"),
        (
            "last step not a check",
            "/steps/10/action",
            json!({"kind": "open_page", "path": "/shop"}),
            "the last step must be a check or wait_until",
        ),
        (
            "action before any page",
            "/steps/0/action",
            json!({"kind": "api_call", "request": {"method": "GET", "path": "/api/health"}}),
            "needs an earlier open_page step",
        ),
        ("absolute path", "/steps/8/action/request/path", json!("https://evil.example/api"), "path must start"),
        ("protocol relative path", "/steps/8/action/request/path", json!("//evil.example/x"), "path must start"),
        ("parent segment", "/steps/8/action/request/path", json!("/api/../admin"), "path must start"),
        ("backslash", "/steps/8/action/request/path", json!("/api\\stock"), "path must start"),
        ("fragment", "/steps/8/action/request/path", json!("/api/stock#top"), "path must start"),
        ("whitespace", "/steps/8/action/request/path", json!("/api/stock 42"), "path must start"),
        ("scheme inside path", "/steps/8/action/request/path", json!("/redirect/http://a.example"), "path must start"),
        (
            "authorization header",
            "/steps/3/action/request/headers",
            json!({"Authorization": "Bearer x"}),
            "may not be set",
        ),
        ("cookie header", "/steps/3/action/request/headers", json!({"cookie": "a=b"}), "may not be set"),
        ("host header", "/steps/3/action/request/headers", json!({"Host": "evil.example"}), "may not be set"),
        ("invalid header name", "/steps/3/action/request/headers", json!({"bad name": "x"}), "is not a valid token"),
        ("header value with newline", "/steps/3/action/request/headers", json!({"accept": "a\r\nb"}), "CR or LF"),
    ]
}

fn action_cases() -> Vec<BrokenCase> {
    vec![
        ("wait_until with POST", "/steps/10/action/request/method", json!("POST"), "wait_until must use GET"),
        ("zero timeout", "/steps/10/action/timeout_secs", json!(0), "timeout_secs must be 1-120"),
        ("long timeout", "/steps/10/action/timeout_secs", json!(121), "timeout_secs must be 1-120"),
        ("blank role target", "/steps/2/action/target/role/name", json!(" "), "target must not be blank"),
        ("upper-case role", "/steps/2/action/target/role/role", json!("Button"), "lower-case ARIA role"),
        ("blank label target", "/steps/1/action/target/label/text", json!(""), "target must not be blank"),
        ("remember from a later step", "/steps/4/action/step", json!("wait_stock"), "is not an earlier api_call step"),
        ("remember from a non-api step", "/steps/4/action/step", json!("open_shop"), "is not an earlier api_call step"),
        ("remember name taken", "/steps/9/action/name", json!("order_id"), "already remembered"),
        ("bad remember name", "/steps/4/action/name", json!("order-id"), "remember name must be 1-40 characters"),
        (
            "bad remember pointer",
            "/steps/4/action/pointer",
            json!("id"),
            "JSON pointer must be empty or start with '/'",
        ),
        ("status out of range", "/steps/5/action/check/status", json!(99), "status must be 100-599"),
        ("status of a missing step", "/steps/5/action/check/step", json!("missing"), "is not an earlier api_call step"),
        ("value of a later step", "/steps/6/action/check/step", json!("wait_stock"), "is not an earlier api_call step"),
        ("value pointer without slash", "/steps/6/action/check/pointer", json!("state"), "JSON pointer must be"),
        (
            "unremembered expected name",
            "/steps/10/action/expected/remembered/name",
            json!("nope"),
            "'nope' is not remembered",
        ),
        ("blank text", "/steps/7/action/check/text", json!("  "), "text must not be blank"),
    ]
}

#[test]
fn reports_each_broken_rule_with_its_message() {
    for (name, pointer, replacement, expected) in structure_cases().into_iter().chain(action_cases()) {
        let flow = flow_with(&[(pointer, replacement)]);
        let problems = validate(&flow).unwrap_err();
        assert!(problems.iter().any(|p| p.message.contains(expected)), "{name}: {problems:?}");
    }
}

#[test]
fn caps_a_flow_at_fifty_steps() {
    let open = valid_flow_json()["steps"][0].clone();
    let done = json!({"id": "done", "title": "Done", "action": {"kind": "check", "check": {"type": "text_visible", "text": "ok"}}});
    let flow_of = |count: usize| {
        let mut steps: Vec<Value> = (0..count - 1)
            .map(|i| {
                let mut step = open.clone();
                step["id"] = json!(format!("step_{i}"));
                step
            })
            .collect();
        steps.push(done.clone());
        serde_json::from_value::<Flow>(json!({"title": "t", "steps": steps})).unwrap()
    };
    assert_eq!(validate(&flow_of(50)), Ok(()));
    let problems = validate(&flow_of(51)).unwrap_err();
    assert!(problems.iter().any(|p| p.message.contains("flow must have 1-50 steps")));
}

#[test]
fn collects_every_problem_instead_of_stopping_at_the_first() {
    let flow = flow_with(&[("/title", json!("")), ("/steps/3/action/request/path", json!("nope"))]);
    let problems = validate(&flow).unwrap_err();
    assert!(problems.len() >= 2, "{problems:?}");
}

#[test]
fn attributes_a_problem_to_the_step_that_breaks_the_rule() {
    let flow = flow_with(&[("/steps/10/action/request/method", json!("POST"))]);
    let problems = validate(&flow).unwrap_err();
    let wait = problems.iter().find(|p| p.message.contains("must use GET")).unwrap();
    assert_eq!(wait.step.as_deref(), Some("wait_stock"));
}

#[test]
fn allows_secret_placeholders_only_in_fill_values_and_headers_for_username_and_password() {
    let valid: Flow = serde_json::from_value(json!({
        "title": "login",
        "steps": [
            { "id": "open", "title": "open", "action": { "kind": "open_page", "path": "/login" } },
            { "id": "user", "title": "user", "action": { "kind": "fill", "target": { "label": { "text": "User" } }, "value": "{{secret.username}}" } },
            { "id": "pass", "title": "pass", "action": { "kind": "fill", "target": { "label": { "text": "Pass" } }, "value": "{{secret.password}}" } },
            { "id": "api", "title": "api", "action": { "kind": "api_call", "request": { "method": "GET", "path": "/me", "headers": { "X-Api-Key": "{{secret.password}}" } } } },
            { "id": "ok", "title": "ok", "action": { "kind": "check", "check": { "type": "status_is", "step": "api", "status": 200 } } }
        ]
    }))
    .unwrap();
    assert_eq!(validate(&valid), Ok(()));

    let bad_name: Flow = serde_json::from_value(json!({
        "title": "bad",
        "steps": [
            { "id": "open", "title": "open", "action": { "kind": "open_page", "path": "/login" } },
            { "id": "tok", "title": "tok", "action": { "kind": "fill", "target": { "label": { "text": "Tok" } }, "value": "{{secret.token}}" } },
            { "id": "ok", "title": "ok", "action": { "kind": "check", "check": { "type": "text_visible", "text": "ok" } } }
        ]
    }))
    .unwrap();
    let errs = validate(&bad_name).unwrap_err();
    assert!(errs.iter().any(|p| p.message.contains("unsupported placeholder")), "{errs:?}");

    let bad_place: Flow = serde_json::from_value(json!({
        "title": "{{secret.password}}",
        "steps": [
            { "id": "open", "title": "open", "action": { "kind": "open_page", "path": "/{{secret.username}}" } },
            { "id": "ok", "title": "ok", "action": { "kind": "check", "check": { "type": "text_visible", "text": "{{secret.password}}" } } }
        ]
    }))
    .unwrap();
    let errs = validate(&bad_place).unwrap_err();
    assert!(errs.len() >= 3, "{errs:?}");
}

fn absence_flow(between: serde_json::Value) -> Flow {
    let mut steps = vec![
        json!({ "id": "open", "title": "open", "action": { "kind": "open_page", "path": "/" } }),
        json!({ "id": "seen", "title": "seen", "action": { "kind": "check", "check": { "type": "text_visible", "text": "Overview" } } }),
    ];
    steps.extend(between.as_array().unwrap().iter().cloned());
    steps.push(
        json!({ "id": "gone", "title": "gone", "action": { "kind": "check", "check": { "type": "text_absent", "text": "Old" } } }),
    );
    serde_json::from_value(json!({ "title": "gone", "steps": steps })).unwrap()
}

#[test]
fn a_text_is_only_proven_absent_on_a_page_that_showed_something() {
    let next_page = json!([{ "id": "next", "title": "next", "action": { "kind": "open_page", "path": "/b" } }]);
    let click = json!([{ "id": "go", "title": "go", "risk": "writes", "action": { "kind": "click", "target": { "role": { "role": "link", "name": "B" } } } }]);

    assert_eq!(validate(&absence_flow(json!([]))), Ok(()));
    for unseen in [next_page, click] {
        let problems = validate(&absence_flow(unseen)).unwrap_err();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].message.contains("an empty page proves nothing"), "{problems:?}");
    }
}

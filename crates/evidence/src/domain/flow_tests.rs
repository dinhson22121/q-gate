use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::*;
use crate::domain::flow_fixtures::{valid_flow, valid_flow_json};

fn step_with(risk: Option<&str>, action: Value) -> Step {
    let mut value = json!({"id": "s", "title": "t", "action": action});
    if let Some(risk) = risk {
        value["risk"] = json!(risk);
    }
    serde_json::from_value(value).unwrap()
}

fn api(method: &str) -> Value {
    json!({"kind": "api_call", "request": {"method": method, "path": "/x"}})
}

fn click() -> Value {
    json!({"kind": "click", "target": {"role": {"role": "button", "name": "Delete"}}})
}

#[test]
fn a_flow_using_every_action_kind_survives_a_serde_round_trip() {
    let fixture = valid_flow_json();
    let kinds: BTreeSet<&str> =
        fixture["steps"].as_array().unwrap().iter().map(|step| step["action"]["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds.len(), 7, "{kinds:?}");

    let flow = valid_flow();
    let encoded = serde_json::to_string(&flow).unwrap();
    let decoded: Flow = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, flow);
}

#[test]
fn rejects_unknown_step_kinds_and_unknown_fields() {
    let cases = [
        json!({"kind": "teleport", "path": "/x"}),
        json!({"kind": "open_page", "path": "/x", "extra": true}),
        json!({"kind": "check", "check": {"type": "screenshot"}}),
    ];
    for case in cases {
        assert!(serde_json::from_value::<Action>(case.clone()).is_err(), "{case}");
    }
    let step = json!({"id": "a", "title": "t", "action": {"kind": "open_page", "path": "/x"}, "extra": 1});
    assert!(serde_json::from_value::<Step>(step).is_err());
}

#[test]
fn http_methods_serialise_in_upper_case() {
    assert_eq!(serde_json::to_value(HttpMethod::Patch).unwrap(), json!("PATCH"));
}

#[test]
fn expected_plus_defaults_to_zero() {
    let expected: Expected = serde_json::from_value(json!({"remembered": {"name": "stock"}})).unwrap();
    assert_eq!(expected, Expected::Remembered { name: "stock".into(), plus: 0 });
}

#[test]
fn effective_risk_is_the_higher_of_declared_and_derived_and_never_lower() {
    let cases = [
        (None, api("GET"), Risk::ReadOnly),
        (None, api("POST"), Risk::Writes),
        (None, api("PUT"), Risk::Writes),
        (None, api("PATCH"), Risk::Writes),
        (None, api("DELETE"), Risk::Dangerous),
        (Some("read_only"), api("DELETE"), Risk::Dangerous),
        (Some("dangerous"), api("GET"), Risk::Dangerous),
        (None, click(), Risk::Writes),
        (Some("read_only"), click(), Risk::Writes),
        (Some("dangerous"), click(), Risk::Dangerous),
        (None, json!({"kind": "open_page", "path": "/x"}), Risk::ReadOnly),
    ];
    for (declared, action, expected) in cases {
        assert_eq!(step_with(declared, action).effective_risk(), expected, "{declared:?}");
    }
}

#[test]
fn risks_are_ordered_from_read_only_to_dangerous() {
    assert!(Risk::ReadOnly < Risk::Writes && Risk::Writes < Risk::Dangerous);
    assert_eq!(Risk::default(), Risk::ReadOnly);
}

#[test]
fn flow_risk_is_the_highest_step_risk() {
    let flow = Flow { title: "t".into(), steps: vec![step_with(None, api("GET")), step_with(None, api("POST"))] };
    assert_eq!(flow.risk(), Risk::Writes);
    assert_eq!(valid_flow().risk(), Risk::Writes);
    assert_eq!(Flow { title: "t".into(), steps: Vec::new() }.risk(), Risk::ReadOnly);
}

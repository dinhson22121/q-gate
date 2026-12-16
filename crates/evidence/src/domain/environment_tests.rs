use std::collections::BTreeSet;

use super::*;

fn draft() -> EnvironmentDraft {
    EnvironmentDraft {
        name: "Dev".into(),
        kind: EnvironmentKind::Dev,
        ui_url: None,
        api_url: Some("https://api.example.com".into()),
        extra_hosts: Vec::new(),
        production_enabled: false,
    }
}

fn rejected_field(draft: EnvironmentDraft) -> &'static str {
    Environment::new(1, draft).unwrap_err().field
}

#[test]
fn trims_names_and_bounds_their_length() {
    let cases = [
        ("  Dev  ".to_string(), true),
        (String::new(), false),
        (" ".repeat(3), false),
        ("n".repeat(60), true),
        ("n".repeat(61), false),
    ];
    for (name, accepted) in cases {
        let result = Environment::new(1, EnvironmentDraft { name: name.clone(), ..draft() });
        assert_eq!(result.is_ok(), accepted, "name {name:?}");
    }
    let trimmed = Environment::new(1, EnvironmentDraft { name: "  Dev  ".into(), ..draft() }).unwrap();
    assert_eq!(trimmed.name(), "Dev");
}

#[test]
fn accepts_http_and_https_urls_and_stores_them_without_a_trailing_slash() {
    let local = EnvironmentDraft { ui_url: Some(" http://localhost:8080/app/ ".into()), ..draft() };
    let environment = Environment::new(1, local).unwrap();
    assert_eq!(environment.ui_url(), Some("http://localhost:8080/app"));
    assert_eq!(environment.api_url(), Some("https://api.example.com"));
}

#[test]
fn rejects_urls_with_bad_scheme_user_info_query_fragment_whitespace_or_no_host() {
    let bad = [
        "ftp://files.example.com",
        "https://user:secret@example.com",
        "https://example.com?x=1",
        "https://example.com/#top",
        "not a url",
        "https://exa mple.com",
        "http://",
    ];
    for raw in bad {
        let draft = EnvironmentDraft { api_url: Some(raw.into()), ..draft() };
        assert_eq!(rejected_field(draft), "api_url", "{raw}");
    }
}

#[test]
fn requires_at_least_one_url_and_treats_blank_urls_as_absent() {
    let none = EnvironmentDraft { api_url: None, ..draft() };
    assert_eq!(rejected_field(none), "ui_url");
    let blank = EnvironmentDraft { ui_url: Some("   ".into()), ..draft() };
    let environment = Environment::new(1, blank).unwrap();
    assert_eq!(environment.ui_url(), None);
}

#[test]
fn normalises_extra_hosts_and_deduplicates_them() {
    let hosts = vec![" Cdn.Example.com ".into(), "cdn.example.com".into(), "a.b".into()];
    let environment = Environment::new(1, EnvironmentDraft { extra_hosts: hosts, ..draft() }).unwrap();
    let stored: Vec<&str> = environment.extra_hosts().iter().map(String::as_str).collect();
    assert_eq!(stored, ["a.b", "cdn.example.com"]);
}

#[test]
fn rejects_extra_hosts_that_are_not_plain_host_names() {
    let bad = ["https://x.example.com", "x.example.com:8080", "*.example.com", "a b", "", "x/y", "[::1]"];
    for raw in bad {
        let draft = EnvironmentDraft { extra_hosts: vec![raw.into()], ..draft() };
        assert_eq!(rejected_field(draft), "extra_hosts", "{raw:?}");
    }
}

#[test]
fn allows_at_most_twenty_distinct_extra_hosts() {
    let twenty: Vec<String> = (0..20).map(|i| format!("host{i}.example.com")).collect();
    assert!(Environment::new(1, EnvironmentDraft { extra_hosts: twenty, ..draft() }).is_ok());
    let twenty_one: Vec<String> = (0..21).map(|i| format!("host{i}.example.com")).collect();
    assert_eq!(rejected_field(EnvironmentDraft { extra_hosts: twenty_one, ..draft() }), "extra_hosts");
}

#[test]
fn production_enabled_is_only_allowed_for_production() {
    let dev = EnvironmentDraft { production_enabled: true, ..draft() };
    assert_eq!(rejected_field(dev), "production_enabled");
    let production = EnvironmentDraft { kind: EnvironmentKind::Production, production_enabled: true, ..draft() };
    assert!(Environment::new(1, production).is_ok());
}

#[test]
fn allowed_hosts_combine_both_urls_and_extra_hosts() {
    let environment = Environment::new(
        1,
        EnvironmentDraft {
            ui_url: Some("https://ui.example.com".into()),
            api_url: Some("http://localhost:8080".into()),
            extra_hosts: vec!["cdn.example.com".into()],
            ..draft()
        },
    )
    .unwrap();
    let expected: BTreeSet<String> =
        ["cdn.example.com", "localhost", "ui.example.com"].into_iter().map(String::from).collect();
    assert_eq!(environment.allowed_hosts(), expected);
}

#[test]
fn only_production_restricts_risks_and_only_read_only_once_enabled() {
    let environment = |kind: EnvironmentKind, enabled: bool| {
        Environment::new(1, EnvironmentDraft { kind, production_enabled: enabled, ..draft() }).unwrap()
    };
    for kind in [EnvironmentKind::Local, EnvironmentKind::Dev, EnvironmentKind::Staging] {
        for risk in [Risk::ReadOnly, Risk::Writes, Risk::Dangerous] {
            assert!(environment(kind, false).permits(risk).is_ok(), "{kind:?} {risk}");
        }
    }
    let disabled = environment(EnvironmentKind::Production, false);
    let denied = disabled.permits(Risk::ReadOnly).unwrap_err();
    assert_eq!(denied, PermissionDenied::ProductionDisabled { environment: "Dev".into() });
    assert!(denied.to_string().contains("not enabled"));

    let enabled = environment(EnvironmentKind::Production, true);
    assert!(enabled.permits(Risk::ReadOnly).is_ok());
    for risk in [Risk::Writes, Risk::Dangerous] {
        let denied = enabled.permits(risk).unwrap_err();
        assert_eq!(denied, PermissionDenied::RiskNotAllowed { environment: "Dev".into(), risk });
        assert!(denied.to_string().contains(risk.as_str()));
    }
}

#[test]
fn maps_local_hosts_to_the_container_gateway_and_keeps_everything_else() {
    let cases = [
        ("http://localhost:8080/api", "http://host.docker.internal:8080/api"),
        ("http://127.0.0.1:9000", "http://host.docker.internal:9000"),
        ("http://[::1]:3000/x/", "http://host.docker.internal:3000/x"),
        ("https://dev.example.com/api", "https://dev.example.com/api"),
        ("not a url", "not a url"),
    ];
    for (input, expected) in cases {
        assert_eq!(container_url(input), expected, "{input}");
    }
}

#[test]
fn kinds_round_trip_through_their_storage_names() {
    for kind in [EnvironmentKind::Local, EnvironmentKind::Dev, EnvironmentKind::Staging, EnvironmentKind::Production] {
        assert_eq!(EnvironmentKind::parse(kind.as_str()), Some(kind));
    }
    assert_eq!(EnvironmentKind::parse("prod"), None);
    assert_eq!(serde_json::to_value(EnvironmentKind::Staging).unwrap(), "staging");
}

#[test]
fn draft_rejects_unknown_fields() {
    let value = serde_json::json!({"name": "Dev", "kind": "dev", "api_url": "https://a.example.com", "x": 1});
    assert!(serde_json::from_value::<EnvironmentDraft>(value).is_err());
}

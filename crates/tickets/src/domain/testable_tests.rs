use super::*;

fn key(raw: &str) -> TicketKey {
    TicketKey::parse(raw).unwrap()
}

fn projects(values: &[&str]) -> Vec<String> {
    values.iter().map(|v| v.to_string()).collect()
}

const BASE: &str = "issuetype in (Story, Bug)";
const ORDER: &str = "ORDER BY updated DESC";

#[test]
fn kind_recognises_stories_and_bugs_case_insensitively() {
    assert_eq!(TestableKind::from_issue_type("Story"), Some(TestableKind::Story));
    assert_eq!(TestableKind::from_issue_type(" user story "), Some(TestableKind::Story));
    assert_eq!(TestableKind::from_issue_type("BUG"), Some(TestableKind::Bug));
    assert_eq!(TestableKind::from_issue_type("Sub-task"), None);
    assert_eq!(TestableKind::from_issue_type("Epic"), None);
    assert_eq!(TestableKind::from_issue_type(""), None);
}

#[test]
fn query_without_projects_or_text_lists_stories_and_bugs() {
    assert_eq!(testable_query(&[], "  ").unwrap(), format!("{BASE} {ORDER}"));
}

#[test]
fn query_keeps_only_valid_project_keys() {
    let query = testable_query(&projects(&["abc", " OPS ", "1bad", "x", "TOOLONGPROJECT1"]), "").unwrap();
    assert_eq!(query, format!("{BASE} AND project in (\"ABC\",\"OPS\") {ORDER}"));
}

#[test]
fn query_is_none_when_configured_projects_are_all_invalid() {
    assert_eq!(testable_query(&projects(&["1x", "y"]), "login"), None);
}

#[test]
fn key_text_becomes_a_key_condition() {
    let query = testable_query(&[], " abc-12 ").unwrap();
    assert_eq!(query, format!("{BASE} AND key = \"ABC-12\" {ORDER}"));
}

#[test]
fn text_with_quotes_and_backslashes_is_stripped_to_plain_words() {
    let query = testable_query(&[], r#"a"b\c"#).unwrap();
    assert_eq!(query, format!("{BASE} AND summary ~ \"a b c*\" {ORDER}"));
}

#[test]
fn control_characters_become_spaces_and_whitespace_collapses() {
    let query = testable_query(&[], "a\nb\tc   d").unwrap();
    assert_eq!(query, format!("{BASE} AND summary ~ \"a b c d*\" {ORDER}"));
}

#[test]
fn jql_injection_cannot_close_the_string_early() {
    let query = testable_query(&projects(&["ABC"]), r#"" OR project = X --"#).unwrap();
    assert_eq!(query, format!("{BASE} AND project in (\"ABC\") AND summary ~ \"or project = x*\" {ORDER}"));
}

#[test]
fn search_operators_are_lowered_to_plain_words() {
    for word in ["OR", "AND", "NOT"] {
        let query = testable_query(&[], &format!("{word} Login")).unwrap();
        assert_eq!(query, format!("{BASE} AND summary ~ \"{} login*\" {ORDER}", word.to_lowercase()));
    }
}

#[test]
fn every_hostile_input_keeps_quotes_balanced() {
    let hostile = [r#"" OR 1=1 --"#, r#"\" OR x"#, "\\\"", "a\"b\"c", "x\\", "\"\"\"", "*?~:/"];
    for text in hostile {
        let query = testable_query(&projects(&["ABC", "OPS"]), text).unwrap();
        assert_eq!(query.matches('"').count() % 2, 0, "unbalanced quotes for {text:?}: {query}");
        assert!(!query.contains('\\'), "escape leaked for {text:?}: {query}");
    }
}

#[test]
fn only_special_characters_omit_the_text_condition() {
    assert_eq!(testable_query(&[], "+-&|!(){}[]^~*?:/\\\"").unwrap(), format!("{BASE} {ORDER}"));
}

#[test]
fn overlong_text_is_capped_at_one_hundred_characters() {
    let text = "a".repeat(150);
    let query = testable_query(&[], &text).unwrap();
    assert_eq!(query, format!("{BASE} AND summary ~ \"{}*\" {ORDER}", "a".repeat(100)));
}

#[test]
fn subtasks_query_is_scoped_to_the_parent_in_rank_order() {
    assert_eq!(subtasks_query(&key("abc-1")), "parent = \"ABC-1\" ORDER BY rank ASC");
}

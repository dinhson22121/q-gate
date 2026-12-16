use std::collections::BTreeMap;

use super::flow::{Action, ApiRequest, Check, Expected, HttpMethod, Target};
use super::flow_validation::{Earlier, FlowProblem, flag};

const NAME_MAX_CHARS: usize = 40;
const MAX_TIMEOUT_SECS: u32 = 120;
const FORBIDDEN_HEADERS: [&str; 4] = ["authorization", "cookie", "host", "proxy-authorization"];
const TOKEN_PUNCTUATION: &str = "!#$%&'*+-.^_`|~";

pub(super) fn check_action(step_id: &str, action: &Action, earlier: &Earlier, problems: &mut Vec<FlowProblem>) {
    match action {
        Action::ApiCall { request } => check_request(step_id, request, problems),
        Action::OpenPage { path } => check_path(step_id, path, problems),
        Action::Fill { target, .. } | Action::Click { target } => {
            check_target(step_id, target, problems);
            check_page_open(step_id, earlier, problems);
        }
        Action::Remember { name, step, pointer } => check_remember(step_id, name, step, pointer, earlier, problems),
        Action::Check { check } => check_assertion(step_id, check, earlier, problems),
        Action::WaitUntil { request, pointer, expected, timeout_secs } => {
            check_wait(step_id, request, pointer, expected, *timeout_secs, earlier, problems)
        }
    }
}

fn check_request(step_id: &str, request: &ApiRequest, problems: &mut Vec<FlowProblem>) {
    check_path(step_id, &request.path, problems);
    check_headers(step_id, &request.headers, problems);
}

fn check_path(step_id: &str, path: &str, problems: &mut Vec<FlowProblem>) {
    let starts_at_origin = path.starts_with('/') && !path.starts_with("//");
    let is_clean = !path.contains("..")
        && !path.contains(['\\', '#'])
        && !path.contains("://")
        && !path.chars().any(|c| c.is_whitespace() || c.is_control());
    if !(starts_at_origin && is_clean) {
        flag(
            problems,
            Some(step_id),
            "path must start with a single '/' and contain no backslash, '#', whitespace, '..' or scheme",
        );
    }
}

fn check_headers(step_id: &str, headers: &BTreeMap<String, String>, problems: &mut Vec<FlowProblem>) {
    for (name, value) in headers {
        if !is_token(name) {
            flag(problems, Some(step_id), format!("header name '{name}' is not a valid token"));
        } else if FORBIDDEN_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            flag(problems, Some(step_id), format!("header '{name}' may not be set by a flow"));
        }
        if value.chars().any(|c| c == '\r' || c == '\n') {
            flag(problems, Some(step_id), format!("header '{name}' value must not contain CR or LF"));
        }
    }
}

fn check_target(step_id: &str, target: &Target, problems: &mut Vec<FlowProblem>) {
    if let Target::Role { role, .. } = target
        && !role.chars().all(|c| c.is_ascii_lowercase() || c == '-')
    {
        flag(problems, Some(step_id), "target role must be a lower-case ARIA role such as 'button'");
    }
    let is_blank = match target {
        Target::Role { role, name } => is_blank(role) || is_blank(name),
        Target::Label { text } => is_blank(text),
    };
    if is_blank {
        flag(problems, Some(step_id), "target must not be blank");
    }
}

fn check_page_open(step_id: &str, earlier: &Earlier, problems: &mut Vec<FlowProblem>) {
    if !earlier.page_open {
        flag(problems, Some(step_id), "needs an earlier open_page step");
    }
}

fn check_remember(
    step_id: &str,
    name: &str,
    source: &str,
    pointer: &str,
    earlier: &Earlier,
    problems: &mut Vec<FlowProblem>,
) {
    if !is_variable_name(name) {
        flag(
            problems,
            Some(step_id),
            format!("remember name must be 1-{NAME_MAX_CHARS} characters of a-z, A-Z, 0-9 or '_'"),
        );
    } else if earlier.remembered.contains(name) {
        flag(problems, Some(step_id), format!("'{name}' is already remembered"));
    }
    check_api_reference(step_id, source, earlier, problems);
    check_pointer(step_id, pointer, problems);
}

fn check_assertion(step_id: &str, check: &Check, earlier: &Earlier, problems: &mut Vec<FlowProblem>) {
    match check {
        Check::TextVisible { text } => {
            if is_blank(text) {
                flag(problems, Some(step_id), "text must not be blank");
            }
            check_page_open(step_id, earlier, problems);
        }
        Check::StatusIs { step, status } => {
            check_api_reference(step_id, step, earlier, problems);
            if !(100..=599).contains(status) {
                flag(problems, Some(step_id), "status must be 100-599");
            }
        }
        Check::ValueIs { step, pointer, expected } => {
            check_api_reference(step_id, step, earlier, problems);
            check_pointer(step_id, pointer, problems);
            check_expected(step_id, expected, earlier, problems);
        }
    }
}

fn check_wait(
    step_id: &str,
    request: &ApiRequest,
    pointer: &str,
    expected: &Expected,
    timeout_secs: u32,
    earlier: &Earlier,
    problems: &mut Vec<FlowProblem>,
) {
    if request.method != HttpMethod::Get {
        flag(problems, Some(step_id), "wait_until must use GET");
    }
    check_request(step_id, request, problems);
    check_pointer(step_id, pointer, problems);
    check_expected(step_id, expected, earlier, problems);
    if !(1..=MAX_TIMEOUT_SECS).contains(&timeout_secs) {
        flag(problems, Some(step_id), format!("timeout_secs must be 1-{MAX_TIMEOUT_SECS}"));
    }
}

fn check_api_reference(step_id: &str, source: &str, earlier: &Earlier, problems: &mut Vec<FlowProblem>) {
    if !earlier.api_calls.contains(source) {
        flag(problems, Some(step_id), format!("refers to '{source}', which is not an earlier api_call step"));
    }
}

fn check_expected(step_id: &str, expected: &Expected, earlier: &Earlier, problems: &mut Vec<FlowProblem>) {
    let Expected::Remembered { name, .. } = expected else { return };
    if !earlier.remembered.contains(name) {
        flag(problems, Some(step_id), format!("'{name}' is not remembered by an earlier step"));
    }
}

fn check_pointer(step_id: &str, pointer: &str, problems: &mut Vec<FlowProblem>) {
    if !(pointer.is_empty() || pointer.starts_with('/')) {
        flag(problems, Some(step_id), "JSON pointer must be empty or start with '/'");
    }
}

fn is_token(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || TOKEN_PUNCTUATION.contains(c))
}

fn is_variable_name(name: &str) -> bool {
    (1..=NAME_MAX_CHARS).contains(&name.chars().count()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_blank(value: &str) -> bool {
    value.trim().is_empty()
}

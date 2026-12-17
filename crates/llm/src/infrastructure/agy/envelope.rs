use serde::Deserialize;
use serde_json::Value;

use crate::infrastructure::cli::classify_failure;
use crate::{LlmError, Usage};

const STATUS_SUCCESS: &str = "SUCCESS";
const STATUS_INVALID: &str = "INVALID";
const STATUS_CANCELED: &str = "CANCELED";
const STATUS_INTERRUPTED: &str = "INTERRUPTED";
const AUTH_ERROR_MESSAGE: &str = "not logged in to agy; run `docker compose exec -it qgate qgate-agy-login`";

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct AgyUsage {
    input_tokens: u64,
    output_tokens: u64,
    thinking_tokens: u64,
    cache_read_tokens: u64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct AgyResult {
    status: String,
    response: Option<String>,
    error: Option<String>,
    structured_output: Option<Value>,
    usage: AgyUsage,
}

#[derive(Debug, Deserialize)]
struct StreamEvent {
    event: String,
    result: Option<AgyResult>,
}

#[derive(Debug)]
pub(super) struct AgyAnswer {
    pub payload: Value,
    pub usage: Usage,
    pub cost_usd: f64,
}

impl AgyResult {
    pub(super) fn parse_stream(stdout: &str) -> Option<Self> {
        let mut last = None;
        for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Ok(event) = serde_json::from_str::<StreamEvent>(line)
                && event.event == "result"
                && let Some(result) = event.result
            {
                last = Some(result);
            }
        }
        if last.is_some() {
            return last;
        }
        serde_json::from_str::<Self>(stdout.trim()).ok().filter(|r| !r.status.is_empty())
    }

    pub(super) fn into_answer(self) -> Result<AgyAnswer, LlmError> {
        let detail = self.error.as_deref().or(self.response.as_deref()).unwrap_or_default().trim();
        match self.status.as_str() {
            STATUS_SUCCESS => {
                let usage = Usage {
                    input_tokens: self.usage.input_tokens,
                    output_tokens: self.usage.output_tokens.saturating_add(self.usage.thinking_tokens),
                    cache_read_tokens: self.usage.cache_read_tokens,
                    cache_write_tokens: 0,
                };
                let payload = match self.structured_output {
                    Some(value) => value,
                    None => Value::String(self.response.unwrap_or_default()),
                };
                Ok(AgyAnswer { payload, usage, cost_usd: 0.0 })
            }
            STATUS_INVALID => Err(classify_invalid(detail)),
            STATUS_CANCELED | STATUS_INTERRUPTED => {
                Err(LlmError::Unavailable(format!("agy run {}: {detail}", self.status.to_lowercase())))
            }
            _ => Err(classify_agy_failure(detail)),
        }
    }
}

fn classify_invalid(detail: &str) -> LlmError {
    if detail.to_ascii_lowercase().contains("schema") {
        return LlmError::InvalidResponse(detail.to_string());
    }
    LlmError::Rejected(detail.to_string())
}

pub(super) fn classify_agy_failure(detail: &str) -> LlmError {
    let trimmed = detail.trim();
    let lower = trimmed.to_ascii_lowercase();
    if looks_unauthenticated(&lower) {
        return LlmError::Unavailable(format!("{AUTH_ERROR_MESSAGE} ({trimmed})"));
    }
    if lower.contains("schema") {
        return LlmError::InvalidResponse(trimmed.to_string());
    }
    if lower.contains("quota") || lower.contains("resource_exhausted") || lower.contains("429") {
        return classify_failure(Some(429), trimmed);
    }
    classify_failure(None, trimmed)
}

fn looks_unauthenticated(lower: &str) -> bool {
    ["not signed in", "not logged in", "agy login", "unauthenticated", "authentication", "keyring", "oauth"]
        .iter()
        .any(|needle| lower.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM_SUCCESS: &str = include_str!("fixtures/stream_success.jsonl");
    const ERROR_AUTH: &str = include_str!("fixtures/error_auth.jsonl");
    const ERROR_INVALID: &str = include_str!("fixtures/error_invalid.jsonl");
    const ERROR_RATE_LIMIT: &str = include_str!("fixtures/error_rate_limit.jsonl");

    fn parse(raw: &str) -> Result<AgyAnswer, LlmError> {
        AgyResult::parse_stream(raw).expect("fixture parses").into_answer()
    }

    #[test]
    fn stream_success_fixture_parses_structured_output_usage_and_zero_cost() {
        let answer = parse(STREAM_SUCCESS).unwrap();
        assert_eq!(answer.payload["answer"], "ok");
        assert_eq!(answer.usage.input_tokens, 2648);
        assert_eq!(answer.usage.output_tokens, 73);
        assert_eq!(answer.usage.cache_read_tokens, 1200);
        assert_eq!(answer.usage.cache_write_tokens, 0);
        assert_eq!(answer.cost_usd, 0.0);
    }

    #[test]
    fn auth_error_fixture_maps_to_unavailable_with_login_hint() {
        match parse(ERROR_AUTH) {
            Err(LlmError::Unavailable(msg)) => {
                assert!(msg.contains("not logged in"), "{msg}");
                assert!(msg.contains("qgate-agy-login"), "{msg}");
            }
            other => panic!("expected Unavailable auth error, got {other:?}"),
        }
    }

    #[test]
    fn invalid_status_maps_to_rejected_or_invalid_response() {
        assert!(matches!(parse(ERROR_INVALID), Err(LlmError::Rejected(m)) if m.contains("bad-model-1")));
        let schema_err = r#"{"status":"INVALID","error":"output failed schema validation"}"#;
        assert!(matches!(parse(schema_err), Err(LlmError::InvalidResponse(m)) if m.contains("schema")));
    }

    #[test]
    fn rate_limit_and_canceled_statuses_map_to_expected_errors() {
        match parse(ERROR_RATE_LIMIT) {
            Err(LlmError::RateLimited { resets_at, .. }) => {
                assert_eq!(resets_at.as_deref(), Some("5:00pm UTC"));
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }
        let canceled = r#"{"status":"CANCELED","error":"timed out"}"#;
        assert!(matches!(parse(canceled), Err(LlmError::Unavailable(m)) if m.contains("canceled")));
    }

    #[test]
    fn non_json_stdout_returns_none() {
        assert!(AgyResult::parse_stream("fatal: bad flag").is_none());
    }
}

use std::path::PathBuf;
use std::time::Duration;

use crate::{LlmError, is_pinned_model_id};

pub const DEFAULT_AGY_BIN: &str = "agy";
pub const DEFAULT_AGY_MODEL: &str = "gemini-4-neon-medium";

#[derive(Debug, Clone, PartialEq)]
pub struct AgyConfig {
    pub agy_bin: PathBuf,
    pub model: String,
    pub timeout: Duration,
    pub work_dir: Option<PathBuf>,
}

impl Default for AgyConfig {
    fn default() -> Self {
        Self {
            agy_bin: PathBuf::from(DEFAULT_AGY_BIN),
            model: DEFAULT_AGY_MODEL.into(),
            timeout: Duration::from_secs(600),
            work_dir: None,
        }
    }
}

impl AgyConfig {
    pub fn validate(&self) -> Result<(), LlmError> {
        let invalid = |what: String| Err(LlmError::Rejected(format!("invalid agy CLI settings: {what}")));
        if self.agy_bin.as_os_str().is_empty() {
            return invalid("agy_bin is empty".into());
        }
        if self.model.trim().is_empty() {
            return invalid("model is empty".into());
        }
        if self.model.starts_with('-') {
            return invalid(format!("model must not start with '-', got {:?}", self.model));
        }
        if !is_pinned_model_id(&self.model) {
            return invalid(format!(
                "model must be a full, pinned model id such as gemini-4-neon-medium, got {:?}",
                self.model
            ));
        }
        if self.timeout.is_zero() {
            return invalid("timeout must be positive".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_valid() {
        assert_eq!(AgyConfig::default().validate(), Ok(()));
    }

    #[test]
    fn rejects_invalid_fields() {
        let base = AgyConfig::default;
        let reason = |c: AgyConfig| match c.validate() {
            Err(LlmError::Rejected(r)) => r,
            other => panic!("expected Rejected, got {other:?}"),
        };
        assert!(reason(AgyConfig { agy_bin: PathBuf::new(), ..base() }).contains("agy_bin"));
        assert!(reason(AgyConfig { model: " ".into(), ..base() }).contains("model"));
        assert!(reason(AgyConfig { model: "--bad".into(), ..base() }).contains("model"));
        assert!(reason(AgyConfig { model: "neon".into(), ..base() }).contains("pinned"));
        assert!(reason(AgyConfig { timeout: Duration::ZERO, ..base() }).contains("timeout"));
    }
}

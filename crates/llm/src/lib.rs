mod application;
mod domain;
mod infrastructure;

#[cfg(any(test, feature = "test-support"))]
pub use application::FakeModel;
pub use application::{MeteredModel, StructuredModel, UsageMeter};
pub use domain::error::{LlmError, USAGE_LIMIT_PREFIX};
pub use domain::message::{ContentPart, Structured, SystemBlock};
pub use domain::model_id::is_pinned_model_id;
pub use domain::tools::{LoopLimits, LoopOutcome, LoopStop, ToolHandler, ToolOutput, ToolSpec};
pub use domain::untrusted::{escape_tags, neutralize_closing_tags};
pub use domain::usage::Usage;
pub use infrastructure::agy::{AGY_REQUIRED_FLAGS, AgyCliModel, AgyConfig};
pub use infrastructure::cli::{CLAUDE_REQUIRED_FLAGS, CliClient, CliConfig, estimate_input_tokens, tokens_for_chars};
pub use infrastructure::cli::{MAX_OUTPUT_BYTES, exceeded_cap, read_capped, scrub_child_env};
pub use infrastructure::cli::{classify_failure as classify_cli_failure, envelope_consumption};

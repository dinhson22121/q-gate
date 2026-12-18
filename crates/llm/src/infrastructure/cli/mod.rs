mod bounded;
mod client;
mod config;
mod env;
mod envelope;

pub use bounded::{MAX_OUTPUT_BYTES, exceeded_cap, read_capped};
pub use client::{CLAUDE_REQUIRED_FLAGS, CliClient, estimate_input_tokens, tokens_for_chars};
pub use config::CliConfig;
pub use env::scrub_child_env;
pub use envelope::{classify_failure, envelope_consumption};

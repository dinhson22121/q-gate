use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckSpec {
    pub name: String,
    pub command: Vec<String>,
    pub required: bool,
    pub timeout_secs: u64,
    pub when_files: Vec<String>,
}

pub const MAX_WHEN_FILES: usize = 20;
pub const MAX_WHEN_FILE_CHARS: usize = 200;

impl CheckSpec {
    pub fn applies(&self, exists: impl Fn(&str) -> bool) -> bool {
        self.when_files.is_empty()
            || self
                .when_files
                .iter()
                .take(MAX_WHEN_FILES)
                .filter(|path| path.chars().count() <= MAX_WHEN_FILE_CHARS)
                .any(|path| exists(path))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    Passed,
    Failed,
    TimedOut,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckResult {
    pub name: String,
    pub required: bool,
    pub outcome: CheckOutcome,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub output_tail: String,
}

impl CheckResult {
    pub fn is_blocking(&self) -> bool {
        self.required && self.outcome != CheckOutcome::Passed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(required: bool, outcome: CheckOutcome) -> CheckResult {
        CheckResult { name: "t".into(), required, outcome, exit_code: None, duration_ms: 0, output_tail: String::new() }
    }

    #[test]
    fn a_check_without_conditions_always_applies_and_one_with_files_needs_any_of_them() {
        let spec = |when: &[&str]| CheckSpec {
            name: "t".into(),
            command: vec!["x".into()],
            required: true,
            timeout_secs: 1,
            when_files: when.iter().map(|s| s.to_string()).collect(),
        };
        assert!(spec(&[]).applies(|_| false));
        assert!(spec(&["go.mod", "Cargo.toml"]).applies(|p| p == "Cargo.toml"));
        assert!(!spec(&["go.mod"]).applies(|p| p == "Cargo.toml"));
    }

    #[test]
    fn the_number_and_length_of_when_files_entries_are_capped() {
        let spec = |when: Vec<String>| CheckSpec {
            name: "t".into(),
            command: vec!["x".into()],
            required: true,
            timeout_secs: 1,
            when_files: when,
        };
        let many: Vec<String> = (0..=MAX_WHEN_FILES).map(|n| format!("f{n}")).collect();
        let last = format!("f{MAX_WHEN_FILES}");
        assert!(!spec(many).applies(|p| p == last));
        let long = "a".repeat(MAX_WHEN_FILE_CHARS + 1);
        assert!(!spec(vec![long.clone()]).applies(|p| p == long));
    }

    #[test]
    fn only_required_non_passing_checks_block() {
        assert!(result(true, CheckOutcome::Failed).is_blocking());
        assert!(result(true, CheckOutcome::TimedOut).is_blocking());
        assert!(result(true, CheckOutcome::Error).is_blocking());
        assert!(!result(true, CheckOutcome::Passed).is_blocking());
        assert!(!result(false, CheckOutcome::Failed).is_blocking());
    }
}

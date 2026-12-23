use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use futures::future::BoxFuture;

use super::runner::{ToolRunner, path_arg, unreadable_note};
use crate::application::{CheckInput, CheckOutcome, QualityCheck};
use crate::domain::parsers::gitleaks;
use crate::domain::{Language, QualityTool};

const CONFIG_FILES: [&str; 2] = [".gitleaks.toml", ".gitleaksignore"];
const CONFIG_ENV: &str = "GITLEAKS_CONFIG_TOML";
const DEFAULT_RULES: &str = "[extend]\nuseDefault = true\n";

pub struct GitleaksCheck {
    runner: ToolRunner,
    binary: Option<PathBuf>,
}

impl GitleaksCheck {
    pub fn new(runner: ToolRunner, binary: Option<PathBuf>) -> Self {
        Self { runner, binary }
    }

    fn argv(binary: &Path, source: &str) -> Vec<String> {
        let args = [
            "dir",
            source,
            "--redact",
            "--ignore-gitleaks-allow",
            "--report-format",
            "json",
            "--report-path",
            "-",
            "--no-banner",
            "--log-level",
            "error",
            "--exit-code",
            "0",
        ];
        std::iter::once(path_arg(binary)).chain(args.map(String::from)).collect()
    }

    async fn check(&self, input: &CheckInput<'_>) -> CheckOutcome {
        if input.request.changed_files.is_empty() {
            return CheckOutcome::default();
        }
        let Some(binary) = &self.binary else {
            return CheckOutcome::skipped(
                "gitleaks is not installed: secret scan skipped (add `quality` to QGATE_TOOLCHAINS)",
            );
        };
        let edits_config =
            input.changes.paths().any(|path| CONFIG_FILES.contains(&path.rsplit('/').next().unwrap_or(path)));
        let snapshot = path_arg(input.snapshot());
        // Entries of .gitleaksignore name relative paths, so they do not match a scan of the absolute path.
        let (source, env) = if edits_config {
            (snapshot.as_str(), BTreeMap::from([(CONFIG_ENV.to_string(), DEFAULT_RULES.to_string())]))
        } else {
            (".", BTreeMap::new())
        };
        let argv = Self::argv(binary, source);
        let result = match self.runner.run_with_env("gitleaks", argv, input.snapshot(), env).await {
            Ok(result) => result,
            Err(note) => return CheckOutcome::skipped(note),
        };
        let mut outcome = match gitleaks::parse(&result.output_tail, input.snapshot()) {
            Some(findings) => CheckOutcome::found(findings),
            None => match gitleaks::parse_cut(&result.output_tail, input.snapshot()) {
                findings if findings.is_empty() => return CheckOutcome::skipped(unreadable_note("gitleaks", &result)),
                findings => CheckOutcome {
                    findings,
                    notes: vec!["the gitleaks report was too large: only its last findings were read".into()],
                },
            },
        };
        if edits_config {
            outcome.notes.push(
                "this change edits the gitleaks config/ignore list, so it was scanned with the default rules; \
                 review the edit, it applies to later changes"
                    .into(),
            );
        }
        outcome
    }
}

impl QualityCheck for GitleaksCheck {
    fn tool(&self) -> QualityTool {
        QualityTool::Gitleaks
    }

    fn languages(&self) -> &'static [Language] {
        &[]
    }

    fn run<'a>(&'a self, input: &'a CheckInput<'a>) -> BoxFuture<'a, CheckOutcome> {
        Box::pin(self.check(input))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::application::QualityRequest;
    use crate::domain::{ChangeIndex, ChangedFile};
    use qgate_sandbox::application::ExecResult;
    use qgate_sandbox::application::fakes::RecordingBackend;

    const REPORT: &str = include_str!("../fixtures/gitleaks.json");

    fn run(
        binary: Option<&str>,
        backend: Arc<RecordingBackend>,
        files: Vec<ChangedFile>,
    ) -> (CheckOutcome, Arc<RecordingBackend>) {
        let check = GitleaksCheck::new(ToolRunner::new(backend.clone(), 60), binary.map(PathBuf::from));
        let request =
            QualityRequest { snapshot: "/snap".into(), base_sha: None, head_sha: "h".into(), changed_files: files };
        let changes = ChangeIndex::new(&request.changed_files);
        let languages = Default::default();
        let input = CheckInput { request: &request, changes: &changes, languages: &languages };
        let outcome = tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(check.check(&input));
        (outcome, backend)
    }

    fn backend(output: &str) -> Arc<RecordingBackend> {
        Arc::new(RecordingBackend::answering(ExecResult {
            exit_code: Some(0),
            output_tail: output.into(),
            ..Default::default()
        }))
    }

    fn touched(path: &str) -> ChangedFile {
        ChangedFile::new(path, true, Default::default())
    }

    #[test]
    fn scans_the_snapshot_and_parses_the_report() {
        let (outcome, backend) = run(Some("/tc/gitleaks"), backend(REPORT), vec![touched("a.go")]);
        assert_eq!(outcome.findings.len(), 1);
        assert!(outcome.notes.is_empty());
        let request = backend.requests.lock().unwrap()[0].clone();
        assert_eq!(request.cwd, Path::new("/snap"));
        assert_eq!(&request.argv[..3], ["/tc/gitleaks", "dir", "."]);
        assert!(request.argv.contains(&"--redact".to_string()));
        assert!(request.argv.contains(&"--ignore-gitleaks-allow".to_string()));
        assert!(request.env.is_empty());
    }

    #[test]
    fn a_change_that_edits_the_config_is_scanned_with_the_default_rules() {
        for path in [".gitleaks.toml", ".gitleaksignore"] {
            let (outcome, backend) = run(Some("/tc/gitleaks"), backend(REPORT), vec![touched(path)]);
            assert_eq!(outcome.findings.len(), 1);
            let request = backend.requests.lock().unwrap()[0].clone();
            assert_eq!(&request.argv[..3], ["/tc/gitleaks", "dir", "/snap"], "{path}");
            assert_eq!(request.env[CONFIG_ENV], DEFAULT_RULES);
        }
    }

    #[test]
    fn a_cut_report_keeps_its_findings_and_says_so() {
        let cut = REPORT.trim_start_matches(['[', '\n']);
        let (outcome, _) = run(Some("/tc/gitleaks"), backend(cut), vec![touched("a.go")]);
        assert_eq!(outcome.findings.len(), 1);
        assert!(outcome.notes[0].contains("too large"));
    }

    #[test]
    fn not_installed_is_a_note_and_nothing_runs() {
        let (outcome, backend) = run(None, backend(REPORT), vec![touched("a.go")]);
        assert!(outcome.findings.is_empty());
        assert!(outcome.notes[0].starts_with("gitleaks is not installed"));
        assert!(backend.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn nothing_changed_means_nothing_to_scan() {
        let (outcome, backend) = run(Some("/tc/gitleaks"), backend(REPORT), vec![]);
        assert_eq!(outcome, CheckOutcome::default());
        assert!(backend.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn unreadable_output_is_a_note_and_config_edits_are_flagged() {
        let (outcome, _) = run(Some("/tc/gitleaks"), backend("boom"), vec![touched("a.go")]);
        assert!(outcome.notes[0].starts_with("gitleaks produced no readable report"));
        let (outcome, _) = run(Some("/tc/gitleaks"), backend("[]"), vec![touched("sub/.gitleaks.toml")]);
        assert!(outcome.notes[0].contains("gitleaks config"));
    }
}

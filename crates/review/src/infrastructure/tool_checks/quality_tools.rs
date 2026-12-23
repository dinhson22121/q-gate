use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use futures::future::BoxFuture;

use super::finding_mapper::quality_finding_to_finding;
use crate::application::{QualityChecks, QualityRequest, ToolOutcome};
use crate::domain::change_set::{ChangeSet, ChangeStatus, DiffLine};
use crate::domain::language::Language;
use qgate_quality::{
    ChangedFile, ImportBoundary, Language as QualityLanguage, QualityConfig, QualityRequest as ToolRequest,
    ToolchainPaths,
};
use qgate_sandbox::application::ExecBackend;

const TOOLCHAINS_DIR: &str = "/toolchains";

pub struct QualityTools {
    exec: Arc<dyn ExecBackend>,
    languages: Vec<QualityLanguage>,
    boundaries: Vec<ImportBoundary>,
    toolchains: ToolchainPaths,
}

impl QualityTools {
    pub fn new(
        exec: Arc<dyn ExecBackend>,
        languages: &[Language],
        boundaries: Vec<ImportBoundary>,
        toolchains: ToolchainPaths,
    ) -> Self {
        Self { exec, languages: quality_languages(languages), boundaries, toolchains }
    }

    pub fn discover_toolchains() -> ToolchainPaths {
        ToolchainPaths::discover(Path::new(TOOLCHAINS_DIR), std::env::var("PATH").ok().as_deref())
    }
}

impl QualityChecks for QualityTools {
    fn run<'a>(&'a self, request: &'a QualityRequest<'a>) -> BoxFuture<'a, ToolOutcome> {
        Box::pin(async move {
            let config = QualityConfig::new(self.languages.iter().copied(), self.toolchains.clone())
                .with_boundaries(self.boundaries.clone());
            let tool_request = ToolRequest {
                snapshot: request.snapshot.to_path_buf(),
                base_sha: request.base_sha.map(String::from),
                head_sha: request.head_sha.to_string(),
                changed_files: changed_files(request.changes),
            };
            let report = qgate_quality::build(self.exec.clone(), config).execute(&tool_request).await;
            ToolOutcome {
                findings: report.findings.iter().map(quality_finding_to_finding).collect(),
                notes: report.notes,
            }
        })
    }
}

fn quality_languages(configured: &[Language]) -> Vec<QualityLanguage> {
    let mut languages: Vec<QualityLanguage> = configured
        .iter()
        .filter_map(|l| match l {
            Language::Go => Some(QualityLanguage::Go),
            Language::Java => Some(QualityLanguage::Java),
            _ => None,
        })
        .collect();
    languages.dedup();
    languages
}

fn changed_files(changes: &ChangeSet) -> Vec<ChangedFile> {
    changes
        .files
        .iter()
        .filter(|f| f.status != ChangeStatus::Deleted && !f.is_binary)
        .map(|f| {
            let added: BTreeMap<u32, String> = f
                .hunks
                .iter()
                .flat_map(|h| &h.lines)
                .filter_map(|line| match line {
                    DiffLine::Added { new_line, text } => Some((*new_line, text.clone())),
                    _ => None,
                })
                .collect();
            ChangedFile::new(f.path.clone(), f.status == ChangeStatus::Added, added)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::change_set::{FileChange, Hunk};
    use qgate_sandbox::application::ExecResult;
    use qgate_sandbox::application::fakes::RecordingBackend;

    fn file(path: &str, status: ChangeStatus, lines: Vec<DiffLine>) -> FileChange {
        FileChange {
            path: path.into(),
            status,
            is_binary: false,
            is_oversized: false,
            hunks: vec![Hunk { header: "@@".into(), new_start: 1, lines }],
            new_content: None,
        }
    }

    fn added(new_line: u32, text: &str) -> DiffLine {
        DiffLine::Added { new_line, text: text.into() }
    }

    fn sample_changes() -> ChangeSet {
        let mut binary = file("logo.png", ChangeStatus::Added, vec![]);
        binary.is_binary = true;
        ChangeSet {
            files: vec![
                file("a.go", ChangeStatus::Modified, vec![added(3, "x := 1"), DiffLine::Removed { text: "y".into() }]),
                file("new.go", ChangeStatus::Added, vec![added(1, "package n")]),
                file("gone.go", ChangeStatus::Deleted, vec![DiffLine::Removed { text: "z".into() }]),
                binary,
            ],
            notes: Vec::new(),
        }
    }

    #[test]
    fn changed_files_keep_added_lines_and_drop_deleted_and_binary_for_quality() {
        let changed = changed_files(&sample_changes());
        let names: Vec<_> = changed.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(names, vec!["a.go", "new.go"]);
        assert_eq!(changed[0].added.get(&3).map(String::as_str), Some("x := 1"));
        assert!(!changed[0].is_new_file && changed[1].is_new_file);
    }

    #[test]
    fn only_languages_the_tools_support_are_selected() {
        let configured = [Language::Go, Language::Python, Language::Java, Language::Rust];
        assert_eq!(quality_languages(&configured), vec![QualityLanguage::Go, QualityLanguage::Java]);
        assert!(quality_languages(&[]).is_empty());
    }

    #[tokio::test]
    async fn missing_toolchains_become_notes_not_findings() {
        let dir = tempfile::tempdir().unwrap();
        let tools = QualityTools::new(
            Arc::new(RecordingBackend::answering(ExecResult::default())),
            &[Language::Go],
            Vec::new(),
            ToolchainPaths::default(),
        );
        let changes = sample_changes();
        let request =
            QualityRequest { snapshot: dir.path(), base_sha: None, head_sha: &"h".repeat(40), changes: &changes };
        let outcome = tools.run(&request).await;
        assert!(outcome.findings.is_empty());
        assert!(outcome.notes.iter().any(|n| n.contains("not installed")), "{:?}", outcome.notes);
    }
}

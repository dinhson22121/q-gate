pub mod change_exporter;
pub mod claude_base_model;
pub mod commit_workspace;
pub mod fs_base_store;
pub mod fs_cases;
pub mod git;
pub mod git_codebase;
pub mod git_workspace;
pub mod history_source;
pub mod merge_candidates;
pub mod merge_detector;
pub mod sqlite_auto_imports;
pub mod sqlite_local_cases;
pub mod sqlite_store;
pub mod sqlite_unfinished;

pub use change_exporter::GitChangeExporter;
pub use claude_base_model::ClaudeBaseModel;
pub use commit_workspace::GitCommitWorkspace;
pub use fs_base_store::FsBaseStore;
pub use fs_cases::FsCaseRepository;
pub use git_codebase::GitCodebase;
pub use git_workspace::GitWorkspace;
pub use history_source::HistoryRunSource;
pub use merge_candidates::HistoryMergeCandidates;
pub use sqlite_store::SqliteEvalStore;

#[cfg(test)]
mod golden_cases_tests;

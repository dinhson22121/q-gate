use std::fs;
use std::path::Path;

use futures::future::BoxFuture;

use super::change_exporter::export_range;
use super::git::user_repo_text;
use super::git_workspace::build_repo;
use crate::application::{BaseFile, CommitWorkspace, EvalError, MaterializedRepo};
use crate::domain::local_case::LocalCase;

const TREE_PREFIX: &str = "qgate-local-tree-";

pub struct GitCommitWorkspace;

impl CommitWorkspace for GitCommitWorkspace {
    fn materialize<'a>(&'a self, case: &'a LocalCase) -> BoxFuture<'a, Result<MaterializedRepo, EvalError>> {
        Box::pin(materialize(case))
    }
}

async fn materialize(case: &LocalCase) -> Result<MaterializedRepo, EvalError> {
    let repo = Path::new(&case.repo_path);
    if !repo.is_dir() {
        return Err(unavailable(format!("repository {} is no longer mounted", case.repo_path)));
    }
    for commit in [&case.base_commit, &case.head_commit] {
        let revision = format!("{commit}^{{commit}}");
        if user_repo_text(repo, &["rev-parse", "--verify", "--quiet", &revision]).await.is_err() {
            return Err(unavailable(format!("commit {commit} is no longer in {}", case.repo_path)));
        }
    }
    let change = export_range(repo, &case.base_commit, &case.head_commit).await?;
    let tree = tempfile::Builder::new()
        .prefix(TREE_PREFIX)
        .tempdir()
        .map_err(|e| EvalError::Workspace(format!("cannot create a temp dir: {e}")))?;
    write_tree(tree.path(), &change.base_files)?;
    build_repo(&case.id, tree.path(), &change.patch).await
}

fn unavailable(reason: String) -> EvalError {
    EvalError::CommitUnavailable(reason)
}

fn write_tree(root: &Path, files: &[BaseFile]) -> Result<(), EvalError> {
    for file in files {
        let target = root.join(&file.path);
        let parent = target.parent().unwrap_or(root);
        fs::create_dir_all(parent)
            .map_err(|e| EvalError::Workspace(format!("cannot create {}: {e}", parent.display())))?;
        fs::write(&target, &file.bytes)
            .map_err(|e| EvalError::Workspace(format!("cannot write {}: {e}", target.display())))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::*;
    use crate::domain::case::{ExpectedFinding, GoldenCase};
    use crate::domain::local_case::{LocalCaseInput, LocalCaseOrigin};
    use crate::infrastructure::git::git_text;
    use qgate_review::application::Category;

    async fn git(dir: &Path, args: &[&str]) -> String {
        git_text(dir, args).await.unwrap()
    }

    async fn repo_with_two_commits() -> (tempfile::TempDir, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]).await;
        std::fs::write(root.join("a.txt"), "hello world\n").unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/b.txt"), "b\n").unwrap();
        git(root, &["add", "-A"]).await;
        git(root, &["commit", "-q", "-m", "base"]).await;
        let base = git(root, &["rev-parse", "HEAD"]).await;
        std::fs::write(root.join("a.txt"), "hello world\nsecond line\n").unwrap();
        git(root, &["commit", "-q", "-am", "change"]).await;
        let head = git(root, &["rev-parse", "HEAD"]).await;
        (dir, base, head)
    }

    fn local_case(repo: &Path, base: &str, head: &str) -> LocalCase {
        LocalCase::new(
            LocalCaseInput {
                repo_name: "shop".into(),
                repo_path: repo.display().to_string(),
                base_commit: base.into(),
                head_commit: head.into(),
                origin: LocalCaseOrigin::Generated,
                case: GoldenCase {
                    id: "mine".into(),
                    description: String::new(),
                    language: "go".into(),
                    ticket: None,
                    rule: None,
                    criteria: Vec::new(),
                    expected: vec![ExpectedFinding {
                        file: "a.txt".into(),
                        line: 2,
                        line_tolerance: 3,
                        category: Category::Correctness,
                        min_severity: None,
                    }],
                    forbidden: Vec::new(),
                },
            },
            Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn materializes_the_base_and_head_commits_without_touching_the_user_repo() {
        let (dir, base, head) = repo_with_two_commits().await;
        let before = git(dir.path(), &["status", "--porcelain"]).await;

        let repo = GitCommitWorkspace.materialize(&local_case(dir.path(), &base, &head)).await.unwrap();

        assert_eq!(std::fs::read_to_string(repo.root.join("a.txt")).unwrap(), "hello world\nsecond line\n");
        assert!(repo.root.join("sub/b.txt").is_file());
        assert_eq!(git(&repo.root, &["show", &format!("{}:a.txt", repo.base)]).await, "hello world");
        assert_eq!(git(dir.path(), &["status", "--porcelain"]).await, before);
    }

    #[tokio::test]
    async fn a_commit_that_is_gone_is_reported_as_unavailable() {
        let (dir, base, _) = repo_with_two_commits().await;
        let gone = "0123456789abcdef0123456789abcdef01234567";

        let error = GitCommitWorkspace.materialize(&local_case(dir.path(), &base, gone)).await.err().unwrap();

        assert!(matches!(&error, EvalError::CommitUnavailable(m) if m.contains(gone)), "{error}");
    }

    #[tokio::test]
    async fn a_repo_that_is_no_longer_mounted_is_reported_as_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("moved-away");
        let commit = "0123456789abcdef0123456789abcdef01234567";

        let error = GitCommitWorkspace.materialize(&local_case(&missing, commit, commit)).await.err().unwrap();

        assert!(matches!(&error, EvalError::CommitUnavailable(m) if m.contains("no longer mounted")), "{error}");
    }
}

use std::collections::BTreeSet;
use std::path::Path;

use futures::future::BoxFuture;

use super::git::{is_safe_rev, user_repo_bytes, user_repo_text};
use crate::application::{Codebase, EvalError};
use crate::domain::eval_base::{CodeChanges, CodeFile, MAX_SOURCE_FILE_BYTES};

const FALLBACK_BRANCHES: [&str; 2] = ["main", "master"];
const REGULAR_FILE_MODES: [&str; 2] = ["100644", "100755"];

pub struct GitCodebase;

impl Codebase for GitCodebase {
    fn tip<'a>(&'a self, repo: &'a Path, base_branch: &'a str) -> BoxFuture<'a, Result<String, EvalError>> {
        Box::pin(tip(repo, base_branch))
    }

    fn paths<'a>(&'a self, repo: &'a Path, commit: &'a str) -> BoxFuture<'a, Result<Vec<String>, EvalError>> {
        Box::pin(paths(repo, commit))
    }

    fn read<'a>(
        &'a self,
        repo: &'a Path,
        commit: &'a str,
        paths: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<CodeFile>, EvalError>> {
        Box::pin(read(repo, commit, paths))
    }

    fn changes<'a>(
        &'a self,
        repo: &'a Path,
        from: &'a str,
        to: &'a str,
    ) -> BoxFuture<'a, Result<Option<CodeChanges>, EvalError>> {
        Box::pin(changes(repo, from, to))
    }
}

async fn resolve(repo: &Path, revision: &str) -> Option<String> {
    let commit = format!("{revision}^{{commit}}");
    user_repo_text(repo, &["rev-parse", "--verify", "--quiet", &commit]).await.ok()
}

async fn tip(repo: &Path, base_branch: &str) -> Result<String, EvalError> {
    if base_branch.is_empty()
        && let Some(commit) = resolve(repo, "refs/remotes/origin/HEAD").await
    {
        return Ok(commit);
    }
    let branches = [base_branch].into_iter().chain(FALLBACK_BRANCHES).filter(|branch| is_safe_rev(branch));
    for branch in branches {
        for revision in [format!("refs/remotes/origin/{branch}"), format!("refs/heads/{branch}")] {
            if let Some(commit) = resolve(repo, &revision).await {
                return Ok(commit);
            }
        }
    }
    Err(EvalError::InvalidInput(format!(
        "{} has no base branch (tried '{base_branch}', main and master)",
        repo.display()
    )))
}

async fn paths(repo: &Path, commit: &str) -> Result<Vec<String>, EvalError> {
    let listing = user_repo_bytes(repo, &["ls-tree", "-r", "-z", commit]).await?;
    Ok(String::from_utf8_lossy(&listing)
        .split('\0')
        .filter_map(|record| record.split_once('\t'))
        .filter(|(meta, _)| meta.split(' ').next().is_some_and(|mode| REGULAR_FILE_MODES.contains(&mode)))
        .map(|(_, path)| path.to_string())
        .collect())
}

async fn read(repo: &Path, commit: &str, paths: &[String]) -> Result<Vec<CodeFile>, EvalError> {
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let bytes = user_repo_bytes(repo, &["cat-file", "blob", &format!("{commit}:{path}")]).await?;
        if bytes.len() > MAX_SOURCE_FILE_BYTES || bytes.contains(&0) {
            continue;
        }
        if let Ok(content) = String::from_utf8(bytes) {
            files.push(CodeFile { path: path.clone(), content });
        }
    }
    Ok(files)
}

async fn changes(repo: &Path, from: &str, to: &str) -> Result<Option<CodeChanges>, EvalError> {
    if !is_safe_rev(from) || resolve(repo, from).await.is_none() {
        return Ok(None);
    }
    let output = user_repo_bytes(repo, &["diff", "--name-status", "--no-renames", "-z", from, to, "--"]).await?;
    let text = String::from_utf8_lossy(&output);
    let fields: Vec<&str> = text.split('\0').filter(|field| !field.is_empty()).collect();
    let with_status = |wanted: &dyn Fn(&str) -> bool| -> BTreeSet<String> {
        fields
            .as_chunks::<2>()
            .0
            .iter()
            .filter(|[status, _]| wanted(status))
            .map(|[_, path]| path.to_string())
            .collect()
    };
    Ok(Some(CodeChanges {
        modified: with_status(&|status| !matches!(status, "A" | "D")),
        deleted: with_status(&|status| status == "D"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::git::git_text;

    async fn commit_all(root: &Path) -> String {
        git_text(root, &["add", "-A"]).await.unwrap();
        git_text(root, &["commit", "-q", "-m", "c"]).await.unwrap();
        git_text(root, &["rev-parse", "HEAD"]).await.unwrap()
    }

    async fn repo() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        git_text(dir.path(), &["init", "-q", "-b", "main"]).await.unwrap();
        std::fs::write(dir.path().join("a.go"), "package a\n").unwrap();
        std::fs::write(dir.path().join("b.go"), "package b\n").unwrap();
        std::fs::write(dir.path().join("image.go"), [0u8, 1, 2]).unwrap();
        let commit = commit_all(dir.path()).await;
        (dir, commit)
    }

    #[tokio::test]
    async fn reads_the_text_files_of_the_base_branch_commit() {
        let (dir, commit) = repo().await;
        std::fs::write(dir.path().join("a.go"), "not committed\n").unwrap();

        let tip = GitCodebase.tip(dir.path(), "develop").await.unwrap();
        let paths = GitCodebase.paths(dir.path(), &tip).await.unwrap();
        let files = GitCodebase.read(dir.path(), &tip, &paths).await.unwrap();

        assert_eq!((tip, paths.len()), (commit, 3));
        assert_eq!(files.len(), 2, "binary content is left out");
        assert_eq!(files[0], CodeFile { path: "a.go".into(), content: "package a\n".into() });
    }

    #[tokio::test]
    async fn the_remote_branch_wins_over_the_local_one() {
        let (dir, first) = repo().await;
        git_text(dir.path(), &["update-ref", "refs/remotes/origin/main", &first]).await.unwrap();
        std::fs::write(dir.path().join("a.go"), "package changed\n").unwrap();
        commit_all(dir.path()).await;

        assert_eq!(GitCodebase.tip(dir.path(), "main").await.unwrap(), first);
    }

    #[tokio::test]
    async fn lists_what_changed_since_the_checkpoint() {
        let (dir, first) = repo().await;
        std::fs::write(dir.path().join("a.go"), "package changed\n").unwrap();
        std::fs::remove_file(dir.path().join("b.go")).unwrap();
        std::fs::write(dir.path().join("c.go"), "package c\n").unwrap();
        let second = commit_all(dir.path()).await;

        let changes = GitCodebase.changes(dir.path(), &first, &second).await.unwrap().unwrap();
        let lost = GitCodebase.changes(dir.path(), &"0".repeat(40), &second).await.unwrap();

        assert_eq!(changes.modified, BTreeSet::from(["a.go".to_string()]));
        assert_eq!(changes.deleted, BTreeSet::from(["b.go".to_string()]));
        assert!(lost.is_none());
    }
}

use std::path::{Path, PathBuf};

use futures::future::BoxFuture;

use qgate_review::infrastructure::snapshot::export_commit;
use qgate_review::infrastructure::working_tree_snapshot::export_working_tree;
use qgate_testing::application::ports::{ScenarioSnapshot, ScenarioSnapshots};

pub struct GitScenarioSnapshots {
    parent: PathBuf,
    include_working_tree: bool,
}

impl GitScenarioSnapshots {
    pub fn new(parent: PathBuf) -> Self {
        Self { parent, include_working_tree: false }
    }

    pub fn including_working_tree(self) -> Self {
        Self { include_working_tree: true, ..self }
    }
}

impl ScenarioSnapshots for GitScenarioSnapshots {
    fn create<'a>(&'a self, repo_root: &'a Path, commit: &'a str) -> BoxFuture<'a, Result<ScenarioSnapshot, String>> {
        Box::pin(async move {
            let snapshot = if self.include_working_tree {
                export_working_tree(repo_root, &self.parent).await
            } else {
                export_commit(repo_root, commit, &self.parent).await
            };
            let snapshot = snapshot.map_err(|e| format!("{e:#}"))?;
            Ok(ScenarioSnapshot::new(snapshot.path().to_path_buf(), snapshot))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;
    use qgate_review::infrastructure::snapshot::resolve_commit;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn repo_with(files: &[(&str, &str)]) -> TempDir {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q"]);
        for (path, content) in files {
            let full = repo.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, content).unwrap();
        }
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "-q", "-m", "first"]);
        repo
    }

    #[tokio::test]
    async fn scenario_snapshots_are_separate_fresh_exports() {
        let repo = repo_with(&[("a.txt", "committed")]);
        let sha = resolve_commit(repo.path(), "HEAD").await.unwrap();
        let parent = tempfile::tempdir().unwrap();
        let snapshots = GitScenarioSnapshots::new(parent.path().to_path_buf());

        let first = snapshots.create(repo.path(), &sha).await.unwrap();
        std::fs::write(first.path().join("a.txt"), "tampered").unwrap();
        let second = snapshots.create(repo.path(), &sha).await.unwrap();

        assert_ne!(first.path(), second.path());
        assert_eq!(std::fs::read_to_string(second.path().join("a.txt")).unwrap(), "committed");
        let path = first.path().to_path_buf();
        drop(first);
        assert!(!path.exists(), "removed when dropped");
        assert!(snapshots.create(repo.path(), "not-a-sha").await.unwrap_err().contains("invalid commit sha"));
    }
}

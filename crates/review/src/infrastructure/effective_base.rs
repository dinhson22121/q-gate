use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use tokio::process::Command;

use super::local_git::{git_error, run_git_with_env};
use crate::application::ports::SourceError;
use crate::domain::scope::{
    MergedBranch, clean_name_rev, collect_foreign_merges, excluded_branches_note, extract_branch_name, fallback_note,
    parse_first_parent_log,
};

const GIT_QUIET_MISS: i32 = 1;
const MERGE_TREE_CONFLICT: i32 = 1;
pub const MAX_EXCLUDED_COMMITS: usize = 50;
const LOG_FORMAT: &str = "--format=%H%x00%P%x00%s%x00";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExcludedCommit {
    pub parent: String,
    pub sha: String,
    pub subject: String,
}
const TEMP_OBJECTS_PREFIX: &str = "qgate-merge-objects-";

const SYNTHETIC_IDENTITY_ENV: &[(&str, &str)] = &[
    ("GIT_AUTHOR_NAME", "qgate"),
    ("GIT_AUTHOR_EMAIL", "qgate@invalid"),
    ("GIT_AUTHOR_DATE", "@0 +0000"),
    ("GIT_COMMITTER_NAME", "qgate"),
    ("GIT_COMMITTER_EMAIL", "qgate@invalid"),
    ("GIT_COMMITTER_DATE", "@0 +0000"),
];

pub(super) struct EffectiveBase {
    pub(super) rev: String,
    pub(super) objects: Option<TempObjectStore>,
    pub(super) notes: Vec<String>,
}

pub(super) struct TempObjectStore {
    _dir: TempDir,
    pub(super) object_dir: PathBuf,
    pub(super) alternate_dir: PathBuf,
}

impl TempObjectStore {
    async fn create(repo: &Path) -> Result<Self, SourceError> {
        let alternate_dir = repo_objects_dir(repo).await?;
        let dir = tempfile::Builder::new().prefix(TEMP_OBJECTS_PREFIX).tempdir()?;
        let object_dir = dir.path().to_path_buf();
        Ok(Self { _dir: dir, object_dir, alternate_dir })
    }

    pub(super) fn apply_env(&self, command: &mut Command) {
        command
            .env("GIT_OBJECT_DIRECTORY", &self.object_dir)
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &self.alternate_dir);
    }
}

pub(super) async fn resolve_effective_base(
    repo: &Path,
    merge_base: &str,
    main_ref: &str,
    head: &str,
) -> Result<EffectiveBase, SourceError> {
    let range = format!("{merge_base}..{head}");
    let output = run_git_with_env(repo, &["log", "--first-parent", LOG_FORMAT, &range, "--"], None, &[]).await?;
    if !output.status.success() {
        return Err(git_error(&output));
    }
    let commits = parse_first_parent_log(&String::from_utf8_lossy(&output.stdout));
    let other_parents: HashSet<&str> =
        commits.iter().flat_map(|c| c.parents.iter().skip(1)).map(String::as_str).collect();
    if other_parents.is_empty() {
        return Ok(passthrough(merge_base));
    }
    let mut on_main = HashSet::new();
    for parent in other_parents {
        if is_ancestor(repo, parent, main_ref).await? {
            on_main.insert(parent.to_owned());
        }
    }
    let mut rev_names = HashMap::new();
    for commit in &commits {
        if extract_branch_name(&commit.subject).is_some() {
            continue;
        }
        for parent in commit.parents.iter().skip(1) {
            if !on_main.contains(parent)
                && !rev_names.contains_key(parent)
                && let Some(name) = name_rev(repo, parent).await
            {
                rev_names.insert(parent.clone(), name);
            }
        }
    }
    let foreign = collect_foreign_merges(&commits, |sha| on_main.contains(sha), |sha| rev_names.get(sha).cloned());
    if foreign.is_empty() {
        return Ok(passthrough(merge_base));
    }
    build_merged_base(repo, merge_base, &foreign).await
}

fn passthrough(base: &str) -> EffectiveBase {
    EffectiveBase { rev: base.to_owned(), objects: None, notes: Vec::new() }
}

async fn build_merged_base(
    repo: &Path,
    merge_base: &str,
    foreign: &[MergedBranch],
) -> Result<EffectiveBase, SourceError> {
    let store = TempObjectStore::create(repo).await?;
    let mut acc_commit = merge_base.to_owned();
    let mut acc_tree = String::new();
    for (index, branch) in foreign.iter().enumerate() {
        let output = run_git_with_env(
            repo,
            &["merge-tree", "--write-tree", "--no-messages", &acc_commit, &branch.tip],
            Some(&store),
            &[],
        )
        .await?;
        if !output.status.success() {
            if output.status.code() == Some(MERGE_TREE_CONFLICT) {
                return Ok(EffectiveBase {
                    rev: merge_base.to_owned(),
                    objects: None,
                    notes: vec![fallback_note(foreign)],
                });
            }
            return Err(git_error(&output));
        }
        let tree = String::from_utf8_lossy(&output.stdout).lines().next().unwrap_or_default().trim().to_owned();
        if tree.is_empty() {
            return Err(SourceError::Git("git merge-tree --write-tree returned an empty tree id".into()));
        }
        acc_tree = tree;
        if index + 1 < foreign.len() {
            acc_commit = commit_tree(repo, &acc_tree, &acc_commit, &branch.tip, &store).await?;
        }
    }
    Ok(EffectiveBase { rev: acc_tree, objects: Some(store), notes: vec![excluded_branches_note(foreign)] })
}

pub(super) async fn resolve_excluded_base(
    repo: &Path,
    base: &str,
    exclude: &[ExcludedCommit],
) -> Result<EffectiveBase, SourceError> {
    if exclude.is_empty() {
        return Ok(passthrough(base));
    }
    if exclude.len() > MAX_EXCLUDED_COMMITS {
        return Ok(EffectiveBase {
            rev: base.to_owned(),
            objects: None,
            notes: vec![format!(
                "ticket scan spanned {} unrelated commit(s) between merges (above cap of {MAX_EXCLUDED_COMMITS}); reviewed full range without excluding intervening commits",
                exclude.len()
            )],
        });
    }
    let store = TempObjectStore::create(repo).await?;
    let mut acc_commit = base.to_owned();
    let mut acc_tree = String::new();
    for (index, item) in exclude.iter().enumerate() {
        let merge_base_arg = format!("--merge-base={}", item.parent);
        let output = run_git_with_env(
            repo,
            &["merge-tree", "--write-tree", "--no-messages", &merge_base_arg, &acc_commit, &item.sha],
            Some(&store),
            &[],
        )
        .await?;
        if !output.status.success() {
            let reason = if output.status.code() == Some(MERGE_TREE_CONFLICT) {
                format!(
                    "could not exclude unrelated commit {} ({}) due to merge conflict; reviewed full range between ticket merges",
                    short_sha(&item.sha),
                    item.subject
                )
            } else {
                "git merge-tree --write-tree --merge-base unavailable; reviewed full range between ticket merges"
                    .to_string()
            };
            return Ok(EffectiveBase { rev: base.to_owned(), objects: None, notes: vec![reason] });
        }
        let tree = String::from_utf8_lossy(&output.stdout).lines().next().unwrap_or_default().trim().to_owned();
        if tree.is_empty() {
            return Ok(EffectiveBase {
                rev: base.to_owned(),
                objects: None,
                notes: vec![
                    "git merge-tree returned empty tree; reviewed full range between ticket merges".to_string(),
                ],
            });
        }
        acc_tree = tree;
        if index + 1 < exclude.len() {
            acc_commit = commit_tree(repo, &acc_tree, &acc_commit, &item.sha, &store).await?;
        }
    }
    let shas: Vec<&str> = exclude.iter().map(|c| short_sha(&c.sha)).collect();
    Ok(EffectiveBase {
        rev: acc_tree,
        objects: Some(store),
        notes: vec![format!(
            "excluded {} unrelated commit(s) between ticket merges: {}",
            exclude.len(),
            shas.join(", ")
        )],
    })
}

fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

async fn commit_tree(
    repo: &Path,
    tree: &str,
    parent1: &str,
    parent2: &str,
    store: &TempObjectStore,
) -> Result<String, SourceError> {
    let output = run_git_with_env(
        repo,
        &["commit-tree", tree, "-p", parent1, "-p", parent2, "-m", "qgate effective base"],
        Some(store),
        SYNTHETIC_IDENTITY_ENV,
    )
    .await?;
    if !output.status.success() {
        return Err(git_error(&output));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

async fn name_rev(repo: &Path, sha: &str) -> Option<String> {
    let output = run_git_with_env(
        repo,
        &["name-rev", "--name-only", "--refs=refs/heads/*", "--refs=refs/remotes/*", sha],
        None,
        &[],
    )
    .await
    .ok()?;
    if !output.status.success() {
        return None;
    }
    clean_name_rev(&String::from_utf8_lossy(&output.stdout))
}

async fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> Result<bool, SourceError> {
    let output = run_git_with_env(repo, &["merge-base", "--is-ancestor", ancestor, descendant], None, &[]).await?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(GIT_QUIET_MISS) => Ok(false),
        _ => Err(git_error(&output)),
    }
}

async fn repo_objects_dir(repo: &Path) -> Result<PathBuf, SourceError> {
    let output = run_git_with_env(repo, &["rev-parse", "--git-path", "objects"], None, &[]).await?;
    if !output.status.success() {
        return Err(git_error(&output));
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let path = PathBuf::from(&raw);
    Ok(if path.is_absolute() { path } else { repo.join(path) })
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command as StdCommand;

    use tempfile::TempDir;

    use crate::application::ports::ChangeSource;
    use crate::infrastructure::local_git::{DiffTarget, LocalGit};

    fn sh_git(dir: &Path, args: &[&str]) -> String {
        let output = StdCommand::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn init_repo() -> TempDir {
        let dir = TempDir::new().expect("temp dir");
        sh_git(dir.path(), &["init", "-q", "-b", "main"]);
        dir
    }

    fn write(dir: &TempDir, path: &str, content: &str) {
        let full = dir.path().join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("create dirs");
        }
        std::fs::write(full, content).expect("write file");
    }

    fn commit_all(dir: &TempDir, message: &str) -> String {
        sh_git(dir.path(), &["add", "-A"]);
        sh_git(dir.path(), &["commit", "-q", "-m", message]);
        sh_git(dir.path(), &["rev-parse", "HEAD"])
    }

    #[tokio::test]
    async fn excludes_unmerged_foreign_branch_and_notes_it() {
        let dir = init_repo();
        write(&dir, "base.rs", "base\n");
        let main_sha = commit_all(&dir, "initial");

        sh_git(dir.path(), &["checkout", "-q", "-b", "feat/QES-62"]);
        write(&dir, "other.rs", "from qes-62\n");
        commit_all(&dir, "QES-62 work");

        sh_git(dir.path(), &["checkout", "-q", "-b", "feat/QES-66", "main"]);
        write(&dir, "own.rs", "from qes-66\n");
        commit_all(&dir, "QES-66 work");
        sh_git(dir.path(), &["merge", "--no-ff", "-q", "-m", "Merge branch 'feat/QES-62'", "feat/QES-62"]);
        let head_sha = sh_git(dir.path(), &["rev-parse", "HEAD"]);

        let range = LocalGit::new(dir.path().to_path_buf(), DiffTarget::Range { base: main_sha, head: head_sha })
            .unwrap()
            .load()
            .await
            .unwrap();
        let paths: Vec<&str> = range.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["own.rs"]);
        assert_eq!(range.notes, vec!["excluded merged branches: feat/QES-62"]);

        let base_target =
            LocalGit::new(dir.path().to_path_buf(), DiffTarget::Base("main".into())).unwrap().load().await.unwrap();
        let base_paths: Vec<&str> = base_target.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(base_paths, vec!["own.rs"]);
        assert_eq!(base_target.notes, vec!["excluded merged branches: feat/QES-62"]);
    }

    #[tokio::test]
    async fn names_branch_from_name_rev_for_custom_merge_subject() {
        let dir = init_repo();
        write(&dir, "base.rs", "base\n");
        let main_sha = commit_all(&dir, "initial");

        sh_git(dir.path(), &["checkout", "-q", "-b", "feat/QES-62"]);
        write(&dir, "other.rs", "from qes-62\n");
        commit_all(&dir, "QES-62 work");

        sh_git(dir.path(), &["checkout", "-q", "-b", "feat/QES-63", "main"]);
        write(&dir, "own.rs", "from qes-63\n");
        commit_all(&dir, "QES-63 work");
        sh_git(dir.path(), &["merge", "--no-ff", "-q", "-m", "chore: QES-63 merge QES-62", "feat/QES-62"]);
        let head_sha = sh_git(dir.path(), &["rev-parse", "HEAD"]);

        let set = LocalGit::new(dir.path().to_path_buf(), DiffTarget::Range { base: main_sha, head: head_sha })
            .unwrap()
            .load()
            .await
            .unwrap();
        let paths: Vec<&str> = set.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["own.rs"]);
        assert_eq!(set.notes, vec!["excluded merged branches: feat/QES-62"]);
    }

    #[tokio::test]
    async fn main_merge_keeps_todays_behaviour_without_notes() {
        let dir = init_repo();
        write(&dir, "base.rs", "v1\n");
        commit_all(&dir, "initial");

        sh_git(dir.path(), &["checkout", "-q", "-b", "feat/QES-66"]);
        write(&dir, "own.rs", "own\n");
        commit_all(&dir, "QES-66 work");

        sh_git(dir.path(), &["checkout", "-q", "main"]);
        write(&dir, "main_update.rs", "from main\n");
        let main_tip = commit_all(&dir, "main update");

        sh_git(dir.path(), &["checkout", "-q", "feat/QES-66"]);
        sh_git(dir.path(), &["merge", "--no-ff", "-q", "-m", "Merge branch 'main'", "main"]);
        let head = sh_git(dir.path(), &["rev-parse", "HEAD"]);

        let set = LocalGit::new(dir.path().to_path_buf(), DiffTarget::Range { base: main_tip, head })
            .unwrap()
            .load()
            .await
            .unwrap();
        let paths: Vec<&str> = set.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["own.rs"]);
        assert!(set.notes.is_empty(), "unexpected notes: {:?}", set.notes);
    }

    #[tokio::test]
    async fn range_with_newer_main_merge_excludes_main_changes_and_labels_cleanly() {
        let dir = init_repo();
        write(&dir, "base.rs", "v1\n");
        let fork_sha = commit_all(&dir, "initial");

        sh_git(dir.path(), &["checkout", "-q", "-b", "feat/QES-66"]);
        write(&dir, "own.rs", "own\n");
        commit_all(&dir, "QES-66 work");

        sh_git(dir.path(), &["checkout", "-q", "main"]);
        write(&dir, "main_update.rs", "from main\n");
        commit_all(&dir, "main update");

        sh_git(dir.path(), &["checkout", "-q", "feat/QES-66"]);
        sh_git(dir.path(), &["merge", "--no-ff", "-q", "-m", "Merge branch 'main'", "main"]);
        let head = sh_git(dir.path(), &["rev-parse", "HEAD"]);

        let set = LocalGit::new(dir.path().to_path_buf(), DiffTarget::Range { base: fork_sha, head })
            .unwrap()
            .load()
            .await
            .unwrap();
        let paths: Vec<&str> = set.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["own.rs"]);
        assert_eq!(set.notes, vec!["excluded merged branches: main"]);
    }

    #[tokio::test]
    async fn conflict_resolution_in_ticket_merge_commit_stays_in_scope() {
        let dir = init_repo();
        write(&dir, "shared.rs", "line = 0\n");
        let main_sha = commit_all(&dir, "initial");

        sh_git(dir.path(), &["checkout", "-q", "-b", "feat/QES-62"]);
        write(&dir, "shared.rs", "line = 62\n");
        write(&dir, "other.rs", "only 62\n");
        commit_all(&dir, "QES-62 edits shared");

        sh_git(dir.path(), &["checkout", "-q", "-b", "feat/QES-66", "main"]);
        write(&dir, "shared.rs", "line = 66\n");
        commit_all(&dir, "QES-66 edits shared");

        let merge = StdCommand::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"])
            .args(["merge", "--no-ff", "feat/QES-62"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(!merge.status.success(), "expected merge conflict");
        write(&dir, "shared.rs", "line = 62 + 66\n");
        sh_git(dir.path(), &["add", "shared.rs"]);
        sh_git(dir.path(), &["commit", "-q", "-m", "Merge branch 'feat/QES-62'"]);
        let head = sh_git(dir.path(), &["rev-parse", "HEAD"]);

        let set = LocalGit::new(dir.path().to_path_buf(), DiffTarget::Range { base: main_sha, head })
            .unwrap()
            .load()
            .await
            .unwrap();
        let paths: Vec<&str> = set.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["shared.rs"]);
        assert_eq!(set.files[0].new_content.as_deref(), Some("line = 62 + 66\n"));
        assert_eq!(set.notes, vec!["excluded merged branches: feat/QES-62"]);
    }

    #[tokio::test]
    async fn falls_back_to_full_diff_with_note_when_main_conflicts_with_merged_branch() {
        let dir = init_repo();
        write(&dir, "shared.rs", "v0\n");
        commit_all(&dir, "initial");

        sh_git(dir.path(), &["checkout", "-q", "-b", "feat/QES-62"]);
        write(&dir, "shared.rs", "from-62\n");
        write(&dir, "other.rs", "other\n");
        commit_all(&dir, "QES-62 work");

        sh_git(dir.path(), &["checkout", "-q", "main"]);
        write(&dir, "shared.rs", "from-main\n");
        let main_tip = commit_all(&dir, "main conflicts with 62");

        sh_git(dir.path(), &["checkout", "-q", "-b", "feat/QES-66", "main"]);
        write(&dir, "own.rs", "own\n");
        commit_all(&dir, "QES-66 work");

        let merge = StdCommand::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"])
            .args(["merge", "--no-ff", "feat/QES-62"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(!merge.status.success(), "expected merge conflict with main");
        write(&dir, "shared.rs", "resolved\n");
        sh_git(dir.path(), &["add", "shared.rs"]);
        sh_git(dir.path(), &["commit", "-q", "-m", "Merge branch 'feat/QES-62'"]);
        let head = sh_git(dir.path(), &["rev-parse", "HEAD"]);

        let set = LocalGit::new(dir.path().to_path_buf(), DiffTarget::Range { base: main_tip, head })
            .unwrap()
            .load()
            .await
            .unwrap();
        let mut paths: Vec<&str> = set.files.iter().map(|f| f.path.as_str()).collect();
        paths.sort();
        assert_eq!(paths, vec!["other.rs", "own.rs", "shared.rs"]);
        assert_eq!(set.notes.len(), 1);
        assert!(set.notes[0].contains("feat/QES-62") && set.notes[0].contains("reviewing full diff"));
    }

    #[tokio::test]
    async fn excludes_multiple_merged_foreign_branches() {
        let dir = init_repo();
        write(&dir, "base.rs", "base\n");
        let main_sha = commit_all(&dir, "initial");

        sh_git(dir.path(), &["checkout", "-q", "-b", "feat/QES-62"]);
        write(&dir, "f62.rs", "62\n");
        commit_all(&dir, "QES-62");

        sh_git(dir.path(), &["checkout", "-q", "-b", "feat/QES-63", "main"]);
        write(&dir, "f63.rs", "63\n");
        commit_all(&dir, "QES-63");

        sh_git(dir.path(), &["checkout", "-q", "-b", "feat/QES-66", "main"]);
        write(&dir, "own.rs", "66\n");
        commit_all(&dir, "QES-66");
        sh_git(dir.path(), &["merge", "--no-ff", "-q", "-m", "Merge branch 'feat/QES-62'", "feat/QES-62"]);
        sh_git(dir.path(), &["merge", "--no-ff", "-q", "-m", "Merge branch 'feat/QES-63'", "feat/QES-63"]);
        let head = sh_git(dir.path(), &["rev-parse", "HEAD"]);

        let set = LocalGit::new(dir.path().to_path_buf(), DiffTarget::Range { base: main_sha, head })
            .unwrap()
            .load()
            .await
            .unwrap();
        let paths: Vec<&str> = set.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["own.rs"]);
        assert_eq!(set.notes, vec!["excluded merged branches: feat/QES-62, feat/QES-63"]);
    }
}

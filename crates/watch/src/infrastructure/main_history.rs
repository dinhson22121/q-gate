use std::path::Path;

use futures::future::BoxFuture;

use super::base_branch::base_candidates;
use super::git::{failure, run_git};
use super::git_inspector::GitRepoInspector;
use crate::application::ports::{BaseCandidate, MainHistory, RepoInspector, WatchError};
use crate::domain::main_tickets::MainCommit;
use crate::domain::open_tickets::OpenBranch;

const FIELD_SEP: char = '\0';
const FIELDS_PER_COMMIT: usize = 6;
const LOG_FORMAT: &str = "--format=%H%x00%P%x00%an%x00%ct%x00%s%x00%B%x00";
const BRANCH_FIELDS: usize = 5;
const BRANCH_FORMAT: &str =
    "--format=%(refname)%00%(objectname)%00%(authorname)%00%(committerdate:unix)%00%(contents:subject)";

pub struct GitMainHistory {
    remote: String,
    configured_base: String,
}

impl GitMainHistory {
    pub fn new(remote: impl Into<String>, configured_base: impl Into<String>) -> Self {
        Self { remote: remote.into(), configured_base: configured_base.into() }
    }
}

impl MainHistory for GitMainHistory {
    fn base_candidates<'a>(&'a self, _repo: &'a Path) -> BoxFuture<'a, Vec<BaseCandidate>> {
        Box::pin(async move { base_candidates(&self.remote, &self.configured_base) })
    }

    fn resolves<'a>(&'a self, repo: &'a Path, rev: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move { resolves(repo, rev).await })
    }

    fn first_parent_log<'a>(
        &'a self,
        repo: &'a Path,
        base_ref: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MainCommit>, WatchError>> {
        Box::pin(async move {
            checked(base_ref)?;
            let max_count = format!("--max-count={limit}");
            let args = ["log", "--first-parent", max_count.as_str(), LOG_FORMAT, base_ref, "--"];
            let output = run_git(repo, &args).await?;
            if !output.status.success() {
                return Err(failure(&args, &output));
            }
            Ok(parse_log(&String::from_utf8_lossy(&output.stdout)))
        })
    }

    fn unmerged_branches<'a>(
        &'a self,
        repo: &'a Path,
        base_ref: &'a str,
    ) -> BoxFuture<'a, Result<Vec<OpenBranch>, WatchError>> {
        Box::pin(async move {
            checked(base_ref)?;
            let no_merged = format!("--no-merged={base_ref}");
            let prefix = format!("refs/remotes/{}/", self.remote);
            let args = ["for-each-ref", no_merged.as_str(), BRANCH_FORMAT, prefix.as_str()];
            let output = run_git(repo, &args).await?;
            if !output.status.success() {
                return Err(failure(&args, &output));
            }
            Ok(parse_branches(&String::from_utf8_lossy(&output.stdout), &prefix))
        })
    }

    fn merge_base<'a>(
        &'a self,
        repo: &'a Path,
        a: &'a str,
        b: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, WatchError>> {
        Box::pin(async move {
            checked(a)?;
            checked(b)?;
            GitRepoInspector::new().merge_base(repo, a, b).await
        })
    }
}

fn is_safe_ref(value: &str) -> bool {
    !value.is_empty() && !value.starts_with('-') && !value.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn checked(value: &str) -> Result<&str, WatchError> {
    if is_safe_ref(value) { Ok(value) } else { Err(WatchError::Git(format!("unsafe git ref {value:?}"))) }
}

async fn resolves(repo: &Path, rev: &str) -> bool {
    if !is_safe_ref(rev) {
        return false;
    }
    let commit = format!("{rev}^{{commit}}");
    run_git(repo, &["rev-parse", "--verify", "--quiet", &commit]).await.is_ok_and(|output| output.status.success())
}

fn parse_branches(stdout: &str, prefix: &str) -> Vec<OpenBranch> {
    stdout.lines().filter_map(|line| parse_branch(line, prefix)).collect()
}

fn parse_branch(line: &str, prefix: &str) -> Option<OpenBranch> {
    let fields: Vec<&str> = line.splitn(BRANCH_FIELDS, FIELD_SEP).collect();
    let [refname, sha, author, committed_at, subject] = fields.as_slice() else { return None };
    let branch = refname.strip_prefix(prefix).filter(|branch| !branch.is_empty() && *branch != "HEAD")?;
    Some(OpenBranch {
        branch: branch.to_owned(),
        sha: (*sha).to_owned(),
        subject: (*subject).to_owned(),
        author: (*author).to_owned(),
        committed_at: committed_at.parse().ok()?,
    })
}

fn parse_log(stdout: &str) -> Vec<MainCommit> {
    let fields: Vec<&str> = stdout.split(FIELD_SEP).collect();
    let (commits, _) = fields.as_chunks::<FIELDS_PER_COMMIT>();
    commits.iter().filter_map(parse_commit).collect()
}

fn parse_commit(fields: &[&str; FIELDS_PER_COMMIT]) -> Option<MainCommit> {
    let [sha, parents, author, committed_at, subject, message] = fields;
    let sha = sha.trim();
    let committed_at = committed_at.trim().parse().ok()?;
    (!sha.is_empty()).then(|| MainCommit {
        sha: sha.to_owned(),
        parents: parents.split_whitespace().map(str::to_owned).collect(),
        author: (*author).to_owned(),
        committed_at,
        subject: (*subject).to_owned(),
        message: message.trim_end().to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::git::test_support::{bare_remote, commit, git, init_repo};
    use super::*;

    fn landing_history(dir: &Path) -> (String, String) {
        init_repo(dir);
        let root = commit(dir, "initial");
        git(dir, &["checkout", "-q", "-b", "KAN-2-login"]);
        commit(dir, "KAN-2 login work\n\nLonger body line");
        git(dir, &["checkout", "-q", "main"]);
        git(dir, &["merge", "--no-ff", "-q", "-m", "Merge branch 'KAN-2-login'", "KAN-2-login"]);
        commit(dir, "KAN-3: direct change");
        (root, git(dir, &["rev-parse", "HEAD~1^2"]))
    }

    fn clone_of_a_remote() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let origin = dir.path().join("origin-src");
        std::fs::create_dir_all(&origin).unwrap();
        init_repo(&origin);
        commit(&origin, "initial");
        let remote = bare_remote(&origin);
        git(&origin, &["remote", "add", "origin", &remote]);
        git(&origin, &["push", "-q", "origin", "main"]);
        let clone = dir.path().join("clone");
        git(dir.path(), &["clone", "-q", &remote, clone.to_str().unwrap()]);
        (dir, clone)
    }

    async fn first_resolvable(history: &GitMainHistory, repo: &Path) -> Option<String> {
        for candidate in history.base_candidates(repo).await {
            if history.resolves(repo, &candidate.rev).await {
                return Some(candidate.rev);
            }
        }
        None
    }

    #[tokio::test]
    async fn first_parent_log_reads_merge_and_direct_commits_with_bodies() {
        let dir = tempfile::tempdir().unwrap();
        let (root, _) = landing_history(dir.path());
        let history = GitMainHistory::new("origin", "");

        let commits = history.first_parent_log(dir.path(), "main", 500).await.unwrap();

        let subjects: Vec<&str> = commits.iter().map(|c| c.subject.as_str()).collect();
        assert_eq!(subjects, vec!["KAN-3: direct change", "Merge branch 'KAN-2-login'", "initial"]);
        assert_eq!(commits[0].parents.len(), 1);
        assert_eq!(commits[1].parents.len(), 2);
        assert!(commits[2].parents.is_empty() && commits[2].sha == root);
        assert_eq!(commits[1].author, "Test");
        assert!(commits[1].committed_at > 0);
        assert!(commits[1].message.starts_with("Merge branch 'KAN-2-login'"));
    }

    #[tokio::test]
    async fn first_parent_log_honours_the_limit_and_rejects_unsafe_refs() {
        let dir = tempfile::tempdir().unwrap();
        landing_history(dir.path());
        let history = GitMainHistory::new("origin", "");

        assert_eq!(history.first_parent_log(dir.path(), "main", 1).await.unwrap().len(), 1);
        assert!(history.first_parent_log(dir.path(), "--output=/tmp/x", 5).await.is_err());
        assert!(history.first_parent_log(dir.path(), "main x", 5).await.is_err());
    }

    #[tokio::test]
    async fn the_picker_uses_the_configured_remote_branch() {
        let (_dir, clone) = clone_of_a_remote();
        git(&clone, &["checkout", "-q", "-b", "release"]);
        commit(&clone, "release work");
        git(&clone, &["push", "-q", "origin", "release"]);
        git(&clone, &["checkout", "-q", "main"]);

        let history = GitMainHistory::new("origin", "release");

        assert_eq!(first_resolvable(&history, &clone).await, Some("origin/release".into()));
    }

    #[tokio::test]
    async fn without_a_remote_no_candidate_resolves() {
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        commit(dir.path(), "initial");
        let history = GitMainHistory::new("origin", "");

        assert_eq!(first_resolvable(&history, dir.path()).await, None);
        let tried: Vec<String> = history.base_candidates(dir.path()).await.into_iter().map(|c| c.rev).collect();
        assert_eq!(tried, vec!["origin/main".to_string(), "origin/master".to_string()]);
    }

    #[tokio::test]
    async fn merge_base_of_a_merge_commit_is_its_fork_point() {
        let dir = tempfile::tempdir().unwrap();
        let (root, feature_tip) = landing_history(dir.path());
        let history = GitMainHistory::new("origin", "");
        let commits = history.first_parent_log(dir.path(), "main", 500).await.unwrap();
        let merge = &commits[1];

        let base = history.merge_base(dir.path(), &merge.parents[0], &merge.parents[1]).await.unwrap();

        assert_eq!(base, Some(root));
        assert_eq!(merge.parents[1], feature_tip);
    }

    #[tokio::test]
    async fn unmerged_branches_lists_only_remote_branches_missing_from_the_base() {
        let (_dir, clone) = clone_of_a_remote();
        git(&clone, &["push", "-q", "origin", "main:KAN-1-merged"]);
        git(&clone, &["checkout", "-q", "-b", "feature/KAN-2-open"]);
        let tip = commit(&clone, "KAN-2 open work");
        git(&clone, &["push", "-q", "origin", "feature/KAN-2-open"]);
        git(&clone, &["checkout", "-q", "-b", "KAN-3-local-only"]);
        commit(&clone, "never pushed");
        let history = GitMainHistory::new("origin", "");

        let branches = history.unmerged_branches(&clone, "origin/main").await.unwrap();

        assert_eq!(branches.len(), 1, "{branches:?}");
        assert_eq!(branches[0].branch, "feature/KAN-2-open");
        assert_eq!(branches[0].sha, tip);
        assert_eq!(branches[0].subject, "KAN-2 open work");
        assert_eq!(branches[0].author, "Test");
        assert!(branches[0].committed_at > 0);
        assert!(history.unmerged_branches(&clone, "origin/absent").await.is_err());
        assert!(history.unmerged_branches(&clone, "main x").await.is_err());
    }

    #[test]
    fn parse_branches_skips_the_remote_head_and_malformed_lines() {
        let prefix = "refs/remotes/origin/";
        let stdout = "refs/remotes/origin/HEAD\0a\0Dev\x0042\0x\nrefs/remotes/origin/b\0a\0Dev\0never\0x\nnoise\n";

        assert!(parse_branches(stdout, prefix).is_empty());
    }

    #[test]
    fn parse_log_handles_consecutive_records_and_skips_malformed_ones() {
        assert!(parse_log("").is_empty());
        let stdout = "abc\0p1 p2\0Dev\x0042\0Merge x\0Merge x\n\nbody\0\ndef\0\0Dev\x0043\0KAN-1: fix\0KAN-1: fix\0\n";
        let parsed = parse_log(stdout);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].sha, "abc");
        assert_eq!(parsed[0].parents, vec!["p1".to_string(), "p2".to_string()]);
        assert_eq!(parsed[0].committed_at, 42);
        assert_eq!(parsed[0].message, "Merge x\n\nbody");
        assert_eq!(parsed[1].sha, "def");
        assert!(parsed[1].parents.is_empty());
        assert!(parse_log("sha\0\0Dev\0not-a-time\0subject\0body\0").is_empty());
    }
}

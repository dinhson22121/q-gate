use std::path::Path;

use futures::future::BoxFuture;

use super::git::{is_safe_rev, user_repo_bytes, user_repo_bytes_with_stdin, user_repo_text};
use crate::eval::application::{EvalError, MergeDetector};
use crate::eval::domain::merge_import::{MergeEvidence, MergeStyle};

const MAX_UPSTREAM_COMMITS: &str = "500";
const CHERRY_EQUIVALENT_PREFIX: &str = "- ";
const MAX_PATHSPEC_PATHS: usize = 200;

pub struct GitMergeDetector;

impl MergeDetector for GitMergeDetector {
    fn base_tip<'a>(&'a self, repo: &'a Path, base_ref: &'a str) -> BoxFuture<'a, Result<Option<String>, EvalError>> {
        Box::pin(base_tip(repo, base_ref))
    }

    fn detect<'a>(
        &'a self,
        repo: &'a Path,
        head: &'a str,
        scan_base: &'a str,
        base_ref: &'a str,
    ) -> BoxFuture<'a, Result<Option<MergeEvidence>, EvalError>> {
        Box::pin(detect(repo, head, scan_base, base_ref))
    }
}

fn invalid_revision(name: &str) -> EvalError {
    EvalError::InvalidInput(format!("'{name}' is not a plain revision name"))
}

fn ensure_safe(name: &str) -> Result<(), EvalError> {
    if is_safe_rev(name) { Ok(()) } else { Err(invalid_revision(name)) }
}

async fn base_tip(repo: &Path, base_ref: &str) -> Result<Option<String>, EvalError> {
    ensure_safe(base_ref)?;
    let tip = user_repo_text(repo, &["rev-parse", "--verify", "--quiet", &format!("{base_ref}^{{commit}}")]).await;
    Ok(tip.ok().filter(|sha| !sha.is_empty()))
}

async fn detect(repo: &Path, head: &str, scan_base: &str, base_ref: &str) -> Result<Option<MergeEvidence>, EvalError> {
    ensure_safe(head)?;
    ensure_safe(scan_base)?;
    let Some(tip) = base_tip(repo, base_ref).await? else { return Ok(None) };
    if scan_base == head || !is_ancestor(repo, scan_base, head).await {
        return Ok(None);
    }
    let changed_paths = changed_paths(repo, scan_base, head).await?;
    if changed_paths.is_empty() {
        return Ok(None);
    }
    let Some(style) = classify(repo, head, scan_base, &tip, &changed_paths).await? else { return Ok(None) };
    Ok(Some(MergeEvidence { base_commit: scan_base.to_string(), style, changed_paths }))
}

async fn classify(
    repo: &Path,
    head: &str,
    scan_base: &str,
    tip: &str,
    paths: &[String],
) -> Result<Option<MergeStyle>, EvalError> {
    if is_ancestor(repo, head, tip).await {
        return Ok(Some(MergeStyle::Merge));
    }
    if is_rebased(repo, tip, head, scan_base).await? {
        return Ok(Some(MergeStyle::Rebase));
    }
    let Ok(fork) = user_repo_text(repo, &["merge-base", tip, head]).await else { return Ok(None) };
    if is_squashed(repo, tip, head, scan_base, &fork, paths).await? {
        return Ok(Some(MergeStyle::Squash));
    }
    Ok(None)
}

async fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> bool {
    user_repo_bytes(repo, &["merge-base", "--is-ancestor", ancestor, descendant]).await.is_ok()
}

async fn is_rebased(repo: &Path, tip: &str, head: &str, base: &str) -> Result<bool, EvalError> {
    let cherry = user_repo_text(repo, &["cherry", tip, head, base]).await?;
    let lines: Vec<&str> = cherry.lines().collect();
    Ok(!lines.is_empty() && lines.iter().all(|line| line.starts_with(CHERRY_EQUIVALENT_PREFIX)))
}

async fn is_squashed(
    repo: &Path,
    tip: &str,
    head: &str,
    scan_base: &str,
    fork: &str,
    paths: &[String],
) -> Result<bool, EvalError> {
    let change =
        user_repo_bytes(repo, &["diff", "--no-color", "--no-ext-diff", "--no-textconv", scan_base, head, "--"]).await?;
    let Some(change_id) = patch_ids(repo, change).await?.into_iter().next() else { return Ok(false) };
    let max_count = format!("--max-count={MAX_UPSTREAM_COMMITS}");
    let range = format!("{fork}..{tip}");
    let mut args = vec![
        "--literal-pathspecs",
        "log",
        "-p",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-merges",
        &max_count,
        &range,
        "--",
    ];
    if paths.len() <= MAX_PATHSPEC_PATHS {
        args.extend(paths.iter().map(String::as_str));
    }
    let upstream = user_repo_bytes(repo, &args).await?;
    Ok(patch_ids(repo, upstream).await?.contains(&change_id))
}

async fn patch_ids(repo: &Path, patch: Vec<u8>) -> Result<Vec<String>, EvalError> {
    let output = user_repo_bytes_with_stdin(repo, &["patch-id", "--stable"], &patch).await?;
    Ok(String::from_utf8_lossy(&output)
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_string)
        .collect())
}

async fn changed_paths(repo: &Path, base: &str, head: &str) -> Result<Vec<String>, EvalError> {
    let listing = user_repo_bytes(repo, &["diff", "--name-only", "-z", "--no-renames", base, head, "--"]).await?;
    Ok(listing
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNKNOWN_SHA: &str = "1111111111111111111111111111111111111111";

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn commit_file(dir: &Path, path: &str, content: &str, message: &str) -> String {
        std::fs::write(dir.join(path), content).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", message]);
        git(dir, &["rev-parse", "HEAD"])
    }

    fn publish_origin_main(dir: &Path, sha: &str) {
        git(dir, &["update-ref", "refs/remotes/origin/main", sha]);
    }

    struct Fixture {
        dir: tempfile::TempDir,
        fork: String,
        head: String,
    }

    impl Fixture {
        fn path(&self) -> &Path {
            self.dir.path()
        }
    }

    fn feature_branch_off_main() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        let fork = commit_file(root, "a.go", "package a\n", "base");
        git(root, &["checkout", "-q", "-b", "feature"]);
        commit_file(root, "a.go", "package a\n\nfunc f() {}\n", "feature one");
        let head = commit_file(root, "c.go", "package c\n", "feature two");
        git(root, &["checkout", "-q", "main"]);
        Fixture { dir, fork, head }
    }

    fn main_moves_on(fixture: &Fixture) {
        commit_file(fixture.path(), "d.go", "package d\n", "unrelated on main");
    }

    #[tokio::test]
    async fn a_merge_commit_reports_the_fork_point_and_the_feature_paths() {
        let fixture = feature_branch_off_main();
        main_moves_on(&fixture);
        git(fixture.path(), &["merge", "-q", "--no-ff", "-m", "merge feature", "feature"]);
        let tip = git(fixture.path(), &["rev-parse", "HEAD"]);
        publish_origin_main(fixture.path(), &tip);

        let evidence = GitMergeDetector
            .detect(fixture.path(), &fixture.head, &fixture.fork, "origin/main")
            .await
            .unwrap()
            .unwrap();

        assert_eq!(evidence.style, MergeStyle::Merge);
        assert_eq!(evidence.base_commit, fixture.fork);
        assert_eq!(evidence.changed_paths, ["a.go", "c.go"]);
    }

    #[tokio::test]
    async fn a_squash_merge_is_recognised_by_its_patch_and_reports_the_fork_point() {
        let fixture = feature_branch_off_main();
        main_moves_on(&fixture);
        git(fixture.path(), &["merge", "-q", "--squash", "feature"]);
        git(fixture.path(), &["commit", "-q", "-m", "squash feature"]);
        let tip = git(fixture.path(), &["rev-parse", "HEAD"]);
        publish_origin_main(fixture.path(), &tip);

        let evidence = GitMergeDetector
            .detect(fixture.path(), &fixture.head, &fixture.fork, "origin/main")
            .await
            .unwrap()
            .unwrap();

        assert_eq!(evidence.style, MergeStyle::Squash);
        assert_eq!(evidence.base_commit, fixture.fork);
        assert_eq!(evidence.changed_paths, ["a.go", "c.go"]);
    }

    #[tokio::test]
    async fn a_squash_touching_a_non_ascii_path_is_recognised() {
        let fixture = feature_branch_off_main();
        let root = fixture.path();
        git(root, &["checkout", "-q", "feature"]);
        let head = commit_file(root, "é.go", "package e\n", "accented file");
        git(root, &["checkout", "-q", "main"]);
        main_moves_on(&fixture);
        git(root, &["merge", "-q", "--squash", "feature"]);
        git(root, &["commit", "-q", "-m", "squash feature"]);
        let tip = git(root, &["rev-parse", "HEAD"]);
        publish_origin_main(root, &tip);

        let evidence = GitMergeDetector.detect(root, &head, &fixture.fork, "origin/main").await.unwrap().unwrap();

        assert_eq!(evidence.style, MergeStyle::Squash);
        assert_eq!(evidence.changed_paths, ["a.go", "c.go", "é.go"]);
    }

    #[tokio::test]
    async fn a_rebase_merge_is_recognised_by_equivalent_commits_on_the_base() {
        let fixture = feature_branch_off_main();
        main_moves_on(&fixture);
        let range = format!("{}..{}", fixture.fork, fixture.head);
        git(fixture.path(), &["cherry-pick", &range]);
        let tip = git(fixture.path(), &["rev-parse", "HEAD"]);
        publish_origin_main(fixture.path(), &tip);

        let evidence = GitMergeDetector
            .detect(fixture.path(), &fixture.head, &fixture.fork, "origin/main")
            .await
            .unwrap()
            .unwrap();

        assert_eq!(evidence.style, MergeStyle::Rebase);
        assert_eq!(evidence.base_commit, fixture.fork);
    }

    #[tokio::test]
    async fn a_branch_whose_change_is_not_on_the_base_is_not_merged() {
        let fixture = feature_branch_off_main();
        main_moves_on(&fixture);
        let tip = git(fixture.path(), &["rev-parse", "HEAD"]);
        publish_origin_main(fixture.path(), &tip);

        let evidence =
            GitMergeDetector.detect(fixture.path(), &fixture.head, &fixture.fork, "origin/main").await.unwrap();

        assert_eq!(evidence, None);
    }

    #[tokio::test]
    async fn a_fast_forward_lands_the_scanned_change_with_its_recorded_base() {
        let fixture = feature_branch_off_main();
        publish_origin_main(fixture.path(), &fixture.head);

        let evidence = GitMergeDetector
            .detect(fixture.path(), &fixture.head, &fixture.fork, "origin/main")
            .await
            .unwrap()
            .unwrap();

        assert_eq!(evidence.style, MergeStyle::Merge);
        assert_eq!(evidence.base_commit, fixture.fork);
    }

    #[tokio::test]
    async fn a_scanned_commit_below_the_merged_tip_is_recognised() {
        let fixture = feature_branch_off_main();
        let scanned = git(fixture.path(), &["rev-parse", "feature~1"]);
        main_moves_on(&fixture);
        git(fixture.path(), &["merge", "-q", "--no-ff", "-m", "merge feature", "feature"]);
        let tip = git(fixture.path(), &["rev-parse", "HEAD"]);
        publish_origin_main(fixture.path(), &tip);

        let evidence =
            GitMergeDetector.detect(fixture.path(), &scanned, &fixture.fork, "origin/main").await.unwrap().unwrap();

        assert_eq!(evidence.style, MergeStyle::Merge);
        assert_eq!(evidence.changed_paths, ["a.go"]);
    }

    #[tokio::test]
    async fn a_change_merged_through_an_intermediate_branch_keeps_the_scanned_base() {
        let fixture = feature_branch_off_main();
        let root = fixture.path();
        git(root, &["checkout", "-q", "-b", "develop", &fixture.fork]);
        commit_file(root, "other.go", "package other\n", "other feature on develop");
        git(root, &["merge", "-q", "--no-ff", "-m", "feature into develop", "feature"]);
        git(root, &["checkout", "-q", "main"]);
        git(root, &["merge", "-q", "--no-ff", "-m", "develop into main", "develop"]);
        let tip = git(root, &["rev-parse", "HEAD"]);
        publish_origin_main(root, &tip);

        let evidence =
            GitMergeDetector.detect(root, &fixture.head, &fixture.fork, "origin/main").await.unwrap().unwrap();

        assert_eq!(evidence.style, MergeStyle::Merge);
        assert_eq!(evidence.base_commit, fixture.fork);
        assert_eq!(evidence.changed_paths, ["a.go", "c.go"]);
    }

    #[tokio::test]
    async fn a_rebase_that_dropped_a_commit_is_not_merged() {
        let fixture = feature_branch_off_main();
        main_moves_on(&fixture);
        git(fixture.path(), &["cherry-pick", "feature~1"]);
        let tip = git(fixture.path(), &["rev-parse", "HEAD"]);
        publish_origin_main(fixture.path(), &tip);

        let evidence =
            GitMergeDetector.detect(fixture.path(), &fixture.head, &fixture.fork, "origin/main").await.unwrap();

        assert_eq!(evidence, None);
    }

    #[tokio::test]
    async fn a_recorded_base_that_is_not_below_the_head_is_refused() {
        let fixture = feature_branch_off_main();
        main_moves_on(&fixture);
        let unrelated = git(fixture.path(), &["rev-parse", "HEAD"]);
        publish_origin_main(fixture.path(), &fixture.head);

        let evidence = GitMergeDetector.detect(fixture.path(), &fixture.head, &unrelated, "origin/main").await.unwrap();

        assert_eq!(evidence, None);
    }

    #[tokio::test]
    async fn an_unknown_head_sha_is_not_merged() {
        let fixture = feature_branch_off_main();
        publish_origin_main(fixture.path(), &fixture.fork);

        let evidence =
            GitMergeDetector.detect(fixture.path(), UNKNOWN_SHA, &fixture.fork, "origin/main").await.unwrap();

        assert_eq!(evidence, None);
    }

    #[tokio::test]
    async fn a_missing_base_ref_has_no_tip_and_no_merge() {
        let fixture = feature_branch_off_main();

        let tip = GitMergeDetector.base_tip(fixture.path(), "origin/main").await.unwrap();
        let evidence =
            GitMergeDetector.detect(fixture.path(), &fixture.head, &fixture.fork, "origin/main").await.unwrap();

        assert_eq!(tip, None);
        assert_eq!(evidence, None);
    }

    #[tokio::test]
    async fn base_tip_resolves_the_remote_tracking_ref() {
        let fixture = feature_branch_off_main();
        publish_origin_main(fixture.path(), &fixture.fork);

        let tip = GitMergeDetector.base_tip(fixture.path(), "origin/main").await.unwrap();

        assert_eq!(tip, Some(fixture.fork.clone()));
    }

    #[tokio::test]
    async fn option_like_revisions_are_invalid_input() {
        let fixture = feature_branch_off_main();

        let bad_head = GitMergeDetector.detect(fixture.path(), "-x", &fixture.fork, "origin/main").await;
        let bad_base = GitMergeDetector.detect(fixture.path(), &fixture.head, &fixture.fork, "-x").await;
        let bad_tip = GitMergeDetector.base_tip(fixture.path(), "-x").await;

        assert!(matches!(bad_head, Err(EvalError::InvalidInput(_))));
        assert!(matches!(bad_base, Err(EvalError::InvalidInput(_))));
        assert!(matches!(bad_tip, Err(EvalError::InvalidInput(_))));
    }
}

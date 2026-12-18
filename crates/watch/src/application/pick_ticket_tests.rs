use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;

use super::pick_ticket::{ListMainTickets, PickError, ResolveTicketScan};
use super::ports::{BaseCandidate, MainHistory, WatchError};
use crate::domain::main_tickets::{LandingStyle, MAIN_HISTORY_DEPTH, MainCommit};
use crate::domain::open_tickets::OpenBranch;

#[derive(Default)]
struct FakeHistory {
    candidates: Vec<BaseCandidate>,
    resolvable: Vec<String>,
    commits: Vec<MainCommit>,
    branches: Vec<OpenBranch>,
    merge_bases: HashMap<(String, String), String>,
    fail_log: bool,
    seen_limit: Mutex<Option<usize>>,
}

impl MainHistory for FakeHistory {
    fn base_candidates<'a>(&'a self, _repo: &'a Path) -> BoxFuture<'a, Vec<BaseCandidate>> {
        let candidates = self.candidates.clone();
        Box::pin(async move { candidates })
    }

    fn resolves<'a>(&'a self, _repo: &'a Path, rev: &'a str) -> BoxFuture<'a, bool> {
        let found = self.resolvable.iter().any(|known| known == rev);
        Box::pin(async move { found })
    }

    fn first_parent_log<'a>(
        &'a self,
        _repo: &'a Path,
        _base_ref: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<MainCommit>, WatchError>> {
        *self.seen_limit.lock().unwrap() = Some(limit);
        Box::pin(async move {
            if self.fail_log {
                return Err(WatchError::Git("log exploded".into()));
            }
            Ok(self.commits.clone())
        })
    }

    fn unmerged_branches<'a>(
        &'a self,
        _repo: &'a Path,
        _base_ref: &'a str,
    ) -> BoxFuture<'a, Result<Vec<OpenBranch>, WatchError>> {
        let branches = self.branches.clone();
        Box::pin(async move { Ok(branches) })
    }

    fn merge_base<'a>(
        &'a self,
        _repo: &'a Path,
        a: &'a str,
        b: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, WatchError>> {
        let found = self.merge_bases.get(&(a.to_owned(), b.to_owned())).cloned();
        Box::pin(async move { Ok(found) })
    }
}

fn candidate(rev: &str) -> BaseCandidate {
    BaseCandidate { rev: rev.into(), branch: rev.rsplit('/').next().unwrap_or(rev).into() }
}

fn commit(sha: &str, parents: &[&str], subject: &str) -> MainCommit {
    MainCommit {
        sha: sha.into(),
        parents: parents.iter().map(|p| p.to_string()).collect(),
        author: "Dev".into(),
        committed_at: 1_700_000_000,
        subject: subject.into(),
        message: subject.into(),
    }
}

fn repo() -> PathBuf {
    PathBuf::from("/repos/shop")
}

fn history(base: Option<&str>, commits: Vec<MainCommit>) -> FakeHistory {
    match base {
        Some(rev) => FakeHistory {
            candidates: vec![candidate(rev)],
            resolvable: vec![rev.to_owned()],
            commits,
            ..FakeHistory::default()
        },
        None => FakeHistory {
            candidates: vec![candidate("origin/main"), candidate("origin/master")],
            commits,
            ..FakeHistory::default()
        },
    }
}

fn projects() -> Vec<String> {
    vec!["KAN".into()]
}

fn shared(fake: FakeHistory) -> Arc<FakeHistory> {
    Arc::new(fake)
}

#[tokio::test]
async fn listing_reads_the_full_depth_and_returns_the_base_ref() {
    let fake = shared(history(Some("origin/main"), vec![commit("m1", &["p1", "p2"], "Merge branch 'KAN-1-x'")]));
    let list = ListMainTickets::new(fake.clone(), projects()).execute(&repo(), "").await.unwrap();

    assert_eq!(list.base_ref, "origin/main");
    assert_eq!(list.tickets.len(), 1);
    assert_eq!(list.tickets[0].key, "KAN-1");
    assert_eq!(list.tickets[0].style, LandingStyle::Merge);
    assert_eq!(*fake.seen_limit.lock().unwrap(), Some(MAIN_HISTORY_DEPTH));
}

#[tokio::test]
async fn listing_without_a_base_branch_names_the_refs_tried() {
    let error = ListMainTickets::new(shared(history(None, vec![])), projects()).execute(&repo(), "").await.unwrap_err();

    assert!(matches!(&error, PickError::NoBaseBranch(tried) if tried == "origin/main, origin/master"));
    assert_eq!(error.to_string(), "no main branch found (tried origin/main, origin/master)");
}

#[tokio::test]
async fn listing_passes_history_failures_through_as_git_errors() {
    let fake = FakeHistory { fail_log: true, ..history(Some("main"), vec![]) };
    let error = ListMainTickets::new(shared(fake), projects()).execute(&repo(), "").await.unwrap_err();

    assert!(matches!(error, PickError::Git(ref message) if message.contains("log exploded")), "{error}");
}

#[tokio::test]
async fn listing_applies_the_query_and_the_allowed_projects() {
    let commits = vec![
        commit("m2", &["p1", "p2"], "Merge branch 'OPS-9-deploy'"),
        commit("m1", &["p1", "p2"], "Merge branch 'KAN-1-login'"),
    ];
    let list = ListMainTickets::new(shared(history(Some("main"), commits)), projects())
        .execute(&repo(), "LOGIN")
        .await
        .unwrap();

    assert_eq!(list.tickets.iter().map(|t| t.key.as_str()).collect::<Vec<_>>(), vec!["KAN-1"]);
}

#[tokio::test]
async fn scanning_a_merge_uses_the_merge_base_and_the_branch_tip() {
    let mut fake = history(Some("origin/main"), vec![commit("m1", &["main1", "tip"], "Merge branch 'KAN-7-x'")]);
    fake.merge_bases.insert(("main1".into(), "tip".into()), "fork".into());

    let scan = ResolveTicketScan::new(shared(fake), projects()).execute(&repo(), "kan-7").await.unwrap();

    assert_eq!(scan.key, "KAN-7");
    assert_eq!(scan.branch.as_deref(), Some("KAN-7-x"));
    assert_eq!((scan.base.as_str(), scan.head.as_str()), ("fork", "tip"));
    assert_eq!(scan.base_ref, "origin/main");
}

#[tokio::test]
async fn scanning_an_octopus_merge_reviews_the_first_two_parents_only() {
    let mut fake = history(Some("main"), vec![commit("m1", &["main1", "tip", "extra"], "Merge branch 'KAN-8'")]);
    fake.merge_bases.insert(("main1".into(), "tip".into()), "fork".into());

    let scan = ResolveTicketScan::new(shared(fake), projects()).execute(&repo(), "KAN-8").await.unwrap();

    assert_eq!((scan.base.as_str(), scan.head.as_str()), ("fork", "tip"));
}

#[tokio::test]
async fn scanning_a_ticket_merged_twice_spans_both_merges_and_collects_intervening() {
    let commits = vec![
        commit("m2", &["u1", "tip2"], "Merge pull request #49 from org/feat/KAN-7-rework"),
        commit("u1", &["m1", "ut1"], "Merge pull request #48 from org/feat/KAN-99-other"),
        commit("m1", &["main0", "tip1"], "Merge pull request #47 from org/feat/KAN-7-first"),
    ];
    let fake = history(Some("main"), commits);

    let scan = ResolveTicketScan::new(shared(fake), projects()).execute(&repo(), "KAN-7").await.unwrap();

    assert_eq!(scan.branch.as_deref(), Some("feat/KAN-7-rework"));
    assert_eq!((scan.base.as_str(), scan.head.as_str()), ("main0", "m2"));
    assert_eq!(scan.included_commits.len(), 2);
    assert_eq!(scan.included_commits[0].sha, "m1");
    assert_eq!(scan.included_commits[0].pr_number, Some(47));
    assert_eq!(scan.included_commits[1].sha, "m2");
    assert_eq!(scan.included_commits[1].pr_number, Some(49));
    assert_eq!(scan.excluded_commits.len(), 1);
    assert_eq!((scan.excluded_commits[0].parent.as_str(), scan.excluded_commits[0].sha.as_str()), ("m1", "u1"));
}

#[tokio::test]
async fn scanning_a_direct_commit_uses_its_parent_as_base() {
    let fake = history(Some("main"), vec![commit("d1", &["before"], "KAN-3: squash of work")]);

    let scan = ResolveTicketScan::new(shared(fake), projects()).execute(&repo(), "KAN-3").await.unwrap();

    assert_eq!((scan.base.as_str(), scan.head.as_str()), ("before", "d1"));
    assert_eq!(scan.branch, None);
}

#[tokio::test]
async fn a_landing_that_changes_nothing_is_an_empty_range_error() {
    let mut fake = history(Some("main"), vec![commit("m1", &["main1", "tip"], "Merge branch 'KAN-7'")]);
    fake.merge_bases.insert(("main1".into(), "tip".into()), "tip".into());

    let error = ResolveTicketScan::new(shared(fake), projects()).execute(&repo(), "KAN-7").await.unwrap_err();

    assert!(matches!(&error, PickError::EmptyRange { key, base_ref } if key == "KAN-7" && base_ref == "main"));
    assert_eq!(error.to_string(), "KAN-7 brought no new changes into main");
}

#[tokio::test]
async fn scanning_a_key_not_on_main_is_reported_with_the_base_ref() {
    let fake = history(Some("main"), vec![commit("d1", &["before"], "KAN-3: work")]);

    let error = ResolveTicketScan::new(shared(fake), projects()).execute(&repo(), "KAN-99").await.unwrap_err();

    assert!(matches!(&error, PickError::NotOnMain { key, base_ref } if key == "KAN-99" && base_ref == "main"));
    assert_eq!(error.to_string(), "KAN-99 is not on main");
}

#[tokio::test]
async fn scanning_a_key_from_a_disallowed_project_is_not_on_main() {
    let fake = history(Some("main"), vec![commit("d1", &["before"], "OPS-3: work")]);

    let error = ResolveTicketScan::new(shared(fake), projects()).execute(&repo(), "OPS-3").await.unwrap_err();

    assert!(matches!(error, PickError::NotOnMain { .. }));
}

#[tokio::test]
async fn scanning_a_merge_without_a_merge_base_is_an_error() {
    let fake = history(Some("main"), vec![commit("m1", &["main1", "tip"], "Merge branch 'KAN-7'")]);

    let error = ResolveTicketScan::new(shared(fake), projects()).execute(&repo(), "KAN-7").await.unwrap_err();

    assert!(matches!(error, PickError::NoMergeBase(ref sha) if sha == "m1"), "{error}");
}

#[tokio::test]
async fn scanning_without_a_base_branch_is_an_error() {
    let fake = history(None, vec![commit("d1", &["before"], "KAN-3: work")]);

    let error = ResolveTicketScan::new(shared(fake), projects()).execute(&repo(), "KAN-3").await.unwrap_err();

    assert!(matches!(error, PickError::NoBaseBranch(_)));
}

#[tokio::test]
async fn the_first_resolvable_candidate_is_the_base() {
    let fake = FakeHistory {
        candidates: vec![candidate("origin/release"), candidate("origin/main")],
        resolvable: vec!["origin/main".into()],
        commits: vec![commit("d1", &["before"], "KAN-3: work")],
        ..FakeHistory::default()
    };

    let list = ListMainTickets::new(shared(fake), projects()).execute(&repo(), "").await.unwrap();

    assert_eq!(list.base_ref, "origin/main");
}

fn open_branch(branch: &str, sha: &str) -> OpenBranch {
    OpenBranch {
        branch: branch.into(),
        sha: sha.into(),
        subject: "wip".into(),
        author: "Dev".into(),
        committed_at: 1_700_000_100,
    }
}

#[tokio::test]
async fn listing_keeps_merged_work_and_an_open_branch_of_one_key_apart() {
    let fake = FakeHistory {
        branches: vec![open_branch("feature/KAN-1-rework", "tip2"), open_branch("OPS-4-deploy", "tip3")],
        ..history(Some("origin/main"), vec![commit("m1", &["p1", "p2"], "Merge branch 'KAN-1-x'")])
    };

    let list = ListMainTickets::new(shared(fake), projects()).execute(&repo(), "").await.unwrap();

    assert_eq!(list.tickets.iter().map(|t| t.key.as_str()).collect::<Vec<_>>(), vec!["KAN-1"]);
    let open: Vec<(&str, &str)> = list.open.iter().map(|t| (t.key.as_str(), t.tip.branch.as_str())).collect();
    assert_eq!(open, vec![("KAN-1", "feature/KAN-1-rework")]);
}

#[tokio::test]
async fn scanning_an_open_branch_covers_it_from_the_merge_base_every_time() {
    let mut fake = FakeHistory {
        branches: vec![open_branch("feature/KAN-13-a", "tip-a"), open_branch("feature/KAN-13-b", "tip-b")],
        ..history(Some("origin/main"), vec![])
    };
    fake.merge_bases.insert(("origin/main".into(), "tip-b".into()), "fork".into());
    let resolver = ResolveTicketScan::new(shared(fake), projects());

    let first = resolver.execute_open(&repo(), "kan-13", "feature/KAN-13-b").await.unwrap();
    let again = resolver.execute_open(&repo(), "kan-13", "feature/KAN-13-b").await.unwrap();

    assert_eq!(first.key, "KAN-13");
    assert_eq!(first.branch.as_deref(), Some("feature/KAN-13-b"));
    assert_eq!((first.base.as_str(), first.head.as_str()), ("fork", "tip-b"));
    assert!(first.included_commits.is_empty() && first.excluded_commits.is_empty());
    assert_eq!(first, again);
}

#[tokio::test]
async fn scanning_a_branch_that_is_not_open_for_the_key_is_an_error() {
    let fake = FakeHistory { branches: vec![open_branch("KAN-13-a", "tip")], ..history(Some("main"), vec![]) };
    let resolver = ResolveTicketScan::new(shared(fake), projects());

    let error = resolver.execute_open(&repo(), "KAN-13", "KAN-13-gone").await.unwrap_err();
    assert_eq!(error.to_string(), "KAN-13 has no open branch KAN-13-gone");

    let error = resolver.execute_open(&repo(), "KAN-14", "KAN-13-a").await.unwrap_err();
    assert!(matches!(error, PickError::NotOpen { .. }));
}

#[tokio::test]
async fn scanning_an_open_branch_unrelated_to_the_base_is_an_error() {
    let fake = FakeHistory { branches: vec![open_branch("KAN-13-a", "tip")], ..history(Some("main"), vec![]) };

    let error =
        ResolveTicketScan::new(shared(fake), projects()).execute_open(&repo(), "KAN-13", "KAN-13-a").await.unwrap_err();

    assert!(matches!(error, PickError::NoMergeBase(ref sha) if sha == "tip"), "{error}");
}

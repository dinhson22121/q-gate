use std::collections::HashSet;

pub const RECENT_MAIN_COMMITS: usize = 20;
pub const MAX_TICKETS: usize = 20;
pub const MAIN_HISTORY_DEPTH: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MainCommit {
    pub sha: String,
    pub parents: Vec<String>,
    pub author: String,
    pub committed_at: i64,
    pub subject: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandingStyle {
    Merge,
    Direct,
}

impl LandingStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Direct => "direct",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandedTicket {
    pub key: String,
    pub branch: Option<String>,
    pub sha: String,
    pub subject: String,
    pub author: String,
    pub committed_at: i64,
    pub style: LandingStyle,
    pub parents: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterveningCommit {
    pub parent: String,
    pub sha: String,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketLandings {
    pub landings: Vec<LandedTicket>,
    pub intervening: Vec<InterveningCommit>,
}

pub fn pr_number(subject: &str) -> Option<u32> {
    if let Some(rest) = subject.strip_prefix("Merge pull request #") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        return digits.parse().ok();
    }
    let trimmed = subject.trim_end();
    if let Some(inner) = trimmed.strip_suffix(')').and_then(|s| s.rsplit_once("(#")).map(|(_, n)| n)
        && !inner.is_empty()
        && inner.bytes().all(|b| b.is_ascii_digit())
    {
        return inner.parse().ok();
    }
    None
}

pub fn merged_branch(subject: &str) -> Option<String> {
    if let Some(rest) = subject.strip_prefix("Merge remote-tracking branch '") {
        return quoted(rest).and_then(|name| name.split_once('/')).and_then(|(_, branch)| non_empty(branch));
    }
    if let Some(rest) = subject.strip_prefix("Merge branch '") {
        return quoted(rest).and_then(non_empty);
    }
    let rest = subject.strip_prefix("Merge pull request #")?;
    let (_, from) = rest.split_once(" from ")?;
    from.trim().split_once('/').and_then(|(_, branch)| non_empty(branch))
}

fn quoted(rest: &str) -> Option<&str> {
    rest.split_once('\'').map(|(name, _)| name)
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

const REVERT_PREFIX: &str = "Revert \"";
const MERGE_BRANCH_PREFIX: &str = "Merge branch '";
const MERGE_TRACKING_PREFIX: &str = "Merge remote-tracking branch '";

pub fn landed_tickets(
    commits: &[MainCommit],
    key_of: impl Fn(Option<&str>, &str) -> Option<String>,
    base_branch: &str,
    query: &str,
) -> Vec<LandedTicket> {
    let needle = query.trim().to_lowercase();
    let scope = if needle.is_empty() { RECENT_MAIN_COMMITS } else { commits.len() };
    let matches = |ticket: &LandedTicket| {
        needle.is_empty()
            || [Some(ticket.key.as_str()), ticket.branch.as_deref(), Some(ticket.subject.as_str())]
                .into_iter()
                .flatten()
                .any(|field| field.to_lowercase().contains(&needle))
    };
    collect(commits, &key_of, base_branch, scope, MAX_TICKETS, matches)
}

pub fn find_ticket(
    commits: &[MainCommit],
    key_of: impl Fn(Option<&str>, &str) -> Option<String>,
    base_branch: &str,
    key: &str,
) -> Option<LandedTicket> {
    collect(commits, &key_of, base_branch, commits.len(), usize::MAX, |ticket| ticket.key.eq_ignore_ascii_case(key))
        .into_iter()
        .next()
}

pub fn find_all_ticket_landings(
    commits: &[MainCommit],
    key_of: impl Fn(Option<&str>, &str) -> Option<String>,
    base_branch: &str,
    key: &str,
) -> Option<TicketLandings> {
    let mut matched_indices = Vec::new();
    let mut matched_tickets = Vec::new();
    for (idx, commit) in commits.iter().enumerate() {
        if commit.parents.is_empty() {
            continue;
        }
        let branch = merged_branch(&commit.subject);
        if is_excluded(&commit.subject, branch.as_deref(), base_branch) {
            continue;
        }
        let Some(found_key) = key_of(branch.as_deref(), &commit.message) else { continue };
        if found_key.eq_ignore_ascii_case(key) {
            matched_indices.push(idx);
            matched_tickets.push(landed(commit, found_key, branch));
        }
    }
    if matched_indices.is_empty() {
        return None;
    }
    let newest_idx = matched_indices[0];
    let oldest_idx = *matched_indices.last().unwrap();
    let matched_set: HashSet<usize> = matched_indices.iter().copied().collect();
    let mut intervening = Vec::new();
    for idx in (newest_idx + 1..oldest_idx).rev() {
        if matched_set.contains(&idx) {
            continue;
        }
        let commit = &commits[idx];
        if let Some(parent) = commit.parents.first() {
            intervening.push(InterveningCommit {
                parent: parent.clone(),
                sha: commit.sha.clone(),
                subject: commit.subject.clone(),
            });
        }
    }
    matched_tickets.reverse();
    Some(TicketLandings { landings: matched_tickets, intervening })
}

fn collect(
    commits: &[MainCommit],
    key_of: &impl Fn(Option<&str>, &str) -> Option<String>,
    base_branch: &str,
    scope: usize,
    cap: usize,
    matches: impl Fn(&LandedTicket) -> bool,
) -> Vec<LandedTicket> {
    let mut seen = HashSet::new();
    let mut tickets = Vec::new();
    for commit in commits.iter().filter(|commit| !commit.parents.is_empty()).take(scope) {
        if tickets.len() >= cap {
            break;
        }
        let branch = merged_branch(&commit.subject);
        if is_excluded(&commit.subject, branch.as_deref(), base_branch) {
            continue;
        }
        let Some(key) = key_of(branch.as_deref(), &commit.message) else { continue };
        if !seen.insert(key.clone()) {
            continue;
        }
        let ticket = landed(commit, key, branch);
        if matches(&ticket) {
            tickets.push(ticket);
        }
    }
    tickets
}

fn is_excluded(subject: &str, branch: Option<&str>, base_branch: &str) -> bool {
    subject.starts_with(REVERT_PREFIX)
        || branch == Some(base_branch)
        || merge_target(subject).is_some_and(|target| target != base_branch)
}

fn merge_target(subject: &str) -> Option<&str> {
    if !subject.starts_with(MERGE_BRANCH_PREFIX) && !subject.starts_with(MERGE_TRACKING_PREFIX) {
        return None;
    }
    subject.split_once(" into ").map(|(_, target)| target.trim()).filter(|target| !target.is_empty())
}

fn landed(commit: &MainCommit, key: String, branch: Option<String>) -> LandedTicket {
    let style = if commit.parents.len() >= 2 { LandingStyle::Merge } else { LandingStyle::Direct };
    LandedTicket {
        key,
        branch,
        sha: commit.sha.clone(),
        subject: commit.subject.clone(),
        author: commit.author.clone(),
        committed_at: commit.committed_at,
        style,
        parents: commit.parents.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "main";

    fn key_of(branch: Option<&str>, message: &str) -> Option<String> {
        let text = format!("{} {message}", branch.unwrap_or_default()).to_uppercase();
        let tokens: Vec<&str> = text.split(|c: char| !c.is_ascii_alphanumeric()).collect();
        tokens
            .windows(2)
            .find(|pair| {
                matches!(pair[0], "KAN" | "OPS") && !pair[1].is_empty() && pair[1].bytes().all(|b| b.is_ascii_digit())
            })
            .map(|pair| format!("{}-{}", pair[0], pair[1]))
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

    fn merge(sha: &str, subject: &str) -> MainCommit {
        commit(sha, &["p1", "p2"], subject)
    }

    #[test]
    fn parses_branch_from_each_merge_subject_form() {
        assert_eq!(merged_branch("Merge branch 'KAN-1-login'"), Some("KAN-1-login".into()));
        assert_eq!(merged_branch("Merge branch 'KAN-1' into develop"), Some("KAN-1".into()));
        assert_eq!(merged_branch("Merge remote-tracking branch 'origin/feature/KAN-2'"), Some("feature/KAN-2".into()));
        assert_eq!(merged_branch("Merge pull request #42 from acme/KAN-3-fix"), Some("KAN-3-fix".into()));
    }

    #[test]
    fn ignores_subjects_that_are_not_merge_subjects_or_lack_a_branch() {
        for subject in [
            "KAN-4: squash of work",
            "Merge branch ''",
            "Merge remote-tracking branch 'origin'",
            "Merge pull request #1 from nobranch",
            "Merge branch 'unterminated",
        ] {
            assert_eq!(merged_branch(subject), None, "{subject}");
        }
    }

    #[test]
    fn merge_commits_are_merge_style_and_single_parent_commits_are_direct() {
        let commits = [merge("m1", "Merge branch 'KAN-1'"), commit("d1", &["p"], "KAN-2: direct")];
        let tickets = landed_tickets(&commits, key_of, BASE, "");
        assert_eq!(tickets.len(), 2);
        assert_eq!(tickets[0].style, LandingStyle::Merge);
        assert_eq!(tickets[0].style.as_str(), "merge");
        assert_eq!(tickets[1].style, LandingStyle::Direct);
        assert_eq!(tickets[1].style.as_str(), "direct");
        assert_eq!(tickets[0].parents, vec!["p1".to_string(), "p2".to_string()]);
    }

    #[test]
    fn newest_commit_wins_for_a_ticket_landed_more_than_once() {
        let commits = [commit("new", &["p"], "KAN-9: second"), commit("old", &["p"], "KAN-9: first")];
        let tickets = landed_tickets(&commits, key_of, BASE, "");
        assert_eq!(tickets.len(), 1);
        assert_eq!(tickets[0].sha, "new");
    }

    #[test]
    fn root_commits_and_commits_without_a_key_are_dropped() {
        let commits = [commit("root", &[], "KAN-1: initial"), commit("chore", &["p"], "bump deps")];
        assert!(landed_tickets(&commits, key_of, BASE, "").is_empty());
    }

    #[test]
    fn empty_query_only_looks_at_the_twenty_newest_commits() {
        let mut commits: Vec<MainCommit> =
            (0..RECENT_MAIN_COMMITS).map(|i| commit(&format!("c{i}"), &["p"], "chore")).collect();
        commits.push(commit("old", &["p"], "KAN-7: old"));
        assert!(landed_tickets(&commits, key_of, BASE, "").is_empty());
        assert_eq!(landed_tickets(&commits, key_of, BASE, "KAN-7").len(), 1);
    }

    #[test]
    fn query_matches_key_branch_or_subject_case_insensitively_over_all_commits() {
        let mut commits: Vec<MainCommit> =
            (0..RECENT_MAIN_COMMITS).map(|i| commit(&format!("c{i}"), &["p"], "chore")).collect();
        commits.push(merge("m", "Merge branch 'OPS-5-deploy'"));
        commits.push(commit("s", &["p"], "KAN-8: Add Login Page"));
        let by_key = landed_tickets(&commits, key_of, BASE, "ops-5");
        assert_eq!(by_key.iter().map(|t| t.key.as_str()).collect::<Vec<_>>(), vec!["OPS-5"]);
        assert_eq!(landed_tickets(&commits, key_of, BASE, "  DEPLOY ").len(), 1);
        assert_eq!(landed_tickets(&commits, key_of, BASE, "login page")[0].key, "KAN-8");
        assert!(landed_tickets(&commits, key_of, BASE, "nothing-here").is_empty());
    }

    #[test]
    fn result_is_capped_at_twenty_tickets() {
        let commits: Vec<MainCommit> =
            (0..30).map(|i| commit(&format!("c{i}"), &["p"], &format!("KAN-{}: work", i + 1))).collect();
        assert_eq!(landed_tickets(&commits, key_of, BASE, "KAN").len(), MAX_TICKETS);
        assert_eq!(landed_tickets(&commits, key_of, BASE, "").len(), RECENT_MAIN_COMMITS.min(MAX_TICKETS));
    }

    #[test]
    fn find_ticket_matches_the_key_case_insensitively_and_searches_all_commits() {
        let mut commits: Vec<MainCommit> =
            (0..RECENT_MAIN_COMMITS).map(|i| commit(&format!("c{i}"), &["p"], "chore")).collect();
        commits.push(commit("deep", &["p"], "KAN-12: deep history"));
        let found = find_ticket(&commits, key_of, BASE, "kan-12").unwrap();
        assert_eq!(found.key, "KAN-12");
        assert_eq!(found.sha, "deep");
        assert!(find_ticket(&commits, key_of, BASE, "KAN-99").is_none());
    }

    #[test]
    fn parses_branch_of_a_merge_from_a_host_qualified_remote() {
        assert_eq!(merged_branch("Merge branch 'KAN-9' of github.com:org/repo"), Some("KAN-9".into()));
    }

    #[test]
    fn reverts_are_not_landings() {
        let commits = [commit("r", &["p"], "Revert \"KAN-1: thing\""), commit("o", &["p"], "KAN-1: thing")];
        let tickets = landed_tickets(&commits, key_of, BASE, "");
        assert_eq!(tickets.iter().map(|t| t.sha.as_str()).collect::<Vec<_>>(), vec!["o"]);
    }

    #[test]
    fn back_merges_of_the_base_branch_are_not_landings() {
        let commits = [
            merge("m1", "Merge branch 'main' into KAN-2-feature"),
            merge("m2", "Merge remote-tracking branch 'origin/main' into KAN-3-work"),
            merge("m3", "Merge branch 'KAN-4' into develop"),
            merge("m4", "Merge branch 'KAN-5' into main"),
        ];
        let tickets = landed_tickets(&commits, key_of, BASE, "");
        assert_eq!(tickets.iter().map(|t| t.key.as_str()).collect::<Vec<_>>(), vec!["KAN-5"]);
    }

    #[test]
    fn the_base_branch_name_decides_which_merge_targets_count() {
        let commits = [merge("m1", "Merge branch 'KAN-6' into release")];
        assert!(landed_tickets(&commits, key_of, "release", "").len() == 1);
        assert!(landed_tickets(&commits, key_of, BASE, "").is_empty());
    }

    #[test]
    fn a_key_that_only_appears_in_the_merge_body_is_found() {
        let body_only = MainCommit {
            message: "Merge branch 'feature-x'\n\nKAN-7 finished the work".into(),
            ..merge("m1", "Merge branch 'feature-x'")
        };
        let tickets = landed_tickets(&[body_only], key_of, BASE, "");
        assert_eq!(tickets[0].key, "KAN-7");
        assert_eq!(tickets[0].branch.as_deref(), Some("feature-x"));
    }
}

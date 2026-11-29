use std::path::Path;

use super::git_inspector::GitRepoInspector;
use crate::watch::application::ports::{BaseCandidate, RepoInspector};

const FALLBACK_BASE_BRANCHES: [&str; 2] = ["main", "master"];

fn defaults(remote: &str, configured: &str) -> Vec<BaseCandidate> {
    let branches: Vec<&str> = if configured.is_empty() { FALLBACK_BASE_BRANCHES.to_vec() } else { vec![configured] };
    branches
        .into_iter()
        .map(|branch| BaseCandidate { rev: format!("{remote}/{branch}"), branch: branch.to_owned() })
        .collect()
}

async fn declared_branch(repo: &Path, default: &BaseCandidate) -> Option<String> {
    GitRepoInspector::new().repo_base_branch(repo, &default.rev).await
}

pub async fn watched_base_refs(repo: &Path, remote: &str, configured: &str) -> Vec<String> {
    let mut refs = Vec::new();
    for default in defaults(remote, configured) {
        let rev = match declared_branch(repo, &default).await {
            Some(branch) => format!("{remote}/{branch}"),
            None => default.rev,
        };
        refs.push(rev);
    }
    refs
}

pub async fn base_candidates(repo: &Path, remote: &str, configured: &str) -> Vec<BaseCandidate> {
    let mut candidates: Vec<BaseCandidate> = Vec::new();
    for default in defaults(remote, configured) {
        if let Some(branch) = declared_branch(repo, &default).await {
            push_unique(&mut candidates, BaseCandidate { rev: format!("{remote}/{branch}"), branch });
        }
        push_unique(&mut candidates, default);
    }
    candidates
}

fn push_unique(candidates: &mut Vec<BaseCandidate>, candidate: BaseCandidate) {
    if !candidates.iter().any(|known| known.rev == candidate.rev) {
        candidates.push(candidate);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configured_base_branch_is_the_only_default() {
        let revs: Vec<String> = defaults("origin", "develop").into_iter().map(|c| c.rev).collect();
        assert_eq!(revs, vec!["origin/develop".to_string()]);
    }

    #[test]
    fn without_a_configured_base_main_and_master_are_the_defaults() {
        let revs: Vec<String> = defaults("upstream", "").into_iter().map(|c| c.rev).collect();
        assert_eq!(revs, vec!["upstream/main".to_string(), "upstream/master".to_string()]);
    }
}

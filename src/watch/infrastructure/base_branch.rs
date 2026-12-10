use crate::watch::application::ports::BaseCandidate;

const FALLBACK_BASE_BRANCHES: [&str; 2] = ["main", "master"];

fn defaults(remote: &str, configured: &str) -> Vec<BaseCandidate> {
    let branches: Vec<&str> = if configured.is_empty() { FALLBACK_BASE_BRANCHES.to_vec() } else { vec![configured] };
    branches
        .into_iter()
        .map(|branch| BaseCandidate { rev: format!("{remote}/{branch}"), branch: branch.to_owned() })
        .collect()
}

pub fn watched_base_refs(remote: &str, configured: &str) -> Vec<String> {
    defaults(remote, configured).into_iter().map(|candidate| candidate.rev).collect()
}

pub fn base_candidates(remote: &str, configured: &str) -> Vec<BaseCandidate> {
    defaults(remote, configured)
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

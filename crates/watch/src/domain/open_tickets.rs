use super::main_tickets::MAX_TICKETS;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenBranch {
    pub branch: String,
    pub sha: String,
    pub subject: String,
    pub author: String,
    pub committed_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenTicket {
    pub key: String,
    pub tip: OpenBranch,
}

impl OpenTicket {
    fn matches(&self, needle: &str) -> bool {
        needle.is_empty()
            || [&self.key, &self.tip.branch, &self.tip.subject]
                .into_iter()
                .any(|field| field.to_lowercase().contains(needle))
    }
}

pub fn open_tickets(
    branches: Vec<OpenBranch>,
    key_of: impl Fn(&str) -> Option<String>,
    base_branch: &str,
    query: &str,
) -> Vec<OpenTicket> {
    let needle = query.trim().to_lowercase();
    let mut tickets: Vec<OpenTicket> =
        keyed(branches, key_of, base_branch).filter(|ticket| ticket.matches(&needle)).collect();
    tickets.sort_by_key(|ticket| std::cmp::Reverse(ticket.tip.committed_at));
    tickets.truncate(MAX_TICKETS);
    tickets
}

pub fn find_open_ticket(
    branches: Vec<OpenBranch>,
    key_of: impl Fn(&str) -> Option<String>,
    base_branch: &str,
    key: &str,
    branch: &str,
) -> Option<OpenTicket> {
    keyed(branches, key_of, base_branch)
        .find(|ticket| ticket.tip.branch == branch && ticket.key.eq_ignore_ascii_case(key))
}

fn keyed(
    branches: Vec<OpenBranch>,
    key_of: impl Fn(&str) -> Option<String>,
    base_branch: &str,
) -> impl Iterator<Item = OpenTicket> {
    branches
        .into_iter()
        .filter(move |tip| tip.branch != base_branch)
        .filter_map(move |tip| key_of(&tip.branch).map(|key| OpenTicket { key, tip }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tip(branch: &str, committed_at: i64) -> OpenBranch {
        OpenBranch {
            branch: branch.into(),
            sha: format!("sha-{branch}"),
            subject: format!("work on {branch}"),
            author: "Dev".into(),
            committed_at,
        }
    }

    fn key_of(branch: &str) -> Option<String> {
        let start = branch.find("KAN-")?;
        let digits: String = branch[start + 4..].chars().take_while(char::is_ascii_digit).collect();
        (!digits.is_empty()).then(|| format!("KAN-{digits}"))
    }

    fn names(tickets: &[OpenTicket]) -> Vec<&str> {
        tickets.iter().map(|ticket| ticket.tip.branch.as_str()).collect()
    }

    #[test]
    fn lists_keyed_branches_newest_first_and_skips_the_base_and_unkeyed_ones() {
        let branches = vec![tip("KAN-1-a", 10), tip("spike", 40), tip("KAN-9-release", 50), tip("KAN-2-b", 30)];

        let tickets = open_tickets(branches, key_of, "KAN-9-release", "");

        assert_eq!(names(&tickets), vec!["KAN-2-b", "KAN-1-a"]);
        assert_eq!(tickets[0].key, "KAN-2");
    }

    #[test]
    fn several_branches_of_one_key_are_separate_rows() {
        let tickets = open_tickets(vec![tip("KAN-1-a", 10), tip("KAN-1-b", 20)], key_of, "main", "kan-1");

        assert_eq!(names(&tickets), vec!["KAN-1-b", "KAN-1-a"]);
    }

    #[test]
    fn the_query_matches_key_branch_or_subject_ignoring_case() {
        let branches = || vec![tip("KAN-1-login", 10), tip("KAN-2-pay", 20)];

        assert_eq!(names(&open_tickets(branches(), key_of, "main", " LOGIN ")), vec!["KAN-1-login"]);
        assert_eq!(names(&open_tickets(branches(), key_of, "main", "kan-2")), vec!["KAN-2-pay"]);
        assert_eq!(names(&open_tickets(branches(), key_of, "main", "work on kan-1")), vec!["KAN-1-login"]);
        assert!(open_tickets(branches(), key_of, "main", "absent").is_empty());
    }

    #[test]
    fn the_list_is_capped_to_the_newest_branches() {
        let branches = (0..=MAX_TICKETS as i64).map(|i| tip(&format!("KAN-{i}"), i)).collect();

        let tickets = open_tickets(branches, key_of, "main", "");

        assert_eq!(tickets.len(), MAX_TICKETS);
        assert!(tickets.iter().all(|ticket| ticket.tip.committed_at > 0));
    }

    #[test]
    fn finding_needs_the_exact_branch_and_its_own_key() {
        let branches = || vec![tip("KAN-1-a", 10), tip("KAN-1-b", 20)];

        let found = find_open_ticket(branches(), key_of, "main", "kan-1", "KAN-1-a").unwrap();
        assert_eq!((found.key.as_str(), found.tip.sha.as_str()), ("KAN-1", "sha-KAN-1-a"));
        assert!(find_open_ticket(branches(), key_of, "main", "KAN-1", "KAN-1").is_none());
        assert!(find_open_ticket(branches(), key_of, "main", "KAN-2", "KAN-1-a").is_none());
    }
}

use std::collections::HashSet;

const FIELD_SEP: char = '\0';
const FIELDS_PER_COMMIT: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstParentCommit {
    pub sha: String,
    pub parents: Vec<String>,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedBranch {
    pub tip: String,
    pub label: String,
}

pub fn parse_first_parent_log(stdout: &str) -> Vec<FirstParentCommit> {
    let fields: Vec<&str> = stdout.split(FIELD_SEP).collect();
    let (records, _) = fields.as_chunks::<FIELDS_PER_COMMIT>();
    records.iter().filter_map(parse_record).collect()
}

fn parse_record(fields: &[&str; FIELDS_PER_COMMIT]) -> Option<FirstParentCommit> {
    let [sha, parents, subject] = fields;
    let sha = sha.trim();
    (!sha.is_empty()).then(|| FirstParentCommit {
        sha: sha.to_owned(),
        parents: parents.split_whitespace().map(str::to_owned).collect(),
        subject: subject.trim().to_owned(),
    })
}

pub fn extract_branch_name(subject: &str) -> Option<String> {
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

pub fn clean_name_rev(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "undefined" {
        return None;
    }
    let without_offset = trimmed.split(['~', '^']).next().unwrap_or(trimmed);
    let stripped = if let Some(rest) = without_offset.strip_prefix("remotes/") {
        rest.split_once('/').map(|(_, branch)| branch).unwrap_or(rest)
    } else {
        without_offset
    };
    non_empty(stripped)
}

pub fn merged_branch_label(subject: &str, name_rev: Option<&str>, tip: &str) -> String {
    extract_branch_name(subject)
        .or_else(|| name_rev.and_then(clean_name_rev))
        .unwrap_or_else(|| short_sha(tip).to_owned())
}

fn quoted(rest: &str) -> Option<&str> {
    rest.split_once('\'').map(|(name, _)| name)
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn short_sha(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

pub fn collect_foreign_merges(
    commits: &[FirstParentCommit],
    is_on_main: impl Fn(&str) -> bool,
    resolve_name: impl Fn(&str) -> Option<String>,
) -> Vec<MergedBranch> {
    let mut seen = HashSet::new();
    let mut foreign = Vec::new();
    for commit in commits.iter().rev() {
        for other_parent in commit.parents.iter().skip(1) {
            if is_on_main(other_parent) || !seen.insert(other_parent.as_str()) {
                continue;
            }
            let label = match extract_branch_name(&commit.subject) {
                Some(name) => name,
                None => {
                    let rev_name = resolve_name(other_parent);
                    merged_branch_label(&commit.subject, rev_name.as_deref(), other_parent)
                }
            };
            foreign.push(MergedBranch { tip: other_parent.clone(), label });
        }
    }
    foreign
}

pub fn excluded_branches_note(branches: &[MergedBranch]) -> String {
    format!("excluded merged branches: {}", unique_labels(branches).join(", "))
}

pub fn fallback_note(branches: &[MergedBranch]) -> String {
    format!(
        "could not build effective base excluding merged branches ({}) due to merge conflict; reviewing full diff",
        unique_labels(branches).join(", ")
    )
}

fn unique_labels(branches: &[MergedBranch]) -> Vec<&str> {
    let mut seen = HashSet::new();
    branches.iter().map(|b| b.label.as_str()).filter(|label| seen.insert(*label)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(sha: &str, parents: &[&str], subject: &str) -> FirstParentCommit {
        FirstParentCommit {
            sha: sha.into(),
            parents: parents.iter().map(|p| (*p).into()).collect(),
            subject: subject.into(),
        }
    }

    #[test]
    fn parses_first_parent_log_records() {
        let raw = "aaa\0p1 p2\0Merge branch 'feat/QES-62'\0\nbbb\0p0\0own commit\0\n";
        let commits = parse_first_parent_log(raw);
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].sha, "aaa");
        assert_eq!(commits[0].parents, vec!["p1", "p2"]);
        assert_eq!(commits[0].subject, "Merge branch 'feat/QES-62'");
        assert_eq!(commits[1].sha, "bbb");
        assert_eq!(commits[1].parents, vec!["p0"]);
    }

    #[test]
    fn extracts_branch_label_prefers_subject_then_name_rev_then_short_sha() {
        assert_eq!(
            merged_branch_label("Merge branch 'feat/QES-62' into feat/QES-66", Some("other"), "1234567890"),
            "feat/QES-62"
        );
        assert_eq!(
            merged_branch_label("Merge remote-tracking branch 'origin/feat/QES-62'", None, "1234567890"),
            "feat/QES-62"
        );
        assert_eq!(
            merged_branch_label("Merge pull request #41 from user/feat/QES-62", None, "1234567890"),
            "feat/QES-62"
        );
        assert_eq!(
            merged_branch_label("chore: QES-63 merge QES-62", Some("remotes/origin/feat/QES-62~1"), "abcdef123456"),
            "feat/QES-62"
        );
        assert_eq!(merged_branch_label("custom merge message", Some("undefined"), "abcdef123456"), "abcdef1");
        assert_eq!(merged_branch_label("custom merge message", None, "abcdef123456"), "abcdef1");
    }

    #[test]
    fn collects_foreign_merges_in_chronological_order_and_skips_main() {
        let commits = vec![
            commit("c4", &["c3"], "own work"),
            commit("c3", &["c2", "b2tip"], "chore: QES-66 merge QES-63"),
            commit("c2", &["c1", "maintip"], "Merge branch 'main'"),
            commit("c1", &["c0", "b1tip"], "Merge branch 'feat/QES-62'"),
        ];

        let foreign = collect_foreign_merges(
            &commits,
            |sha| sha == "maintip",
            |sha| (sha == "b2tip").then(|| "feat/QES-63".into()),
        );

        let labels: Vec<(&str, &str)> = foreign.iter().map(|b| (b.tip.as_str(), b.label.as_str())).collect();
        assert_eq!(labels, vec![("b1tip", "feat/QES-62"), ("b2tip", "feat/QES-63")]);
        assert_eq!(excluded_branches_note(&foreign), "excluded merged branches: feat/QES-62, feat/QES-63");
        assert!(fallback_note(&foreign).contains("feat/QES-62, feat/QES-63"));
    }

    #[test]
    fn clean_name_rev_handles_undefined_suffixes_and_remote_prefix() {
        assert_eq!(clean_name_rev("undefined\n"), None);
        assert_eq!(clean_name_rev("  "), None);
        assert_eq!(clean_name_rev("feat/QES-62~2"), Some("feat/QES-62".into()));
        assert_eq!(clean_name_rev("feat/QES-62^2"), Some("feat/QES-62".into()));
        assert_eq!(clean_name_rev("remotes/origin/feat/QES-62~1\n"), Some("feat/QES-62".into()));
        assert_eq!(clean_name_rev("remotes/upstream/release/v1^0"), Some("release/v1".into()));
    }

    #[test]
    fn deduplicates_repeated_branch_labels_in_notes() {
        let branches = vec![
            MergedBranch { tip: "tip1".into(), label: "feat/QES-62".into() },
            MergedBranch { tip: "tip2".into(), label: "feat/QES-62".into() },
        ];
        assert_eq!(excluded_branches_note(&branches), "excluded merged branches: feat/QES-62");
    }
}

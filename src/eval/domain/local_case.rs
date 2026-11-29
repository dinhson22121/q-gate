use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::case::{CaseCriterion, CaseError, CaseTicket, ExpectedFinding, ForbiddenFinding, GoldenCase, validate_case};

pub const DEFAULT_LOCAL_CASE_CAP: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LocalCaseOrigin {
    Imported { run_id: i64 },
    Merged { run_id: i64 },
    Generated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalCaseStatus {
    Active,
    Draft,
    Archived,
}

impl LocalCaseStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Draft => "draft",
            Self::Archived => "archived",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "active" => Some(Self::Active),
            "draft" => Some(Self::Draft),
            "archived" => Some(Self::Archived),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalCaseInput {
    pub repo_name: String,
    pub repo_path: String,
    pub base_commit: String,
    pub head_commit: String,
    pub origin: LocalCaseOrigin,
    pub case: GoldenCase,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalCase {
    pub id: String,
    pub repo_name: String,
    pub repo_path: String,
    pub base_commit: String,
    pub head_commit: String,
    pub origin: LocalCaseOrigin,
    pub status: LocalCaseStatus,
    pub case: GoldenCase,
    pub dedupe_key: String,
    pub created_at: DateTime<Utc>,
}

impl LocalCase {
    pub fn new(input: LocalCaseInput, created_at: DateTime<Utc>) -> Result<Self, CaseError> {
        validate_case(&input.case)?;
        validate_repo_name(&input.repo_name)?;
        validate_repo_path(&input.repo_path)?;
        validate_commit(&input.base_commit)?;
        validate_commit(&input.head_commit)?;
        let dedupe_key = dedupe_key(&input.repo_path, &input.base_commit, &input.head_commit);
        Ok(Self {
            id: input.case.id.clone(),
            repo_name: input.repo_name,
            repo_path: input.repo_path,
            base_commit: input.base_commit,
            head_commit: input.head_commit,
            origin: input.origin,
            status: LocalCaseStatus::Active,
            case: input.case,
            dedupe_key,
            created_at,
        })
    }

    pub fn content_hash(&self) -> String {
        content_hash(&self.repo_path, &self.base_commit, &self.head_commit, &self.case)
    }
}

#[derive(Serialize)]
struct Labels<'a> {
    ticket: &'a Option<CaseTicket>,
    criteria: &'a [CaseCriterion],
    expected: &'a [ExpectedFinding],
    forbidden: &'a [ForbiddenFinding],
}

pub fn dedupe_key(repo_path: &str, base_commit: &str, head_commit: &str) -> String {
    digest(&[repo_path, base_commit, head_commit])
}

pub fn content_hash(repo_path: &str, base_commit: &str, head_commit: &str, case: &GoldenCase) -> String {
    let labels =
        Labels { ticket: &case.ticket, criteria: &case.criteria, expected: &case.expected, forbidden: &case.forbidden };
    let labels = serde_json::to_string(&labels).expect("case labels are plain data and always serialize");
    digest(&[repo_path, base_commit, head_commit, &labels])
}

fn digest(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

fn is_auto_import(origin: &LocalCaseOrigin) -> bool {
    matches!(origin, LocalCaseOrigin::Merged { .. })
}

pub fn cases_to_archive(cases: &[LocalCase], cap: usize, keep: &str) -> Vec<String> {
    let auto = cases.iter().find(|c| c.id == keep).is_some_and(|c| is_auto_import(&c.origin));
    let mut active: Vec<&LocalCase> =
        cases.iter().filter(|c| c.status == LocalCaseStatus::Active && is_auto_import(&c.origin) == auto).collect();
    active.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
    let (generated, archivable): (Vec<&LocalCase>, Vec<&LocalCase>) =
        active.into_iter().partition(|case| matches!(case.origin, LocalCaseOrigin::Generated));
    let room = cap.saturating_sub(generated.len());
    let excess = archivable.len().saturating_sub(room);
    archivable.into_iter().filter(|case| case.id != keep).take(excess).map(|case| case.id.clone()).collect()
}

fn validate_repo_name(name: &str) -> Result<(), CaseError> {
    if name.trim().is_empty() {
        return Err(CaseError("repo name must not be empty".into()));
    }
    Ok(())
}

fn validate_repo_path(path: &str) -> Result<(), CaseError> {
    if path.trim().is_empty() || path.contains('\0') {
        return Err(CaseError("repo path must be a non-empty path".into()));
    }
    Ok(())
}

pub fn validate_commit(commit: &str) -> Result<(), CaseError> {
    let is_full_id = matches!(commit.len(), 40 | 64);
    if !is_full_id || !commit.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(CaseError(format!("commit '{commit}' must be a full lowercase object id")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::eval::domain::case::ExpectedFinding;
    use crate::eval::domain::fixtures::case_with;
    use crate::review::application::Category;

    const BASE: &str = "1111111111111111111111111111111111111111";
    const HEAD: &str = "2222222222222222222222222222222222222222";

    fn at(day: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, day, 0, 0, 0).unwrap()
    }

    fn expected_at(line: u32) -> ExpectedFinding {
        ExpectedFinding {
            file: "a.go".into(),
            line,
            line_tolerance: 3,
            category: Category::Security,
            min_severity: None,
        }
    }

    fn case(id: &str, line: u32) -> GoldenCase {
        GoldenCase { id: id.into(), ..case_with(vec![expected_at(line)], vec![]) }
    }

    fn input(id: &str, origin: LocalCaseOrigin) -> LocalCaseInput {
        LocalCaseInput {
            repo_name: "shop".into(),
            repo_path: "/repos/shop".into(),
            base_commit: BASE.into(),
            head_commit: HEAD.into(),
            origin,
            case: case(id, 12),
        }
    }

    fn stored(id: &str, day: u32, origin: LocalCaseOrigin) -> LocalCase {
        LocalCase::new(input(id, origin), at(day)).unwrap()
    }

    #[test]
    fn a_new_local_case_is_active_and_takes_its_id_from_the_case() {
        let created = LocalCase::new(input("run-7", LocalCaseOrigin::Imported { run_id: 7 }), at(1)).unwrap();

        assert_eq!(created.id, "run-7");
        assert_eq!(created.status, LocalCaseStatus::Active);
        assert_eq!(created.dedupe_key, dedupe_key("/repos/shop", BASE, HEAD));
    }

    #[test]
    fn a_local_case_with_an_invalid_case_or_commit_is_refused() {
        let mut bad_case = input("a", LocalCaseOrigin::Generated);
        bad_case.case.id = "Bad_ID".into();
        let mut short_commit = input("a", LocalCaseOrigin::Generated);
        short_commit.head_commit = "abc123".into();
        let mut blank_repo = input("a", LocalCaseOrigin::Generated);
        blank_repo.repo_name = " ".into();

        for bad in [bad_case, short_commit, blank_repo] {
            assert!(LocalCase::new(bad, at(1)).is_err());
        }
    }

    #[test]
    fn commits_must_be_full_lowercase_object_ids() {
        assert!(validate_commit(BASE).is_ok());
        assert!(validate_commit(&"a".repeat(64)).is_ok());
        for bad in ["", "abc", &"A".repeat(40), "--output=x", &"g".repeat(40)] {
            assert!(validate_commit(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_dedupe_key_depends_on_repo_and_both_commits() {
        let key = dedupe_key("/repos/shop", BASE, HEAD);

        assert_eq!(key, dedupe_key("/repos/shop", BASE, HEAD));
        assert_ne!(key, dedupe_key("/repos/other", BASE, HEAD));
        assert_ne!(key, dedupe_key("/repos/shop", HEAD, BASE));
        assert_ne!(key, dedupe_key("/repos/shop", BASE, "3333333333333333333333333333333333333333"));
    }

    #[test]
    fn the_content_hash_follows_the_labels_not_the_description() {
        let mut described = case("a", 12);
        described.description = "something else".into();
        let base = content_hash("/repos/shop", BASE, HEAD, &case("a", 12));

        assert_eq!(base, content_hash("/repos/shop", BASE, HEAD, &described));
        assert_ne!(base, content_hash("/repos/shop", BASE, HEAD, &case("a", 13)));
        assert_ne!(base, content_hash("/repos/other", BASE, HEAD, &case("a", 12)));
    }

    #[test]
    fn the_stored_content_hash_matches_the_free_function() {
        let local = stored("a", 1, LocalCaseOrigin::Generated);

        assert_eq!(local.content_hash(), content_hash("/repos/shop", BASE, HEAD, &local.case));
    }

    #[test]
    fn retention_archives_the_oldest_active_cases_beyond_the_cap() {
        let cases = [
            stored("c", 3, LocalCaseOrigin::Imported { run_id: 3 }),
            stored("a", 1, LocalCaseOrigin::Imported { run_id: 1 }),
            stored("b", 2, LocalCaseOrigin::Imported { run_id: 2 }),
        ];

        assert_eq!(cases_to_archive(&cases, 2, ""), ["a"]);
        assert_eq!(cases_to_archive(&cases, 1, ""), ["a", "b"]);
        assert!(cases_to_archive(&cases, 3, "").is_empty());
    }

    #[test]
    fn auto_imported_cases_are_capped_apart_from_manual_ones() {
        let cases = [
            stored("manual-1", 1, LocalCaseOrigin::Imported { run_id: 1 }),
            stored("manual-2", 2, LocalCaseOrigin::Imported { run_id: 2 }),
            stored("merged-1", 3, LocalCaseOrigin::Merged { run_id: 3 }),
            stored("merged-2", 4, LocalCaseOrigin::Merged { run_id: 4 }),
        ];

        assert_eq!(cases_to_archive(&cases, 1, "merged-2"), ["merged-1"]);
        assert_eq!(cases_to_archive(&cases, 1, "manual-2"), ["manual-1"]);
        assert!(cases_to_archive(&cases, 2, "merged-2").is_empty());
    }

    #[test]
    fn retention_never_archives_generated_cases_and_they_use_up_the_cap() {
        let cases = [
            stored("gen", 1, LocalCaseOrigin::Generated),
            stored("imp", 2, LocalCaseOrigin::Imported { run_id: 2 }),
            stored("new", 3, LocalCaseOrigin::Imported { run_id: 3 }),
        ];

        assert_eq!(cases_to_archive(&cases, 2, ""), ["imp"]);
        assert_eq!(cases_to_archive(&cases, 0, ""), ["imp", "new"]);
    }

    #[test]
    fn retention_never_archives_the_case_just_stored() {
        let cases = [
            stored("gen", 1, LocalCaseOrigin::Generated),
            stored("imp", 2, LocalCaseOrigin::Imported { run_id: 2 }),
            stored("new", 3, LocalCaseOrigin::Imported { run_id: 3 }),
        ];

        assert_eq!(cases_to_archive(&cases, 0, "new"), ["imp"]);
    }

    #[test]
    fn a_full_set_of_generated_cases_leaves_a_new_import_unarchived() {
        let mut cases: Vec<LocalCase> =
            (0..20).map(|n| stored(&format!("gen-{n:02}"), 1, LocalCaseOrigin::Generated)).collect();
        cases.push(stored("new", 2, LocalCaseOrigin::Imported { run_id: 99 }));

        assert!(cases_to_archive(&cases, 20, "new").is_empty());
    }

    #[test]
    fn retention_ignores_cases_that_are_not_active() {
        let mut archived = stored("old", 1, LocalCaseOrigin::Imported { run_id: 1 });
        archived.status = LocalCaseStatus::Archived;
        let mut draft = stored("draft", 2, LocalCaseOrigin::Imported { run_id: 2 });
        draft.status = LocalCaseStatus::Draft;
        let cases = [archived, draft, stored("live", 3, LocalCaseOrigin::Imported { run_id: 3 })];

        assert!(cases_to_archive(&cases, 1, "").is_empty());
    }

    #[test]
    fn statuses_round_trip_through_their_text_form() {
        for status in [LocalCaseStatus::Active, LocalCaseStatus::Draft, LocalCaseStatus::Archived] {
            assert_eq!(LocalCaseStatus::parse(status.as_str()), Some(status));
        }
        assert_eq!(LocalCaseStatus::parse("deleted"), None);
    }
}

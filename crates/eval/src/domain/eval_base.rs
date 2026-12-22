use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::case::{
    CaseCriterion, CaseTicket, ExpectedStatus, GoldenCase, MAX_ID_LEN, is_safe_relative_path, language_of,
};

pub const MAX_CRITERIA_PER_LABEL: usize = 4;
pub const MAX_SOURCE_FILE_BYTES: usize = 100 * 1024;
pub const MAX_SECTION_BYTES: usize = 160 * 1024;
pub const MAX_CONTEXT_BYTES: usize = 60 * 1024;
const CONTINUED: &str = " (continued)";
const CASE_TICKET_KEY: &str = "EVAL-1";
const MAX_SLUG_LEN: usize = 36;

const SOURCE_EXTENSIONS: [&str; 16] =
    ["go", "py", "ts", "tsx", "js", "jsx", "mjs", "cjs", "java", "kt", "kts", "rs", "sql", "html", "vue", "svelte"];
const TEST_FILE_STEMS: [&str; 9] =
    ["test", "tests", "fake", "fakes", "mock", "mocks", "fixtures", "test_support", "conftest"];
const IGNORED_DIRS: [&str; 18] = [
    "node_modules",
    "vendor",
    "target",
    "dist",
    "build",
    "out",
    "venv",
    "__pycache__",
    "coverage",
    "test",
    "tests",
    "__tests__",
    "testdata",
    "fixtures",
    "e2e",
    "third_party",
    "generated",
    "gen",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeFile {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodeChanges {
    pub modified: BTreeSet<String>,
    pub deleted: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionDraft {
    pub id: String,
    pub title: String,
    pub files: Vec<String>,
    pub context: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionState {
    Pending,
    Built,
    NoCriteria,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    pub id: String,
    pub title: String,
    pub files: Vec<String>,
    #[serde(default)]
    pub context: Vec<String>,
    pub state: SectionState,
    /// Hash of the case folder as qgate wrote it; a different hash means a person edited the case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_hash: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalBase {
    pub repo_name: String,
    pub repo_path: String,
    pub commit: String,
    pub built_at: DateTime<Utc>,
    pub sections: Vec<Section>,
    #[serde(default)]
    pub unassigned: Vec<String>,
    /// Limit of the last build; a higher one gives the unassigned files another chance.
    #[serde(default)]
    pub max_sections: usize,
}

impl EvalBase {
    pub fn has_pending(&self) -> bool {
        self.sections.iter().any(|section| section.state == SectionState::Pending)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftCriterion {
    pub text: String,
    pub expect: ExpectedStatus,
    pub file: String,
    pub quote: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Judgment {
    Met,
    NotMet,
    Unclear,
}

impl Judgment {
    fn confirms(self, expect: ExpectedStatus) -> bool {
        matches!((self, expect), (Self::Met, ExpectedStatus::Met) | (Self::NotMet, ExpectedStatus::NotMet))
    }
}

pub fn is_base_source(path: &str) -> bool {
    let plain = path.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\'));
    let (dirs, name) = path.rsplit_once('/').unwrap_or(("", path));
    let ignored = dirs.split('/').any(|dir| dir.starts_with('.') || IGNORED_DIRS.contains(&dir));
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    plain && is_safe_relative_path(path) && !ignored && SOURCE_EXTENSIONS.contains(&extension) && !is_test_file(name)
}

fn is_test_file(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    TEST_FILE_STEMS.contains(&stem)
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || stem.starts_with("test_")
        || stem.ends_with("Test")
        || stem.ends_with("Tests")
        || name.contains(".test.")
        || name.contains(".spec.")
        || name.contains(".min.")
}

pub fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= MAX_SLUG_LEN {
            break;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() { "part".into() } else { trimmed.into() }
}

pub fn case_id(repo_name: &str, section_id: &str) -> String {
    let id = format!("{}-{section_id}", slug(repo_name));
    id.chars().take(MAX_ID_LEN).collect::<String>().trim_end_matches('-').to_string()
}

/// Drops deleted files and marks every section that reads a changed file as pending.
/// Returns the sections that are left and the ids of those that lost all their files.
pub fn apply_changes(sections: Vec<Section>, changes: &CodeChanges) -> (Vec<Section>, Vec<Section>) {
    let touched = |path: &String| changes.modified.contains(path) || changes.deleted.contains(path);
    let updated = sections.into_iter().map(|section| {
        let is_touched = section.files.iter().chain(&section.context).any(touched);
        let keep = |paths: Vec<String>| paths.into_iter().filter(|path| !changes.deleted.contains(path)).collect();
        Section {
            files: keep(section.files),
            context: keep(section.context),
            state: if is_touched { SectionState::Pending } else { section.state },
            ..section
        }
    });
    updated.partition(|section| !section.files.is_empty())
}

/// Adds the proposed sections, keeping only known files and each file in one section.
/// Returns the sections and the `to_place` files that no section took.
pub fn place_files(
    sections: Vec<Section>,
    drafts: Vec<SectionDraft>,
    to_place: &BTreeSet<String>,
    known: &BTreeSet<String>,
    max_sections: usize,
) -> (Vec<Section>, Vec<String>) {
    let mut left = to_place.clone();
    let mut sections = sections;
    for draft in drafts {
        let existing = sections.iter().position(|section| section.id == draft.id);
        if existing.is_none() && sections.len() >= max_sections {
            continue;
        }
        let files: Vec<String> = draft.files.into_iter().filter(|path| left.remove(path)).collect();
        if files.is_empty() {
            continue;
        }
        let current = match existing {
            Some(index) => sections.remove(index),
            None => Section {
                id: unique_id(&slug(&draft.id), &sections),
                title: draft.title.trim().to_string(),
                files: Vec::new(),
                context: Vec::new(),
                state: SectionState::Pending,
                case_hash: None,
            },
        };
        let files: Vec<String> = current.files.into_iter().chain(files).collect();
        let context: BTreeSet<String> = current
            .context
            .into_iter()
            .chain(draft.context)
            .filter(|path| known.contains(path) && !files.contains(path))
            .collect();
        let placed = Section { files, context: context.into_iter().collect(), state: SectionState::Pending, ..current };
        sections.insert(existing.unwrap_or(sections.len()), placed);
    }
    (sections, left.into_iter().collect())
}

fn unique_id(wanted: &str, sections: &[Section]) -> String {
    let taken = |id: &str| sections.iter().any(|section| section.id == id);
    if !taken(wanted) {
        return wanted.to_string();
    }
    (2..).map(|n| format!("{wanted}-{n}")).find(|id| !taken(id)).unwrap_or_else(|| wanted.to_string())
}

/// Splits off the files that do not fit in `budget` bytes, keeping the order.
pub fn split_at_budget(files: Vec<CodeFile>, budget: usize) -> (Vec<CodeFile>, Vec<CodeFile>) {
    let mut used = 0;
    files.into_iter().partition(|file| {
        let fits = used + file.content.len() <= budget;
        if fits {
            used += file.content.len();
        }
        fits
    })
}

/// A new part for the files of `section` that did not fit in it.
pub fn continued(section: &Section, files: Vec<String>, sections: &[Section]) -> Section {
    Section {
        id: unique_id(&section.id, sections),
        title: format!("{}{CONTINUED}", section.title.trim_end_matches(CONTINUED)),
        files,
        context: section.context.clone(),
        state: SectionState::Pending,
        case_hash: None,
    }
}

/// Keeps criteria whose quote really is in the code, without repeated texts and with a limit for each label.
pub fn grounded(criteria: Vec<DraftCriterion>, files: &[CodeFile]) -> Vec<DraftCriterion> {
    let mut seen = BTreeSet::new();
    let (mut met, mut not_met) = (0, 0);
    criteria
        .into_iter()
        .map(|criterion| DraftCriterion { text: squash(&criterion.text), ..criterion })
        .filter(|criterion| {
            let quote = squash(&criterion.quote);
            let quoted = files.iter().any(|file| file.path == criterion.file && squash(&file.content).contains(&quote));
            !criterion.text.is_empty() && !quote.is_empty() && quoted && seen.insert(criterion.text.clone())
        })
        .filter(|criterion| {
            let count = match criterion.expect {
                ExpectedStatus::Met => &mut met,
                ExpectedStatus::NotMet => &mut not_met,
            };
            *count += 1;
            *count <= MAX_CRITERIA_PER_LABEL
        })
        .collect()
}

fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Keeps the criteria that a second reader, who did not see the labels, judged the same way.
pub fn confirmed(criteria: Vec<DraftCriterion>, judgments: &[Judgment]) -> Vec<DraftCriterion> {
    criteria
        .into_iter()
        .zip(judgments)
        .filter(|(criterion, judgment)| judgment.confirms(criterion.expect))
        .map(|(criterion, _)| criterion)
        .collect()
}

pub fn section_case(repo_name: &str, commit: &str, section: &Section, criteria: Vec<DraftCriterion>) -> GoldenCase {
    GoldenCase {
        id: case_id(repo_name, &section.id),
        description: format!("Extracted from {repo_name} at commit {commit}: {}", section.title),
        language: language_of(&section.files),
        ticket: Some(CaseTicket {
            key: CASE_TICKET_KEY.into(),
            title: section.title.clone(),
            description: String::new(),
        }),
        rule: None,
        criteria: criteria.into_iter().map(|c| CaseCriterion { text: c.text, expect: Some(c.expect) }).collect(),
        expected: Vec::new(),
        forbidden: Vec::new(),
    }
}

/// A patch that adds the files, so that a review sees the whole section as the change.
pub fn patch_adding(files: &[CodeFile]) -> String {
    files.iter().filter(|file| !file.content.is_empty()).map(added_file).collect()
}

fn added_file(file: &CodeFile) -> String {
    let path = &file.path;
    let lines: Vec<&str> = file.content.split_inclusive('\n').collect();
    let body: String = lines.iter().map(|line| format!("+{line}")).collect();
    let ending = if file.content.ends_with('\n') { "" } else { "\n\\ No newline at end of file\n" };
    format!(
        "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n{body}{ending}",
        lines.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::case::validate_case;

    fn paths(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    fn set(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(ToString::to_string).collect()
    }

    fn section(id: &str, files: &[&str], context: &[&str]) -> Section {
        Section {
            id: id.into(),
            title: format!("About {id}"),
            files: paths(files),
            context: paths(context),
            state: SectionState::Built,
            case_hash: Some("h".into()),
        }
    }

    fn draft(id: &str, files: &[&str], context: &[&str]) -> SectionDraft {
        SectionDraft { id: id.into(), title: id.into(), files: paths(files), context: paths(context) }
    }

    fn criterion(text: &str, expect: ExpectedStatus, quote: &str) -> DraftCriterion {
        DraftCriterion { text: text.into(), expect, file: "a.go".into(), quote: quote.into() }
    }

    fn file(path: &str, content: &str) -> CodeFile {
        CodeFile { path: path.into(), content: content.into() }
    }

    #[test]
    fn only_product_source_files_are_read() {
        for yes in ["main.go", "internal/orders/api.go", "web/src/App.tsx", "db/001.sql", "src/lib.rs"] {
            assert!(is_base_source(yes), "{yes}");
        }
        for no in [
            ".env",
            "config/secrets.yaml",
            "README.md",
            "main_test.go",
            "src/api/tests.rs",
            "src/application/fakes.rs",
            "src/application/build_tests.rs",
            "src/application/test_support.rs",
            "test_views.py",
            "src/a.spec.ts",
            "OrderTest.java",
            "app.min.js",
            "node_modules/x/index.js",
            ".github/x.py",
            "tests/util.py",
            "../up.go",
            "with space.go",
            "quote\".go",
        ] {
            assert!(!is_base_source(no), "{no}");
        }
    }

    #[test]
    fn slugs_are_valid_case_ids() {
        assert_eq!(slug("Order History / API"), "order-history-api");
        assert_eq!(slug("Đơn hàng"), "n-h-ng");
        assert_eq!(slug("!!!"), "part");
        assert_eq!(case_id("Shop API", "login"), "shop-api-login");
        assert!(case_id(&"r".repeat(200), &"s".repeat(200)).len() <= MAX_ID_LEN);
    }

    #[test]
    fn a_change_marks_only_the_sections_that_read_the_file() {
        let sections = vec![
            section("login", &["login.go"], &["db.go"]),
            section("orders", &["orders.go"], &["db.go"]),
            section("health", &["health.go"], &[]),
        ];
        let changes = CodeChanges { modified: set(&["login.go"]), ..CodeChanges::default() };

        let (kept, removed) = apply_changes(sections.clone(), &changes);

        assert!(removed.is_empty());
        assert_eq!(
            kept.iter().map(|s| s.state).collect::<Vec<_>>(),
            [SectionState::Pending, SectionState::Built, SectionState::Built]
        );

        let shared = CodeChanges { modified: set(&["db.go"]), ..CodeChanges::default() };
        let pending = apply_changes(sections, &shared).0.iter().filter(|s| s.state == SectionState::Pending).count();
        assert_eq!(pending, 2);
    }

    #[test]
    fn a_section_without_files_left_is_removed() {
        let sections = vec![section("old", &["old.go"], &[]), section("two", &["a.go", "b.go"], &["old.go"])];
        let changes = CodeChanges { deleted: set(&["old.go", "b.go"]), ..CodeChanges::default() };

        let (kept, removed) = apply_changes(sections, &changes);

        assert_eq!(removed.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["old"]);
        assert_eq!((kept[0].files.clone(), kept[0].context.clone()), (paths(&["a.go"]), paths(&[])));
        assert_eq!(kept[0].state, SectionState::Pending);
    }

    #[test]
    fn placed_files_belong_to_one_section_and_must_exist() {
        let known = set(&["a.go", "b.go", "c.go", "d.go"]);
        let drafts = vec![
            draft("Login Flow", &["a.go", "ghost.go"], &["b.go", "ghost.go", "a.go"]),
            draft("login-flow", &["a.go", "b.go"], &[]),
        ];

        let (sections, left) = place_files(Vec::new(), drafts, &known, &known, 5);

        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].id, "login-flow");
        assert_eq!(sections[0].files, ["a.go", "b.go"]);
        assert!(sections[0].context.is_empty());
        assert_eq!(left, ["c.go", "d.go"]);
    }

    #[test]
    fn a_new_file_can_join_an_existing_section_which_is_then_rebuilt() {
        let sections = vec![section("login", &["login.go"], &[]), section("orders", &["orders.go"], &[])];
        let known = set(&["login.go", "orders.go", "logout.go"]);

        let (placed, left) =
            place_files(sections, vec![draft("login", &["logout.go"], &[])], &set(&["logout.go"]), &known, 2);

        assert!(left.is_empty());
        assert_eq!(placed[0].files, ["login.go", "logout.go"]);
        assert_eq!((placed[0].state, placed[1].state), (SectionState::Pending, SectionState::Built));
        assert_eq!(placed[0].case_hash.as_deref(), Some("h"));
    }

    #[test]
    fn sections_beyond_the_limit_leave_their_files_unassigned() {
        let known = set(&["a.go", "b.go"]);
        let drafts = vec![draft("a", &["a.go"], &[]), draft("b", &["b.go"], &[])];

        let (sections, left) = place_files(Vec::new(), drafts, &known, &known, 1);

        assert_eq!((sections.len(), left), (1, paths(&["b.go"])));
    }

    #[test]
    fn a_criterion_needs_a_quote_that_is_in_the_code() {
        let files = [file("a.go", "func Login() {\n\tcheck(user)\n}\n")];
        let criteria = vec![
            criterion("Login checks the user", ExpectedStatus::Met, "check(user)"),
            criterion("Login  checks the user", ExpectedStatus::Met, "check(user)"),
            criterion("Made up", ExpectedStatus::Met, "lockAccount(user)"),
            criterion("No quote", ExpectedStatus::NotMet, " "),
            DraftCriterion { file: "b.go".into(), ..criterion("Other file", ExpectedStatus::Met, "check(user)") },
        ];

        let kept = grounded(criteria, &files);

        assert_eq!(kept.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["Login checks the user"]);
    }

    #[test]
    fn one_label_cannot_crowd_out_the_other() {
        let files = [file("a.go", "x")];
        let many = (0..9).map(|n| criterion(&format!("met {n}"), ExpectedStatus::Met, "x"));
        let criteria = many.chain([criterion("gap", ExpectedStatus::NotMet, "x")]).collect();

        let kept = grounded(criteria, &files);

        assert_eq!(kept.len(), MAX_CRITERIA_PER_LABEL + 1);
        assert_eq!(kept.last().unwrap().text, "gap");
    }

    #[test]
    fn files_beyond_the_budget_move_to_a_continued_part() {
        let sized = |path: &str, size: usize| file(path, &"x".repeat(size));
        let (kept, rest) = split_at_budget(vec![sized("a", 6), sized("b", 6), sized("c", 4)], 10);
        let names = |files: &[CodeFile]| files.iter().map(|f| f.path.clone()).collect::<Vec<_>>();
        assert_eq!((names(&kept), names(&rest)), (paths(&["a", "c"]), paths(&["b"])));

        let login = section("login", &["a", "b"], &["db.go"]);
        let next = continued(&login, names(&rest), std::slice::from_ref(&login));
        let third = continued(&next, Vec::new(), &[login, next.clone()]);

        assert_eq!((next.id.as_str(), next.title.as_str()), ("login-2", "About login (continued)"));
        assert_eq!((next.state, next.case_hash.is_none()), (SectionState::Pending, true));
        assert_eq!(third.title, "About login (continued)");
    }

    #[test]
    fn only_labels_that_the_second_reader_confirms_are_kept() {
        let criteria = vec![
            criterion("a", ExpectedStatus::Met, "x"),
            criterion("b", ExpectedStatus::NotMet, "x"),
            criterion("c", ExpectedStatus::Met, "x"),
            criterion("d", ExpectedStatus::Met, "x"),
        ];

        let kept = confirmed(criteria, &[Judgment::Met, Judgment::NotMet, Judgment::Unclear]);

        assert_eq!(kept.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn a_section_becomes_a_valid_case() {
        let criteria = vec![criterion("Login checks the user", ExpectedStatus::Met, "x")];

        let case = section_case("Shop", "abc", &section("login", &["login.go"], &[]), criteria);

        validate_case(&case).unwrap();
        assert_eq!((case.id.as_str(), case.language.as_str()), ("shop-login", "go"));
        assert_eq!(case.criteria[0].expect, Some(ExpectedStatus::Met));
    }

    #[test]
    fn the_patch_adds_each_file_and_marks_a_missing_final_newline() {
        let patch = patch_adding(&[file("a.go", "one\ntwo\n"), file("empty.go", ""), file("b.go", "last")]);

        assert_eq!(
            patch,
            "diff --git a/a.go b/a.go\nnew file mode 100644\n--- /dev/null\n+++ b/a.go\n@@ -0,0 +1,2 @@\n+one\n+two\n\
             diff --git a/b.go b/b.go\nnew file mode 100644\n--- /dev/null\n+++ b/b.go\n@@ -0,0 +1,1 @@\n+last\n\
             \\ No newline at end of file\n"
        );
    }
}

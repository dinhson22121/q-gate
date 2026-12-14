use std::collections::HashSet;
use std::fmt::Write as _;

use crate::conventions::domain::evidence::{ChangedFile, NewLine};
use crate::review::domain::change_set::{ChangeStatus, DiffLine, FileChange};

pub const DIFF_CHAR_LIMIT: usize = 120_000;
pub const MAX_BATCHES: usize = 8;
const HUNK_MARKER: &str = "@@";

#[derive(Debug, Default)]
pub struct BatchPlan {
    pub batches: Vec<Vec<ChangedFile>>,
    pub unchecked: Vec<String>,
}

impl BatchPlan {
    pub fn paths(&self) -> Vec<&str> {
        let batched = self.batches.iter().flatten().map(|f| f.path.as_str());
        batched.chain(self.unchecked.iter().map(String::as_str)).collect()
    }

    fn place(&mut self, part: ChangedFile) -> bool {
        let fits = self.batches.last().is_some_and(|batch| {
            batch.iter().map(|f| f.diff.len()).sum::<usize>() + part.diff.len() <= DIFF_CHAR_LIMIT
        });
        if !fits {
            if self.batches.len() == MAX_BATCHES {
                return false;
            }
            self.batches.push(Vec::new());
        }
        if let Some(batch) = self.batches.last_mut() {
            batch.push(part);
        }
        true
    }
}

pub fn plan_batches(files: &[FileChange]) -> BatchPlan {
    let mut plan = BatchPlan::default();
    for file in files.iter().filter(|f| !f.is_binary && f.status != ChangeStatus::Deleted && f.has_content_change()) {
        let (parts, mut complete) = split_diff(&render_diff(file));
        let new_lines = new_lines(file);
        for diff in parts {
            complete &= plan.place(ChangedFile { path: file.path.clone(), diff, new_lines: new_lines.clone() });
        }
        if !complete {
            plan.unchecked.push(file.path.clone());
        }
    }
    plan
}

fn split_diff(diff: &str) -> (Vec<String>, bool) {
    let mut parts = Vec::new();
    let mut part = String::new();
    let mut hunk_header = "";
    let mut has_code = false;
    let mut complete = true;
    for line in diff.split_inclusive('\n') {
        let starts_hunk = line.starts_with(HUNK_MARKER);
        if starts_hunk {
            hunk_header = line;
        }
        if hunk_header.len() + line.len() > DIFF_CHAR_LIMIT {
            complete = false;
            continue;
        }
        if part.len() + line.len() > DIFF_CHAR_LIMIT {
            parts.push(std::mem::take(&mut part));
            has_code = false;
            if !starts_hunk {
                part.push_str(hunk_header);
            }
        }
        part.push_str(line);
        has_code |= !starts_hunk;
    }
    if has_code {
        parts.push(part);
    }
    (parts, complete)
}

fn added_numbers(file: &FileChange) -> HashSet<u32> {
    file.hunks
        .iter()
        .flat_map(|h| &h.lines)
        .filter_map(|l| match l {
            DiffLine::Added { new_line, .. } => Some(*new_line),
            _ => None,
        })
        .collect()
}

fn new_lines(file: &FileChange) -> Vec<NewLine> {
    let added = added_numbers(file);
    file.new_lines()
        .into_iter()
        .map(|(number, text)| NewLine { number, text: text.to_string(), added: added.contains(&number) })
        .collect()
}

fn render_diff(file: &FileChange) -> String {
    let mut out = String::new();
    for hunk in &file.hunks {
        let _ = writeln!(out, "{}", hunk.header);
        for line in &hunk.lines {
            let _ = match line {
                DiffLine::Added { new_line, text } => writeln!(out, "{new_line:>5} + {text}"),
                DiffLine::Context { new_line, text } => writeln!(out, "{new_line:>5}   {text}"),
                DiffLine::Removed { text } => writeln!(out, "      - {text}"),
            };
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::domain::change_set::fixtures::{added, context, file, removed};

    fn sized(path: &str, chars: usize) -> FileChange {
        file(path, 1, vec![added(1, &"x".repeat(chars))], None)
    }

    fn batch_paths(plan: &BatchPlan) -> Vec<Vec<&str>> {
        plan.batches.iter().map(|batch| batch.iter().map(|f| f.path.as_str()).collect()).collect()
    }

    #[test]
    fn renders_numbered_diff_and_marks_added_lines() {
        let change = file("a.rs", 1, vec![context(1, "fn a() {"), removed("old();"), added(2, "new();")], None);
        let plan = plan_batches(&[change]);
        let checked = &plan.batches[0][0];
        assert_eq!(checked.diff, "@@\n    1   fn a() {\n      - old();\n    2 + new();\n");
        assert_eq!(
            checked.new_lines,
            vec![
                NewLine { number: 1, text: "fn a() {".into(), added: false },
                NewLine { number: 2, text: "new();".into(), added: true }
            ]
        );
    }

    #[test]
    fn binary_and_deleted_files_are_left_out_and_small_changes_share_one_batch() {
        let mut binary = file("a.png", 1, vec![added(1, "x")], None);
        binary.is_binary = true;
        let mut deleted = file("b.rs", 1, vec![removed("x")], None);
        deleted.status = ChangeStatus::Deleted;
        let plan = plan_batches(&[binary, deleted, sized("c.rs", 10), sized("d.rs", 10)]);
        assert_eq!(batch_paths(&plan), [["c.rs", "d.rs"]]);
        assert!(plan.unchecked.is_empty());
    }

    #[test]
    fn a_change_over_the_limit_is_split_into_batches_without_losing_files() {
        let half = DIFF_CHAR_LIMIT / 2;
        let plan = plan_batches(&[sized("a.rs", half), sized("b.rs", half), sized("c.rs", 10)]);
        assert_eq!(batch_paths(&plan), [vec!["a.rs"], vec!["b.rs", "c.rs"]]);
        assert!(plan.unchecked.is_empty());
    }

    #[test]
    fn a_single_oversized_file_is_split_at_line_boundaries_and_every_part_names_its_hunk() {
        let line = "x".repeat(DIFF_CHAR_LIMIT / 4);
        let change = file("big.rs", 1, (1..=6).map(|n| added(n, &line)).collect(), None);
        let whole = render_diff(&change);

        let plan = plan_batches(&[change]);

        assert_eq!(batch_paths(&plan), [["big.rs"], ["big.rs"]]);
        let parts: Vec<&str> = plan.batches.iter().flatten().map(|f| f.diff.as_str()).collect();
        assert!(parts.iter().all(|p| p.len() <= DIFF_CHAR_LIMIT && p.ends_with('\n')));
        assert_eq!(format!("{}{}", parts[0], parts[1].strip_prefix("@@\n").unwrap()), whole);
        assert!(plan.unchecked.is_empty());
    }

    #[test]
    fn a_line_over_the_limit_leaves_the_file_unchecked_but_keeps_its_other_lines() {
        let huge = "x".repeat(DIFF_CHAR_LIMIT);
        let plan = plan_batches(&[file("min.js", 1, vec![added(1, &huge), added(2, "let y = 1;")], None)]);
        assert_eq!(plan.unchecked, ["min.js"]);
        assert_eq!(plan.batches[0][0].diff, "@@\n    2 + let y = 1;\n");
    }

    #[test]
    fn a_file_with_only_oversized_lines_takes_no_batch() {
        let plan = plan_batches(&[sized("min.js", DIFF_CHAR_LIMIT)]);
        assert!(plan.batches.is_empty());
        assert_eq!(plan.unchecked, ["min.js"]);
    }

    #[test]
    fn files_beyond_the_batch_cap_are_unchecked() {
        let names: Vec<String> = (0..MAX_BATCHES + 2).map(|i| format!("f{i}.rs")).collect();
        let files: Vec<FileChange> = names.iter().map(|n| sized(n, DIFF_CHAR_LIMIT - 100)).collect();
        let plan = plan_batches(&files);
        assert_eq!(plan.batches.len(), MAX_BATCHES);
        assert_eq!(plan.unchecked, names[MAX_BATCHES..]);
        assert_eq!(plan.paths(), names.iter().map(String::as_str).collect::<Vec<_>>());
    }
}

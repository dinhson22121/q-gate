use std::collections::BTreeSet;

use qgate_review::application::EvidenceRef;

use super::classify::{RawRun, RunClass};
use super::language::TestLanguage;

pub const MAX_LOGIC_VARIANTS: usize = 2;
const QUOTE_LINE_TOLERANCE: usize = 3;
const REACHED_MARKER: &str = "qgate-reached";
const COMMENT_PREFIXES: [&str; 6] = ["//", "/*", "*", "#", "\"\"\"", "'''"];
const CLOSING_CHARS: &[char] = &['}', ')', ']', ',', ';'];
const RUST_ITEM_PREFIXES: [&str; 6] = ["fn ", "pub", "async ", "const fn", "unsafe ", "extern "];
const JAVA_NON_METHOD_WORDS: [&str; 10] =
    ["if", "for", "while", "switch", "try", "else", "do", "catch", "synchronized", "return"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proof {
    Proven,
    NothingCited,
    NeverReached,
    ResultUnchecked,
    NotCheckable,
    Interrupted,
}

pub fn cited_line(text: &str, reference: &EvidenceRef) -> Option<usize> {
    let quote = reference.quote.trim();
    if quote.is_empty() {
        return None;
    }
    let wanted = reference.line as usize;
    text.lines()
        .enumerate()
        .filter(|(index, line)| (index + 1).abs_diff(wanted) <= QUOTE_LINE_TOLERANCE && line.contains(quote))
        .min_by_key(|(index, _)| (index + 1).abs_diff(wanted))
        .map(|(index, _)| index)
}

pub fn crash_variant(language: TestLanguage, text: &str, line: usize) -> Option<String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let cited = *lines.get(line)?;
    let content = cited.trim_end_matches(['\r', '\n']);
    if is_unprobeable(language, content) {
        return None;
    }
    let trimmed = content.trim();
    let ending = &cited[content.len()..];
    if !is_declaration(language, trimmed) {
        let newline = if ending.is_empty() { "\n" } else { ending };
        let inserted = format!("{}{}{newline}", indent_of(content), crash_statement(language));
        return Some(rebuild(&lines, line, 0, &inserted));
    }
    if !trimmed.ends_with(declaration_end(language)) || ending.is_empty() {
        return None;
    }
    let body_indent = lines[line + 1..].iter().find(|next| !next.trim().is_empty()).map(|next| indent_of(next))?;
    let inserted = format!("{body_indent}{}{ending}", crash_statement(language));
    Some(rebuild(&lines, line + 1, 0, &inserted))
}

pub fn logic_variants(language: TestLanguage, text: &str, line: usize) -> Vec<String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let Some(&cited) = lines.get(line) else {
        return Vec::new();
    };
    let content = cited.trim_end_matches(['\r', '\n']);
    let ending = &cited[content.len()..];
    let chars: Vec<char> = content.chars().collect();
    let literal = literal_mask(language, &chars);
    rule_sets(language)
        .into_iter()
        .filter_map(|swaps| first_swap(&chars, &literal, swaps))
        .take(MAX_LOGIC_VARIANTS)
        .map(|(start, end, replacement)| {
            let edited = format!("{}{replacement}{}", text_of(&chars[..start]), text_of(&chars[end..]));
            rebuild(&lines, line, 1, &format!("{edited}{ending}"))
        })
        .collect()
}

/// CPython reuses a cached .pyc while the source size and mtime second stay the same.
pub fn pad_to_unique_size(mut text: String, used: &mut BTreeSet<usize>) -> String {
    while used.contains(&text.len()) {
        text.push('\n');
    }
    used.insert(text.len());
    text
}

pub fn reached(class: RunClass, run: &RawRun) -> Option<bool> {
    if class == RunClass::FailedAssertion || run.output.contains(REACHED_MARKER) {
        Some(true)
    } else if class == RunClass::Passed {
        Some(false)
    } else {
        None
    }
}

pub fn noticed(class: RunClass) -> Option<bool> {
    match class {
        RunClass::FailedAssertion => Some(true),
        RunClass::Passed => Some(false),
        _ => None,
    }
}

pub fn was_interrupted(class: RunClass) -> bool {
    matches!(class, RunClass::TimedOut | RunClass::ToolchainMissing | RunClass::SetupFailed)
}

fn crash_statement(language: TestLanguage) -> &'static str {
    match language {
        TestLanguage::Go => r#"panic("qgate-" + "reached")"#,
        TestLanguage::Java => r#"if (true) throw new IllegalStateException("qgate-" + "reached");"#,
        TestLanguage::Python => r#"raise RuntimeError("qgate-" "reached")"#,
        TestLanguage::Rust => r#"if std::hint::black_box(true) { panic!("{}{}", "qgate-", "reached"); }"#,
    }
}

fn declaration_end(language: TestLanguage) -> char {
    match language {
        TestLanguage::Python => ':',
        _ => '{',
    }
}

fn is_unprobeable(language: TestLanguage, content: &str) -> bool {
    let trimmed = content.trim();
    let indented = content.starts_with([' ', '\t']);
    let python_module_level = language == TestLanguage::Python && !indented && !is_declaration(language, trimmed);
    trimmed.is_empty()
        || COMMENT_PREFIXES.iter().any(|prefix| trimmed.starts_with(*prefix))
        || trimmed.chars().all(|c| CLOSING_CHARS.contains(&c))
        || (language == TestLanguage::Python && trimmed.starts_with("class "))
        || python_module_level
}

fn is_declaration(language: TestLanguage, trimmed: &str) -> bool {
    match language {
        TestLanguage::Go => trimmed.starts_with("func "),
        TestLanguage::Python => trimmed.starts_with("def ") || trimmed.starts_with("async def "),
        TestLanguage::Rust => trimmed.contains("fn ") && RUST_ITEM_PREFIXES.iter().any(|p| trimmed.starts_with(*p)),
        TestLanguage::Java => is_java_method_header(trimmed),
    }
}

fn is_java_method_header(trimmed: &str) -> bool {
    let first_word: String = trimmed.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
    trimmed.ends_with('{')
        && trimmed.contains('(')
        && !JAVA_NON_METHOD_WORDS.contains(&first_word.as_str())
        && !trimmed.starts_with('}')
        && !trimmed.contains("->")
        && !trimmed.contains(" new ")
        && !trimmed.contains('=')
}

fn indent_of(content: &str) -> &str {
    &content[..content.len() - content.trim_start_matches([' ', '\t']).len()]
}

fn rebuild(lines: &[&str], at: usize, skip: usize, inserted: &str) -> String {
    format!("{}{inserted}{}", lines[..at].concat(), lines[at + skip..].concat())
}

fn text_of(chars: &[char]) -> String {
    chars.iter().collect()
}

struct Swap {
    from: &'static str,
    to: &'static str,
    fits: fn(Option<char>, Option<char>) -> bool,
}

const EQUALITY: &[Swap] =
    &[Swap { from: "==", to: "!=", fits: equals_operator }, Swap { from: "!=", to: "==", fits: not_equals_operator }];
const LESS_EQUAL: &[Swap] = &[Swap { from: "<=", to: ">", fits: less_equal_operator }];
const GREATER_EQUAL: &[Swap] = &[Swap { from: ">=", to: "<", fits: greater_equal_operator }];
const LESS_THAN: &[Swap] = &[Swap { from: " < ", to: " >= ", fits: anywhere }];
const GREATER_THAN: &[Swap] = &[Swap { from: " > ", to: " <= ", fits: anywhere }];
const BOOLEANS: &[Swap] =
    &[Swap { from: "true", to: "false", fits: whole_word }, Swap { from: "false", to: "true", fits: whole_word }];
const PYTHON_BOOLEANS: &[Swap] = &[
    Swap { from: "true", to: "false", fits: whole_word },
    Swap { from: "false", to: "true", fits: whole_word },
    Swap { from: "True", to: "False", fits: whole_word },
    Swap { from: "False", to: "True", fits: whole_word },
];
const ARITHMETIC: &[Swap] =
    &[Swap { from: " + ", to: " - ", fits: anywhere }, Swap { from: " - ", to: " + ", fits: anywhere }];

fn rule_sets(language: TestLanguage) -> [&'static [Swap]; 7] {
    let booleans = if language == TestLanguage::Python { PYTHON_BOOLEANS } else { BOOLEANS };
    [EQUALITY, LESS_EQUAL, GREATER_EQUAL, LESS_THAN, GREATER_THAN, booleans, ARITHMETIC]
}

fn anywhere(_: Option<char>, _: Option<char>) -> bool {
    true
}

fn whole_word(before: Option<char>, after: Option<char>) -> bool {
    !is_word_char(before) && !is_word_char(after)
}

fn is_word_char(c: Option<char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric() || c == '_')
}

fn equals_operator(before: Option<char>, after: Option<char>) -> bool {
    !matches!(before, Some('=' | '!' | '<' | '>')) && after != Some('=')
}

fn not_equals_operator(before: Option<char>, after: Option<char>) -> bool {
    before != Some('=') && after != Some('=')
}

fn less_equal_operator(before: Option<char>, after: Option<char>) -> bool {
    before != Some('<') && after != Some('>')
}

fn greater_equal_operator(before: Option<char>, _after: Option<char>) -> bool {
    before != Some('>')
}

fn first_swap(chars: &[char], literal: &[bool], swaps: &[Swap]) -> Option<(usize, usize, &'static str)> {
    swaps
        .iter()
        .filter_map(|swap| {
            let start = find_outside(chars, literal, swap)?;
            Some((start, start + swap.from.len(), swap.to))
        })
        .min_by_key(|(start, _, _)| *start)
}

fn find_outside(chars: &[char], literal: &[bool], swap: &Swap) -> Option<usize> {
    let needle: Vec<char> = swap.from.chars().collect();
    let last_start = chars.len().checked_sub(needle.len())?;
    (0..=last_start).find(|&start| {
        let end = start + needle.len();
        chars[start..end] == needle[..]
            && !literal[start..end].iter().any(|&inside| inside)
            && (swap.fits)(start.checked_sub(1).map(|i| chars[i]), chars.get(end).copied())
    })
}

fn literal_mask(language: TestLanguage, chars: &[char]) -> Vec<bool> {
    let mut mask = vec![false; chars.len()];
    let mut index = 0;
    while index < chars.len() {
        match literal_end(language, chars, index) {
            Some(end) => {
                mask[index..=end].fill(true);
                index = end + 1;
            }
            None => index += 1,
        }
    }
    mask
}

fn literal_end(language: TestLanguage, chars: &[char], start: usize) -> Option<usize> {
    match chars[start] {
        '"' => Some(closing_quote(chars, start, true)),
        '`' if language == TestLanguage::Go => Some(closing_quote(chars, start, false)),
        '\'' if language == TestLanguage::Rust => rust_char_literal_end(chars, start),
        '\'' => Some(closing_quote(chars, start, true)),
        _ => None,
    }
}

fn closing_quote(chars: &[char], start: usize, escapes: bool) -> usize {
    let delimiter = chars[start];
    let mut index = start + 1;
    while index < chars.len() {
        match chars[index] {
            '\\' if escapes => index += 2,
            c if c == delimiter => return index,
            _ => index += 1,
        }
    }
    chars.len() - 1
}

fn rust_char_literal_end(chars: &[char], start: usize) -> Option<usize> {
    match *chars.get(start + 1)? {
        '\\' => (start + 3..chars.len().min(start + 12)).find(|&i| chars[i] == '\''),
        '\'' => None,
        _ => (chars.get(start + 2) == Some(&'\'')).then_some(start + 2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(line: u32, quote: &str) -> EvidenceRef {
        EvidenceRef { file: "calc/calc.go".into(), line, quote: quote.into() }
    }

    #[test]
    fn cited_line_uses_the_quote_tolerance_and_prefers_the_nearest_earlier_line() {
        let text = "a\nreturn a - b\nb\nreturn a - b\nc\nd\nreturn a - b\n";
        assert_eq!(cited_line(text, &reference(4, "return a - b")), Some(3));
        assert_eq!(cited_line(text, &reference(1, "return a - b")), Some(1));
        assert_eq!(cited_line(text, &reference(3, "return a - b")), Some(1), "tie goes to the earlier line");
        assert_eq!(cited_line(text, &reference(11, "return a - b")), None, "beyond +-3 lines");
        assert_eq!(cited_line(text, &reference(4, "   ")), None);
    }

    #[test]
    fn go_crash_goes_before_a_statement_with_its_indentation() {
        let text = "package calc\n\nfunc Add(a, b int) int {\n\treturn a - b\n}\n";
        let edited = crash_variant(TestLanguage::Go, text, 3).unwrap();
        assert_eq!(
            edited,
            "package calc\n\nfunc Add(a, b int) int {\n\tpanic(\"qgate-\" + \"reached\")\n\treturn a - b\n}\n"
        );
    }

    #[test]
    fn go_declaration_crash_goes_after_the_line_with_the_body_indentation() {
        let text = "package calc\n\nfunc Add(a, b int) int {\n\treturn a - b\n}\n";
        let edited = crash_variant(TestLanguage::Go, text, 2).unwrap();
        assert_eq!(
            edited,
            "package calc\n\nfunc Add(a, b int) int {\n\tpanic(\"qgate-\" + \"reached\")\n\treturn a - b\n}\n"
        );
    }

    #[test]
    fn java_crash_statement_and_method_placement() {
        let text = "class Calc {\n    int add(int a, int b) {\n        return a - b;\n    }\n}\n";
        let before = crash_variant(TestLanguage::Java, text, 2).unwrap();
        assert!(before.contains("\n        if (true) throw new IllegalStateException(\"qgate-\" + \"reached\");\n"));
        let method = crash_variant(TestLanguage::Java, text, 1).unwrap();
        assert!(method.contains("    int add(int a, int b) {\n        if (true) throw"), "{method}");
    }

    #[test]
    fn java_keywords_and_lambdas_are_statements_not_declarations() {
        let text = "    if (a == b) {\n        y();\n    }\n";
        let edited = crash_variant(TestLanguage::Java, text, 0).unwrap();
        assert!(edited.starts_with(
            "    if (true) throw new IllegalStateException(\"qgate-\" + \"reached\");\n    if (a == b) {"
        ));
        let lambda = "    Runnable r = () -> {\n";
        let edited = crash_variant(TestLanguage::Java, lambda, 0).unwrap();
        assert!(edited.starts_with("    if (true) throw"), "{edited}");
    }

    #[test]
    fn python_crash_follows_indentation_and_declarations() {
        let text = "def add(a, b):\n    return a - b\n";
        let before = crash_variant(TestLanguage::Python, text, 1).unwrap();
        assert_eq!(before, "def add(a, b):\n    raise RuntimeError(\"qgate-\" \"reached\")\n    return a - b\n");
        let declaration = crash_variant(TestLanguage::Python, text, 0).unwrap();
        assert_eq!(declaration, "def add(a, b):\n    raise RuntimeError(\"qgate-\" \"reached\")\n    return a - b\n");
    }

    #[test]
    fn python_class_and_module_level_lines_are_not_probed() {
        let text = "import os\nclass Calc:\n    x = 1\n    def f(self):\n        pass\n";
        assert_eq!(crash_variant(TestLanguage::Python, text, 0), None, "module level runs at import");
        assert_eq!(crash_variant(TestLanguage::Python, text, 1), None, "class lines");
        assert!(crash_variant(TestLanguage::Python, text, 2).is_some());
    }

    #[test]
    fn rust_declaration_and_statement_placement() {
        let text = "pub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n";
        let body = crash_variant(TestLanguage::Rust, text, 1).unwrap();
        assert!(
            body.contains(
                "    if std::hint::black_box(true) { panic!(\"{}{}\", \"qgate-\", \"reached\"); }\n    a - b"
            )
        );
        let declaration = crash_variant(TestLanguage::Rust, text, 0).unwrap();
        assert!(declaration.starts_with("pub fn add(a: i32, b: i32) -> i32 {\n    if std::hint"));
    }

    #[test]
    fn lines_that_cannot_be_probed_return_none() {
        let go = "package calc\n\n// note\nfunc Add() {\n\treturn\n}\n";
        assert_eq!(crash_variant(TestLanguage::Go, go, 1), None, "blank");
        assert_eq!(crash_variant(TestLanguage::Go, go, 2), None, "comment");
        assert_eq!(crash_variant(TestLanguage::Go, go, 5), None, "closing brace");
        assert_eq!(crash_variant(TestLanguage::Go, go, 99), None, "past the end");
        let go_declaration_without_brace = "func Add() int\n\treturn 1\n";
        assert_eq!(crash_variant(TestLanguage::Go, go_declaration_without_brace, 0), None);
        let python_declaration_without_colon = "def add(a, b): return a\n    x = 1\n";
        assert_eq!(crash_variant(TestLanguage::Python, python_declaration_without_colon, 0), None);
        let rust_fn_without_brace = "fn add() -> i32\n{\n";
        assert_eq!(crash_variant(TestLanguage::Rust, rust_fn_without_brace, 0), None);
    }

    #[test]
    fn crash_keeps_crlf_endings() {
        let text = "func Add() int {\r\n\treturn 1\r\n}\r\n";
        let edited = crash_variant(TestLanguage::Go, text, 1).unwrap();
        assert_eq!(edited, "func Add() int {\r\n\tpanic(\"qgate-\" + \"reached\")\r\n\treturn 1\r\n}\r\n");
        let declaration = crash_variant(TestLanguage::Go, text, 0).unwrap();
        assert!(declaration.contains("{\r\n\tpanic(\"qgate-\" + \"reached\")\r\n\treturn 1"));
    }

    #[test]
    fn crash_on_a_last_line_without_newline_still_separates_lines() {
        let text = "func Add() int {\n\treturn 1";
        let edited = crash_variant(TestLanguage::Go, text, 1).unwrap();
        assert_eq!(edited, "func Add() int {\n\tpanic(\"qgate-\" + \"reached\")\n\treturn 1");
    }

    #[test]
    fn crash_statements_never_contain_the_joined_marker() {
        for language in TestLanguage::ALL {
            assert!(!crash_statement(language).contains(REACHED_MARKER), "{language}");
        }
    }

    #[test]
    fn logic_variants_invert_one_operator_per_rule_in_order() {
        let text = "if a == b && c <= d {\n";
        let variants = logic_variants(TestLanguage::Go, text, 0);
        assert_eq!(variants, ["if a != b && c <= d {\n", "if a == b && c > d {\n"]);
    }

    #[test]
    fn logic_variants_cover_comparison_and_arithmetic_rules() {
        assert_eq!(logic_variants(TestLanguage::Go, "x >= 1\n", 0), ["x < 1\n"]);
        assert_eq!(logic_variants(TestLanguage::Go, "x < 1\n", 0), ["x >= 1\n"]);
        assert_eq!(logic_variants(TestLanguage::Go, "x > 1\n", 0), ["x <= 1\n"]);
        assert_eq!(logic_variants(TestLanguage::Go, "return a - b\n", 0), ["return a + b\n"]);
        assert_eq!(logic_variants(TestLanguage::Go, "return a + b\n", 0), ["return a - b\n"]);
        assert_eq!(logic_variants(TestLanguage::Go, "x != 2\n", 0), ["x == 2\n"]);
    }

    #[test]
    fn logic_variants_flip_booleans_by_language() {
        assert_eq!(logic_variants(TestLanguage::Go, "ok := true\n", 0), ["ok := false\n"]);
        assert_eq!(logic_variants(TestLanguage::Python, "ok = True\n", 0), ["ok = False\n"]);
        assert!(logic_variants(TestLanguage::Go, "ok = True\n", 0).is_empty());
        assert!(logic_variants(TestLanguage::Go, "istrue := 1\n", 0).is_empty(), "whole words only");
    }

    #[test]
    fn logic_variants_leave_strings_generics_arrows_shifts_and_logic_operators_alone() {
        assert!(logic_variants(TestLanguage::Go, "msg := \"a == b\"\n", 0).is_empty());
        assert!(logic_variants(TestLanguage::Go, "s := `x > 1`\n", 0).is_empty());
        assert!(logic_variants(TestLanguage::Python, "s = 'x != 1'\n", 0).is_empty());
        assert!(logic_variants(TestLanguage::Rust, "let v: Vec<Vec<u8>> = x;\n", 0).is_empty());
        assert!(logic_variants(TestLanguage::Rust, "fn f<'a>(x: &'a str) -> &'a str {\n", 0).is_empty());
        assert!(logic_variants(TestLanguage::Rust, "let y = x << 2;\n", 0).is_empty());
        assert!(logic_variants(TestLanguage::Rust, "let y = x >> 2;\n", 0).is_empty());
        assert!(logic_variants(TestLanguage::Rust, "x <<= 1;\n", 0).is_empty());
        assert!(logic_variants(TestLanguage::Java, "if (a === b) {\n", 0).is_empty());
        assert!(logic_variants(TestLanguage::Java, "if (a !== b) {\n", 0).is_empty());
        assert!(logic_variants(TestLanguage::Go, "f := func() int { return 1 }\n", 0).is_empty());
        assert!(logic_variants(TestLanguage::Go, "x && y || z\n", 0).is_empty());
        assert!(logic_variants(TestLanguage::Go, "x = 2\n", 0).is_empty(), "number literals are not changed");
    }

    #[test]
    fn logic_variants_skip_string_content_but_mutate_code_after_it() {
        assert_eq!(logic_variants(TestLanguage::Go, "f(\"a\\\"b\", x == 1)\n", 0), ["f(\"a\\\"b\", x != 1)\n"]);
        assert_eq!(logic_variants(TestLanguage::Rust, "if c == '\"' && d > 1 {\n", 0).len(), 2);
    }

    #[test]
    fn logic_variants_out_of_range_is_empty() {
        assert!(logic_variants(TestLanguage::Go, "x == 1\n", 3).is_empty());
    }

    #[test]
    fn pad_appends_newlines_until_the_size_is_new() {
        let mut used = BTreeSet::from([5]);
        let padded = pad_to_unique_size("abcde".into(), &mut used);
        assert_eq!(padded, "abcde\n");
        assert!(used.contains(&6));
        let mut used = BTreeSet::from([5, 6]);
        assert_eq!(pad_to_unique_size("abcde".into(), &mut used), "abcde\n\n");
        assert!(used.contains(&7));
    }

    #[test]
    fn reached_and_noticed_tables() {
        let marker = RawRun { output: "panic: qgate-reached".into(), ..RawRun::default() };
        let plain = RawRun { output: "ok".into(), ..RawRun::default() };
        assert_eq!(reached(RunClass::NeedsRepair, &marker), Some(true));
        assert_eq!(reached(RunClass::FailedAssertion, &plain), Some(true));
        assert_eq!(reached(RunClass::Passed, &plain), Some(false));
        assert_eq!(reached(RunClass::Passed, &marker), Some(true));
        assert_eq!(reached(RunClass::NeedsRepair, &plain), None);
        assert_eq!(reached(RunClass::TimedOut, &plain), None);
        assert_eq!(noticed(RunClass::FailedAssertion), Some(true));
        assert_eq!(noticed(RunClass::Passed), Some(false));
        assert_eq!(noticed(RunClass::NeedsRepair), None);
        assert_eq!(noticed(RunClass::SetupFailed), None);
        for class in [RunClass::TimedOut, RunClass::ToolchainMissing, RunClass::SetupFailed] {
            assert!(was_interrupted(class), "{class:?}");
        }
        for class in [RunClass::Passed, RunClass::FailedAssertion, RunClass::NeedsRepair] {
            assert!(!was_interrupted(class), "{class:?}");
        }
    }
}

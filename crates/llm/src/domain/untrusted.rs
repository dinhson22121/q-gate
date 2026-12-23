const CLOSING: &str = "</";
const NEUTRAL_CLOSING: &str = "<\\/";

pub fn neutralize_closing_tags(text: &str, tags: &[&str]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(CLOSING) {
        let (before, closing) = rest.split_at(at);
        let after = &closing[CLOSING.len()..];
        out.push_str(before);
        out.push_str(if closes_any(after, tags) { NEUTRAL_CLOSING } else { CLOSING });
        rest = after;
    }
    out.push_str(rest);
    out
}

pub fn escape_tags(text: &str, tags: &[&str]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('<') {
        let after = &rest[at + 1..];
        out.push_str(&rest[..at]);
        out.push_str(if opens_or_closes(after, tags) { "&lt;" } else { "<" });
        rest = after;
    }
    out.push_str(rest);
    out
}

fn opens_or_closes(after: &str, tags: &[&str]) -> bool {
    let name = after.strip_prefix('/').unwrap_or(after);
    tags.iter().any(|tag| {
        name.get(..tag.len()).is_some_and(|found| found.eq_ignore_ascii_case(tag))
            && name[tag.len()..].chars().next().is_none_or(|c| c == '>' || c == '/' || c.is_whitespace())
    })
}

fn closes_any(after: &str, tags: &[&str]) -> bool {
    let name = after.trim_start();
    tags.iter().any(|tag| name.get(..tag.len()).is_some_and(|start| start.eq_ignore_ascii_case(tag)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_tags_are_neutralized_in_any_letter_case() {
        let cases = [
            ("a </change> b", "a <\\/change> b"),
            ("a </CHANGE> </Change", "a <\\/CHANGE> <\\/Change"),
            ("a </ change>", "a <\\/ change>"),
            ("İ </change>", "İ <\\/change>"),
        ];
        for (text, expected) in cases {
            assert_eq!(neutralize_closing_tags(text, &["change"]), expected);
        }
    }

    #[test]
    fn only_the_given_tags_are_escaped() {
        let cases = [
            ("a </file> b", "a &lt;/file> b"),
            ("<FILE path=\"x\">", "&lt;FILE path=\"x\">"),
            ("<files> <div> a < b", "<files> <div> a < b"),
            ("ends with <file", "ends with &lt;file"),
        ];
        for (text, expected) in cases {
            assert_eq!(escape_tags(text, &["file"]), expected);
        }
    }

    #[test]
    fn other_text_is_left_alone() {
        for text in ["<div></div>", "</", "</é", "a < / b", "<change>"] {
            assert_eq!(neutralize_closing_tags(text, &["change"]), text);
        }
    }
}

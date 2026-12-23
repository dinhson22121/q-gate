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
    fn other_text_is_left_alone() {
        for text in ["<div></div>", "</", "</é", "a < / b", "<change>"] {
            assert_eq!(neutralize_closing_tags(text, &["change"]), text);
        }
    }
}

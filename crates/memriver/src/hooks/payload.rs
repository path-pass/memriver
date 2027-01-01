//! The hook's payload: a JSON object read as the Python implementation's `json.loads`
//! reads it, as far as a Rust string allows.
//!
//! JavaScript's `JSON.stringify` writes a lone UTF-16 surrogate as an escape (`\ud83d`),
//! which a harness produces when it cuts text inside an emoji. Python reads such a string
//! and keeps the surrogate; `serde_json` refuses the whole document. So before parsing,
//! every escape of a surrogate that has no partner is replaced by `\ufffd` -- inside
//! strings only, and never after an escaped backslash (`\\ud83d` is a backslash and
//! text) -- and the top-level members whose string value held one are remembered: where
//! the Python implementation reads such a member, the hook answers as it does.

use std::collections::HashSet;

use serde_json::{Map, Value};

/// The payload's members, and the names of those whose string value held a lone
/// surrogate (replaced by U+FFFD).
#[derive(Debug, Default)]
pub struct Payload {
    members: Map<String, Value>,
    mended: HashSet<String>,
}

impl Payload {
    /// The payload as an object, or None: anything that is no JSON object names nothing.
    pub fn parse(text: &str) -> Option<Payload> {
        let (text, mended) = mend(text);
        match serde_json::from_str(&text) {
            Ok(Value::Object(members)) => Some(Payload { members, mended }),
            _ => None,
        }
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.members.get(name)
    }

    /// The member's text, None when it is no string.
    pub fn text(&self, name: &str) -> Option<&str> {
        self.get(name).and_then(Value::as_str)
    }

    /// Whether the member's string held a lone surrogate the Python implementation kept.
    pub fn mended(&self, name: &str) -> bool {
        self.mended.contains(name)
    }
}

fn hex(text: &[u8]) -> Option<u16> {
    let digits = std::str::from_utf8(text.get(..4)?).ok()?;
    match digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        true => u16::from_str_radix(digits, 16).ok(),
        false => None,
    }
}

/// The text with each unpaired surrogate escape inside a string replaced by `\ufffd`,
/// and the names of the top-level members whose string value held one. Anything that is
/// no JSON is left for the parser to refuse.
fn mend(text: &str) -> (String, HashSet<String>) {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut mended = HashSet::new();
    // where the scan stands: how deep, whether the next string of the top-level object
    // is a member's name, the name just read, and the current string
    let (mut depth, mut top_is_object, mut expect_name) = (0usize, false, false);
    let mut name: Option<String> = None;
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte != b'"' {
            match byte {
                b'{' | b'[' => {
                    depth += 1;
                    if depth == 1 {
                        top_is_object = byte == b'{';
                        expect_name = top_is_object;
                    }
                }
                b'}' | b']' => depth = depth.saturating_sub(1),
                b',' if depth == 1 && top_is_object => expect_name = true,
                _ => {}
            }
            // copied as it is: one whole character
            let width = text[at..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&text[at..at + width]);
            at += width;
            continue;
        }
        // a string: copied up to its closing quote, lone surrogate escapes replaced
        let start = out.len();
        out.push('"');
        at += 1;
        let mut held = false;
        while at < bytes.len() && bytes[at] != b'"' {
            if bytes[at] != b'\\' {
                let width = text[at..].chars().next().map_or(1, char::len_utf8);
                out.push_str(&text[at..at + width]);
                at += width;
                continue;
            }
            let escape = bytes.get(at + 1).copied();
            let unit = (escape == Some(b'u'))
                .then(|| hex(&bytes[at + 2..]))
                .flatten();
            match unit {
                Some(0xD800..=0xDBFF) => {
                    let follows = bytes.get(at + 6..at + 8) == Some(b"\\u");
                    let low = follows.then(|| hex(&bytes[at + 8..])).flatten();
                    if matches!(low, Some(0xDC00..=0xDFFF)) {
                        out.push_str(&text[at..at + 12]);
                        at += 12;
                    } else {
                        out.push_str("\\ufffd");
                        held = true;
                        at += 6;
                    }
                }
                Some(0xDC00..=0xDFFF) => {
                    out.push_str("\\ufffd");
                    held = true;
                    at += 6;
                }
                // any other escape, a backslash escaping a backslash included, as it is
                _ => {
                    let width = match escape {
                        Some(next) if next.is_ascii() => 2,
                        _ => 1,
                    };
                    out.push_str(&text[at..at + width]);
                    at += width;
                }
            }
        }
        if at < bytes.len() {
            out.push('"');
            at += 1;
        }
        if depth == 1 && top_is_object {
            let raw = &out[start..];
            if expect_name {
                name = serde_json::from_str::<String>(raw).ok();
                expect_name = false;
                // of a member named twice, the last counts, as in both parsers
                if let Some(member) = &name {
                    mended.remove(member);
                }
            } else if let Some(member) = name.as_ref().filter(|_| held) {
                mended.insert(member.clone());
            }
        }
    }
    (out, mended)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mended(text: &str) -> (String, Vec<String>) {
        let (text, names) = mend(text);
        let mut names: Vec<String> = names.into_iter().collect();
        names.sort();
        (text, names)
    }

    #[test]
    fn a_paired_surrogate_is_left_alone() {
        let text = r#"{"prompt": "tea \ud83c\udf75", "low": "\uDC00", "x": "\uD83C\uDF75"}"#;
        let (out, names) = mended(text);
        assert_eq!(out, text.replace(r"\uDC00", r"\ufffd"));
        assert_eq!(names, ["low"]);
        let payload = Payload::parse(text).unwrap();
        assert_eq!(payload.text("prompt"), Some("tea \u{1f375}"));
        assert_eq!(payload.text("x"), Some("\u{1f375}"));
    }

    #[test]
    fn a_lone_high_or_low_surrogate_is_replaced_and_its_member_named() {
        for (text, read) in [
            (r#"{"prompt": "hi \ud83d"}"#, "hi \u{fffd}"),
            (r#"{"prompt": "\ude00 hi"}"#, "\u{fffd} hi"),
            (r#"{"prompt": "\ud83d\ud83d\ude00"}"#, "\u{fffd}\u{1f600}"),
            (r#"{"prompt": "\ud83dx\ude00"}"#, "\u{fffd}x\u{fffd}"),
            (r#"{"prompt": "\ud83d\n"}"#, "\u{fffd}\n"),
            (r#"{"prompt": "\ud83d\u0041"}"#, "\u{fffd}A"),
            (r#"{"prompt": "end \ud83d"}"#, "end \u{fffd}"),
        ] {
            let payload = Payload::parse(text).unwrap();
            assert_eq!(payload.text("prompt"), Some(read), "{text}");
            assert!(payload.mended("prompt"), "{text}");
        }
    }

    #[test]
    fn an_escaped_backslash_before_u_is_text_and_outside_strings_nothing_changes() {
        let text = r#"{"prompt": "a \\ud83d b", "n": 1, "b": [true, null]}"#;
        let (out, names) = mended(text);
        assert_eq!((out.as_str(), names.len()), (text, 0));
        assert_eq!(
            Payload::parse(text).unwrap().text("prompt"),
            Some(r"a \ud83d b")
        );
        // three backslashes: an escaped one, then a real escape
        let text = r#"{"prompt": "a \\\ud83d"}"#;
        let payload = Payload::parse(text).unwrap();
        assert_eq!(payload.text("prompt"), Some("a \\\u{fffd}"));
        assert!(payload.mended("prompt"));
        // an escaped quote does not end the string
        let text = r#"{"prompt": "say \"\ud83d\" x", "s": "\ud83d"}"#;
        let (_, names) = mended(text);
        assert_eq!(names, ["prompt", "s"]);
    }

    #[test]
    fn in_a_name_or_a_member_memriver_does_not_read_or_deeper_it_names_nothing_it_reads() {
        let text = r#"{"ex\ud83dtra": "x", "session_id": "s", "deep": {"prompt": "\ud83d"}, "list": ["\ude00"], "prompt": "ok"}"#;
        let payload = Payload::parse(text).unwrap();
        assert!(payload.get("ex\u{fffd}tra").is_some());
        assert_eq!(payload.get("deep").unwrap()["prompt"], "\u{fffd}");
        assert_eq!(payload.text("prompt"), Some("ok"));
        for name in ["session_id", "prompt", "deep", "list", "ex\u{fffd}tra"] {
            assert!(!payload.mended(name), "{name}");
        }
        // a name spelled with escapes is the name it spells
        let payload = Payload::parse(r#"{"pro\u006dpt": "\ud83d"}"#).unwrap();
        assert!(payload.mended("prompt"));
    }

    #[test]
    fn of_a_member_named_twice_the_last_counts() {
        let payload = Payload::parse(r#"{"prompt": "\ud83d", "prompt": "ok"}"#).unwrap();
        assert_eq!(
            (payload.text("prompt"), payload.mended("prompt")),
            (Some("ok"), false)
        );
        let payload = Payload::parse(r#"{"prompt": "ok", "prompt": "\ud83d"}"#).unwrap();
        assert!(payload.mended("prompt"));
        // whatever the last one is, a string or not
        for last in ["null", "7", "{}", r#"{"cwd": "\ud83d"}"#, r#"["\ud83d"]"#] {
            let text = format!(r#"{{"cwd": "\ud83d", "cwd": {last}, "prompt": "\ud83d"}}"#);
            let payload = Payload::parse(&text).unwrap();
            assert!(!payload.mended("cwd"), "{last}");
            assert!(payload.mended("prompt"), "{last}");
        }
    }

    #[test]
    fn what_is_no_json_is_still_refused() {
        for text in [
            r#"{"prompt": "\ud8"}"#,
            r#"{"prompt": "\uzzzz"}"#,
            r#"{"prompt": "open"#,
            r#"{"prompt": "a\"#,
            "[\"\\ud83d\"]",
            "\"\\ud83d\"",
            "",
            "{\"\u{8336}\": \"\u{1f375}\\ud83d",
        ] {
            assert!(Payload::parse(text).is_none(), "{text}");
        }
        // an array or a string at the top is read but is no payload
        assert_eq!(mend("[\"\\ud83d\"]").0, "[\"\\ufffd\"]");
    }
}

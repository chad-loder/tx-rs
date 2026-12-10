//! Text forms of strings and JSON values, byte for byte.
//!
//! Error messages quote user input single-quoted and backslash-escaped, and
//! rows embed tool inputs as JSON with `, ` and `: ` separators. Agents and
//! scripts read both, so the exact bytes are part of tx's output contract.

use std::borrow::Cow;
use std::fmt::Write as _;

use serde_json::Value;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

/// `s` quoted as in error messages: single quotes unless the text holds a
/// `'` and no `"`, with the quote, backslash and non-printable characters
/// escaped (`\n`, `\x01`, `\U0001f600`).
#[must_use]
pub fn quote(s: &str) -> String {
    let mark = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(mark);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == mark => {
                out.push('\\');
                out.push(c);
            }
            c if printable(c) => out.push(c),
            c => {
                let n = u32::from(c);
                let _ = match n {
                    0..=0xff => write!(out, "\\x{n:02x}"),
                    0x100..=0xffff => write!(out, "\x5cu{n:04x}"),
                    _ => write!(out, "\\U{n:08x}"),
                };
            }
        }
    }
    out.push(mark);
    out
}

/// Whether `c` stays unescaped in [`quote`]: everything but the control,
/// format, surrogate, private-use, unassigned and separator categories, the
/// ASCII space excepted.
fn printable(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    !matches!(
        c.general_category(),
        GeneralCategory::Control
            | GeneralCategory::Format
            | GeneralCategory::Surrogate
            | GeneralCategory::PrivateUse
            | GeneralCategory::Unassigned
            | GeneralCategory::LineSeparator
            | GeneralCategory::ParagraphSeparator
            | GeneralCategory::SpaceSeparator
    )
}

/// `v` as one-line JSON: `", "` and `": "` separators, and every non-ASCII
/// character escaped.
#[must_use]
pub fn json_ascii(v: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, v, true, None, 0);
    out
}

/// `v` as one-line JSON: `", "` and `": "` separators, non-ASCII characters
/// kept.
#[must_use]
pub fn json(v: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, v, false, None, 0);
    out
}

/// `v` as plain text: a string as itself, anything else in literal form
/// (`None`, `True`, `{'k': 1}`), strings inside it as [`quote`] writes them.
#[must_use]
pub fn text(v: &Value) -> Cow<'_, str> {
    match v {
        Value::String(s) => Cow::Borrowed(s),
        other => {
            let mut out = String::new();
            write_literal(&mut out, other);
            Cow::Owned(out)
        }
    }
}

fn write_literal(out: &mut String, v: &Value) {
    match v {
        Value::Null => out.push_str("None"),
        Value::Bool(b) => out.push_str(if *b { "True" } else { "False" }),
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() => out.push_str(&float(f)),
            _ => {
                let _ = write!(out, "{n}");
            }
        },
        Value::String(s) => out.push_str(&quote(s)),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_literal(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (k, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&quote(k));
                out.push_str(": ");
                write_literal(out, item);
            }
            out.push('}');
        }
    }
}

/// `v` as JSON indented by two spaces, one member per line, non-ASCII
/// characters kept.
#[must_use]
pub fn json_indented(v: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, v, false, Some(2), 0);
    out
}

fn write_value(out: &mut String, v: &Value, ascii: bool, indent: Option<usize>, depth: usize) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() => out.push_str(&float(f)),
            _ => {
                let _ = write!(out, "{n}");
            }
        },
        Value::String(s) => write_str(out, s, ascii),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                separate(out, i, indent, depth + 1);
                write_value(out, item, ascii, indent, depth + 1);
            }
            close(out, indent, depth);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (k, item)) in map.iter().enumerate() {
                separate(out, i, indent, depth + 1);
                write_str(out, k, ascii);
                out.push_str(": ");
                write_value(out, item, ascii, indent, depth + 1);
            }
            close(out, indent, depth);
            out.push('}');
        }
    }
}

/// What goes before member `i`: `", "` inline, or `","`, a newline and the
/// indent when indenting.
fn separate(out: &mut String, i: usize, indent: Option<usize>, depth: usize) {
    match indent {
        None if i > 0 => out.push_str(", "),
        None => {}
        Some(n) => {
            if i > 0 {
                out.push(',');
            }
            out.push('\n');
            out.extend(std::iter::repeat_n(' ', n * depth));
        }
    }
}

fn close(out: &mut String, indent: Option<usize>, depth: usize) {
    if let Some(n) = indent {
        out.push('\n');
        out.extend(std::iter::repeat_n(' ', n * depth));
    }
}

fn write_str(out: &mut String, s: &str, ascii: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if c < ' ' => {
                let _ = write!(out, "\x5cu{:04x}", u32::from(c));
            }
            // ASCII mode escapes everything outside ' '..='~', DEL included.
            c if ascii && !(' '..='~').contains(&c) => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    let _ = write!(out, "\x5cu{unit:04x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `f` as the shortest text that reads back as `f`, always with a `.` or an
/// exponent, in exponent form below 1e-4 and from 1e16 (`1e-05`, `1e+16`),
/// and `Infinity`/`NaN` for the non-finite values.
#[must_use]
pub fn float(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    // `{:e}` is the shortest round-trip digits in exponent form: `1.5e-5`.
    let sci = format!("{f:e}");
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if (-4..16).contains(&exp) {
        let plain = format!("{f}");
        return if plain.contains('.') {
            plain
        } else {
            plain + ".0"
        };
    }
    let sign = if exp < 0 { '-' } else { '+' };
    format!("{mantissa}e{sign}{:02}", exp.unsigned_abs())
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    #[rstest]
    #[case::plain("abc", "'abc'")]
    #[case::single_quote("it's", "\"it's\"")]
    #[case::both_quotes("it's \"x\"", "'it\\'s \"x\"'")]
    #[case::backslash(r"\(", r"'\\('")]
    #[case::newline_tab("a\nb\tc", r"'a\nb\tc'")]
    #[case::control("\u{1}\u{7f}", r"'\x01\x7f'")]
    #[case::non_ascii_printable("café ✓", "'café ✓'")]
    #[case::nbsp("a\u{a0}b", r"'a\xa0b'")]
    #[case::zero_width("a\u{200b}b", "'a\x5cu200bb'")]
    fn quote_escapes(#[case] s: &str, #[case] want: &str) {
        assert_eq!(quote(s), want);
    }

    #[rstest]
    #[case::object(json!({"command": "ls -la", "n": 2}), r#"{"command": "ls -la", "n": 2}"#)]
    #[case::nested(json!({"a": [1, true, null], "b": {}}), r#"{"a": [1, true, null], "b": {}}"#)]
    #[case::ascii_escapes(json!({"s": "é\u{1F600}\n\u{1}"}), "{\"s\": \"\x5cu00e9\x5cud83d\x5cude00\x5cn\x5cu0001\"}")]
    #[case::float(json!({"x": 1.5, "y": 1e16, "z": 0.0001, "w": 1e-5}), r#"{"x": 1.5, "y": 1e+16, "z": 0.0001, "w": 1e-05}"#)]
    #[case::whole_float(json!(3.0), "3.0")]
    #[case::delete(json!("\u{7f}"), "\"\x5cu007f\"")]
    fn json_ascii_writes(#[case] v: Value, #[case] want: &str) {
        assert_eq!(json_ascii(&v), want);
    }

    #[test]
    fn json_keeps_non_ascii() {
        assert_eq!(json(&json!({"a": ["é", 1]})), r#"{"a": ["é", 1]}"#);
    }

    #[rstest]
    #[case::string(json!("it's"), "it's")]
    #[case::null(json!(null), "None")]
    #[case::bool(json!(true), "True")]
    #[case::float(json!(1e16), "1e+16")]
    #[case::nested(json!({"k": ["v", null, false, 2]}), "{'k': ['v', None, False, 2]}")]
    #[case::int(json!(3), "3")]
    #[case::nested_quote(json!([1, "x", true, null, {"k": "it's"}]), r#"[1, 'x', True, None, {'k': "it's"}]"#)]
    fn text_writes(#[case] v: Value, #[case] want: &str) {
        assert_eq!(text(&v), want);
    }

    #[test]
    fn json_indented_writes() {
        let v = json!({"type": "x", "list": [1, {"é": []}], "empty": {}});
        let want = "{\n  \"type\": \"x\",\n  \"list\": [\n    1,\n    {\n      \"é\": []\n    }\n  ],\n  \"empty\": {}\n}";
        assert_eq!(json_indented(&v), want);
    }
}

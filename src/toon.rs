//! TOON tables: `{name: rows}` encoded byte for byte.
//!
//! `--toon` prints one tabular array: a `name[N]{field,…}:` header, then a
//! row of comma-separated cells per record. The quoting rules are tx's own,
//! not the TOON spec's: a numeric-looking string or a
//! leading `-` stays bare, `[ ] { } : |` force quotes, and only `\ " \n \t \r`
//! are escaped inside quotes, so other control characters pass through raw.

use std::fmt::Write as _;

use serde_json::{Map, Value};

use crate::encode;
use crate::record::is_space;

/// Encodes `rows` as the TOON for `{name: rows}`.
///
/// The fields are the first row's keys in order; every row is expected to
/// have the same keys with scalar values. A missing key, a nested array or
/// a nested object encodes as `null`. No rows give `name: []`, and rows with
/// no keys give the list form, a `- {}` line per row.
#[must_use]
pub fn table(name: &str, rows: &[Map<String, Value>]) -> String {
    let Some(first) = rows.first() else {
        return format!("{name}: []");
    };
    let n = rows.len();
    if first.is_empty() {
        let mut out = format!("{name}[{n}]:");
        for _ in rows {
            out.push_str("\n  - {}");
        }
        return out;
    }
    let fields: Vec<&str> = first.keys().map(String::as_str).collect();
    let mut out = format!("{name}[{n}]{{{}}}:", fields.join(","));
    for row in rows {
        out.push_str("\n  ");
        for (i, field) in fields.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            cell(&mut out, row.get(*field));
        }
    }
    out
}

fn cell(out: &mut String, v: Option<&Value>) {
    match v {
        Some(Value::Bool(b)) => out.push_str(if *b { "true" } else { "false" }),
        Some(Value::Number(n)) => match n.as_f64().filter(|_| n.is_f64()) {
            Some(f) => out.push_str(&format_float(f)),
            None => {
                let _ = write!(out, "{n}");
            }
        },
        Some(Value::String(s)) if needs_quoting(s) => quote(out, s),
        Some(Value::String(s)) => out.push_str(s),
        _ => out.push_str("null"),
    }
}

fn needs_quoting(s: &str) -> bool {
    s.is_empty()
        || s.starts_with(is_space)
        || s.ends_with(is_space)
        || matches!(s.to_lowercase().as_str(), "true" | "false" | "null")
        || s.contains([',', ':', '\n', '"', '\t', '|', '\\', '[', ']', '{', '}'])
}

fn quote(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str(r"\n"),
            '\t' => out.push_str(r"\t"),
            '\r' => out.push_str(r"\r"),
            _ => out.push(c),
        }
    }
    out.push('"');
}

/// `f` as [`encode::float`] writes it without a trailing `.0`, and fixed
/// point for exponents between 1e-100 and 1e100. NaN and infinities are
/// `null`.
fn format_float(f: f64) -> String {
    if !f.is_finite() {
        return "null".into();
    }
    if f == 0.0 {
        return "0".into();
    }
    let short = encode::float(f);
    if !short.contains('e') {
        return if short.contains('.') {
            trim_fraction(&short)
        } else {
            short
        };
    }
    let abs = f.abs();
    if !(1e-100..1e100).contains(&abs) {
        return short;
    }
    let fixed = if abs >= 1.0 {
        format!("{f:.10}")
    } else {
        format!("{f:.15}")
    };
    trim_fraction(&fixed)
}

fn trim_fraction(s: &str) -> String {
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::{Value, json};

    use super::*;

    #[rstest]
    #[case::str_empty("records", json!([{"v": ""}]), "records[1]{v}:\n  \"\"")]
    #[case::str_space("records", json!([{"v": " "}]), "records[1]{v}:\n  \" \"")]
    #[case::str_inner_space("records", json!([{"v": "a b c"}]), "records[1]{v}:\n  a b c")]
    #[case::str_leading_space("records", json!([{"v": " lead"}]), "records[1]{v}:\n  \" lead\"")]
    #[case::str_trailing_space("records", json!([{"v": "trail "}]), "records[1]{v}:\n  \"trail \"")]
    #[case::str_leading_tab("records", json!([{"v": "\tx"}]), "records[1]{v}:\n  \"\x5ctx\"")]
    #[case::str_trailing_newline("records", json!([{"v": "x\n"}]), "records[1]{v}:\n  \"x\x5cn\"")]
    #[case::str_comma("records", json!([{"v": "a,b"}]), "records[1]{v}:\n  \"a,b\"")]
    #[case::str_colon("records", json!([{"v": "a:b"}]), "records[1]{v}:\n  \"a:b\"")]
    #[case::str_key_value("records", json!([{"v": "key: value"}]), "records[1]{v}:\n  \"key: value\"")]
    #[case::str_pipe("records", json!([{"v": "a|b"}]), "records[1]{v}:\n  \"a|b\"")]
    #[case::str_brackets("records", json!([{"v": "[x]"}]), "records[1]{v}:\n  \"[x]\"")]
    #[case::str_close_bracket("records", json!([{"v": "]"}]), "records[1]{v}:\n  \"]\"")]
    #[case::str_braces("records", json!([{"v": "{x}"}]), "records[1]{v}:\n  \"{x}\"")]
    #[case::str_close_brace("records", json!([{"v": "}"}]), "records[1]{v}:\n  \"}\"")]
    #[case::str_double_quotes("records", json!([{"v": "say \"hi\""}]), "records[1]{v}:\n  \"say \x5c\"hi\x5c\"\"")]
    #[case::str_single_quotes("records", json!([{"v": "'single'"}]), "records[1]{v}:\n  'single'")]
    #[case::str_backslash("records", json!([{"v": "C:\x5cpath"}]), "records[1]{v}:\n  \"C:\x5c\x5cpath\"")]
    #[case::str_backslash_u("records", json!([{"v": "\x5cu00e9"}]), "records[1]{v}:\n  \"\x5c\x5cu00e9\"")]
    #[case::str_true("records", json!([{"v": "true"}]), "records[1]{v}:\n  \"true\"")]
    #[case::str_true_upper("records", json!([{"v": "TRUE"}]), "records[1]{v}:\n  \"TRUE\"")]
    #[case::str_false_title("records", json!([{"v": "False"}]), "records[1]{v}:\n  \"False\"")]
    #[case::str_null("records", json!([{"v": "null"}]), "records[1]{v}:\n  \"null\"")]
    #[case::str_null_title("records", json!([{"v": "Null"}]), "records[1]{v}:\n  \"Null\"")]
    #[case::str_int_text("records", json!([{"v": "123"}]), "records[1]{v}:\n  123")]
    #[case::str_negative_int_text("records", json!([{"v": "-5"}]), "records[1]{v}:\n  -5")]
    #[case::str_float_text("records", json!([{"v": "1.5"}]), "records[1]{v}:\n  1.5")]
    #[case::str_exponent_text("records", json!([{"v": "1e5"}]), "records[1]{v}:\n  1e5")]
    #[case::str_nan_text("records", json!([{"v": "nan"}]), "records[1]{v}:\n  nan")]
    #[case::str_inf_text("records", json!([{"v": "inf"}]), "records[1]{v}:\n  inf")]
    #[case::str_hex_text("records", json!([{"v": "0x10"}]), "records[1]{v}:\n  0x10")]
    #[case::str_number_prefix("records", json!([{"v": "123abc"}]), "records[1]{v}:\n  123abc")]
    #[case::str_dash("records", json!([{"v": "-"}]), "records[1]{v}:\n  -")]
    #[case::str_dash_item("records", json!([{"v": "- item"}]), "records[1]{v}:\n  - item")]
    #[case::str_dash_word("records", json!([{"v": "-x"}]), "records[1]{v}:\n  -x")]
    #[case::str_hash("records", json!([{"v": "#comment"}]), "records[1]{v}:\n  #comment")]
    #[case::str_equals_list("records", json!([{"v": "a=b,c=d"}]), "records[1]{v}:\n  \"a=b,c=d\"")]
    #[case::str_tool_call("records", json!([{"v": "Bash(ls -la)"}]), "records[1]{v}:\n  Bash(ls -la)")]
    #[case::str_inner_newline("records", json!([{"v": "a\nb"}]), "records[1]{v}:\n  \"a\x5cnb\"")]
    #[case::str_inner_tab("records", json!([{"v": "a\tb"}]), "records[1]{v}:\n  \"a\x5ctb\"")]
    #[case::str_inner_cr("records", json!([{"v": "a\rb"}]), "records[1]{v}:\n  a\rb")]
    #[case::str_lone_cr("records", json!([{"v": "\r"}]), "records[1]{v}:\n  \"\x5cr\"")]
    #[case::str_control("records", json!([{"v": "\x01ctl"}]), "records[1]{v}:\n  \x01ctl")]
    #[case::str_file_separator_lead("records", json!([{"v": "\x1cfs"}]), "records[1]{v}:\n  \"\x1cfs\"")]
    #[case::str_unit_separator_trail("records", json!([{"v": "x\x1f"}]), "records[1]{v}:\n  \"x\x1f\"")]
    #[case::str_next_line_lead("records", json!([{"v": "\u{85}x"}]), "records[1]{v}:\n  \"\u{85}x\"")]
    #[case::str_nbsp_lead("records", json!([{"v": "\u{a0}x"}]), "records[1]{v}:\n  \"\u{a0}x\"")]
    #[case::str_ideographic_space_trail("records", json!([{"v": "x\u{3000}"}]), "records[1]{v}:\n  \"x\u{3000}\"")]
    #[case::str_zero_width_lead("records", json!([{"v": "\u{200b}x"}]), "records[1]{v}:\n  \u{200b}x")]
    #[case::str_line_separator_inner("records", json!([{"v": "x\u{2028}y"}]), "records[1]{v}:\n  x\u{2028}y")]
    #[case::str_accented("records", json!([{"v": "café"}]), "records[1]{v}:\n  café")]
    #[case::str_cjk("records", json!([{"v": "日本語"}]), "records[1]{v}:\n  日本語")]
    #[case::str_emoji("records", json!([{"v": "😀"}]), "records[1]{v}:\n  😀")]
    #[case::str_dotted_i("records", json!([{"v": "İ"}]), "records[1]{v}:\n  İ")]
    #[case::scalar_zero("records", json!([{"v": 0}]), "records[1]{v}:\n  0")]
    #[case::scalar_negative("records", json!([{"v": -1}]), "records[1]{v}:\n  -1")]
    #[case::scalar_i64_max("records", json!([{"v": 9_223_372_036_854_775_807_i64}]), "records[1]{v}:\n  9223372036854775807")]
    #[case::scalar_u64_max("records", json!([{"v": 18_446_744_073_709_551_615_u64}]), "records[1]{v}:\n  18446744073709551615")]
    #[case::scalar_float("records", json!([{"v": 1.5}]), "records[1]{v}:\n  1.5")]
    #[case::scalar_whole_float("records", json!([{"v": 3.0}]), "records[1]{v}:\n  3")]
    #[case::scalar_small_float("records", json!([{"v": 1e-05}]), "records[1]{v}:\n  0.00001")]
    #[case::scalar_big_float("records", json!([{"v": 1e+20}]), "records[1]{v}:\n  100000000000000000000")]
    #[case::scalar_huge_float("records", json!([{"v": 1e+100}]), "records[1]{v}:\n  1e+100")]
    #[case::scalar_neg_zero("records", json!([{"v": -0.0}]), "records[1]{v}:\n  0")]
    #[case::scalar_sum_float("records", json!([{"v": 0.300_000_000_000_000_04}]), "records[1]{v}:\n  0.30000000000000004")]
    #[case::scalar_bool_true("records", json!([{"v": true}]), "records[1]{v}:\n  true")]
    #[case::scalar_bool_false("records", json!([{"v": false}]), "records[1]{v}:\n  false")]
    #[case::scalar_none("records", json!([{"v": null}]), "records[1]{v}:\n  null")]
    #[case::empty_rows("records", json!([]), "records: []")]
    #[case::keyless_rows("records", json!([{}, {}]), "records[2]:\n  - {}\n  - {}")]
    #[case::transcript_rows("records", json!([{"transcript": "abc123", "line": 12, "kind": "said", "text": "fix: done, see [1]"}, {"transcript": "abc123", "line": -3, "kind": "ran", "text": null}, {"transcript": "def456", "line": 0, "kind": "heard", "text": "plain words"}]), "records[3]{transcript,line,kind,text}:\n  abc123,12,said,\"fix: done, see [1]\"\n  abc123,-3,ran,null\n  def456,0,heard,plain words")]
    #[case::tool_stats("tools", json!([{"tool": "Bash", "calls": 40, "errors": 2, "transcripts": "a=1,b=2"}, {"tool": "Read", "calls": 7, "errors": 0, "transcripts": ""}]), "tools[2]{tool,calls,errors,transcripts}:\n  Bash,40,2,\"a=1,b=2\"\n  Read,7,0,\"\"")]
    #[case::one_column_many_rows("rows", json!([{"n": 0}, {"n": 1}, {"n": 2}]), "rows[3]{n}:\n  0\n  1\n  2")]
    fn table_encodes(#[case] name: &str, #[case] rows: Value, #[case] want: &str) {
        let rows: Vec<Map<String, Value>> = rows
            .as_array()
            .expect("rows are an array")
            .iter()
            .map(|r| r.as_object().expect("a row is an object").clone())
            .collect();
        assert_eq!(table(name, &rows), want);
    }
}

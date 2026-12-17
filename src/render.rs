//! Rows and how each output format prints them.
//!
//! A row is one hit: the transcript, the line, the time and a subcommand's
//! own fields. Plain output groups rows by transcript and names it once, so a
//! citation stays readable as `<transcript>:<line>`. TSV, JSON and TOON print
//! one self-contained record per row.

use std::io::{self, Write};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::cli::args::Format;
use crate::toon;

/// Runs of Unicode whitespace.
static WS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+").unwrap_or_else(|e| unreachable!("constant pattern: {e}")));

/// `s` with every run of whitespace one space, trimmed: safe for a column.
#[must_use]
pub fn field(s: &str) -> String {
    WS.replace_all(s, " ").trim().to_owned()
}

/// `text` collapsed as [`field`] does, then cut to `width` characters, so
/// indentation in the matched text spends none of the width.
#[must_use]
pub fn cut(text: &str, width: usize) -> String {
    let flat = field(text);
    match flat.char_indices().nth(width) {
        Some((at, _)) => flat[..at].to_owned(),
        None => flat,
    }
}

/// The fields of one subcommand's rows, and how a row reads in columns.
///
/// The first three fields are always transcript, line and time; the last
/// holds arbitrary text.
#[derive(Debug)]
pub struct Schema {
    /// Field names, in order.
    pub fields: &'static [&'static str],
    /// Fields that print as integers in JSON and TOON.
    pub ints: &'static [&'static str],
    plain: fn(&Row) -> String,
}

/// `heard`, `said`, `records`: transcript, line, time, role, text.
pub static TEXT: Schema = Schema {
    fields: &["transcript", "line", "time", "role", "text"],
    ints: &["line"],
    plain: plain_text,
};

/// `ran`, `called`: tool calls, where `tool` is the exact name the role
/// lowercases.
pub static TOOLCALL: Schema = Schema {
    fields: &["transcript", "line", "time", "role", "tool", "text"],
    ints: &["line"],
    plain: plain_tool,
};

/// `span`: the tool-call fields, shown as text rows.
pub static SPAN: Schema = Schema {
    fields: &["transcript", "line", "time", "role", "tool", "text"],
    ints: &["line"],
    plain: plain_text,
};

/// `reads`.
pub static READS: Schema = Schema {
    fields: &[
        "transcript",
        "line",
        "time",
        "tool",
        "via",
        "start",
        "end",
        "repeat",
        "path",
    ],
    ints: &["line", "start", "end", "repeat"],
    plain: plain_read,
};

/// `errors`.
pub static ERRORS: Schema = Schema {
    fields: &[
        "transcript",
        "line",
        "time",
        "tool",
        "exit",
        "result_line",
        "error",
        "input",
    ],
    ints: &["line", "exit", "result_line"],
    plain: plain_error,
};

/// `denied`.
pub static DENIED: Schema = Schema {
    fields: &[
        "transcript",
        "line",
        "time",
        "tool",
        "by",
        "hook",
        "reason",
        "input",
    ],
    ints: &["line"],
    plain: plain_denied,
};

/// The schema of a subcommand's rows.
#[must_use]
pub fn schema(sub: &str) -> &'static Schema {
    match sub {
        "ran" | "called" => &TOOLCALL,
        "span" => &SPAN,
        "reads" => &READS,
        "errors" => &ERRORS,
        "denied" => &DENIED,
        _ => &TEXT,
    }
}

impl Schema {
    /// A row of time, role, tool and text, `tool` dropped where the schema
    /// has no such field.
    #[must_use]
    pub fn row(
        &self,
        transcript: &str,
        line: u64,
        time: String,
        role: String,
        tool: String,
        text: String,
    ) -> Row {
        let mut rest = vec![time, role];
        if self.fields.contains(&"tool") {
            rest.push(tool);
        }
        rest.push(text);
        Row::new(transcript, line, rest)
    }
}

/// One hit: values in its schema's field order, `line` parsed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Row {
    /// The transcript's shown name.
    pub transcript: String,
    /// The record's line in its transcript, from 1.
    pub line: u64,
    /// The fields after `line`. Every one but the last is flattened by
    /// [`field`].
    pub rest: Vec<String>,
}

impl Row {
    /// A row from its transcript, line and the fields after them; all but
    /// the last are flattened.
    #[must_use]
    pub fn new(transcript: &str, line: u64, mut rest: Vec<String>) -> Self {
        let n = rest.len();
        for v in rest.iter_mut().take(n.saturating_sub(1)) {
            *v = field(v);
        }
        Self {
            transcript: field(transcript),
            line,
            rest,
        }
    }

    /// The `i`th field after `line`, or "".
    #[must_use]
    pub fn get(&self, i: usize) -> &str {
        self.rest.get(i).map_or("", String::as_str)
    }

    /// The last field.
    #[must_use]
    pub fn last(&self) -> &str {
        self.rest.last().map_or("", String::as_str)
    }

    /// The row as one TSV line.
    #[must_use]
    pub fn tsv(&self) -> String {
        let mut out = format!("{}\t{}", self.transcript, self.line);
        for v in &self.rest {
            out.push('\t');
            out.push_str(v);
        }
        out
    }
}

/// One line of results: a row, or a line printed as it is, such as the `--`
/// between context groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// A hit.
    Row(Row),
    /// Text printed only in plain output.
    Raw(String),
}

impl Line {
    fn row(&self) -> Option<&Row> {
        match self {
            Self::Row(r) => Some(r),
            Self::Raw(_) => None,
        }
    }
}

fn plain_text(r: &Row) -> String {
    format!("{:<6} {}  {:<5} {}", r.line, r.get(0), r.get(1), r.last())
}

fn plain_tool(r: &Row) -> String {
    let tool = r.get(2);
    let shown = if tool.is_empty() { r.get(1) } else { tool };
    format!("{:<6} {}  {:<5} {}", r.line, r.get(0), shown, r.get(3))
}

fn plain_read(r: &Row) -> String {
    let (start, end) = (r.get(3), r.get(4));
    let range = if start.is_empty() && end.is_empty() {
        "all".to_owned()
    } else if let Some(n) = start.strip_prefix('-') {
        format!("last {n}")
    } else {
        format!("{start}-{end}")
    };
    let repeat = r.get(5);
    let rep = if repeat == "0" {
        String::new()
    } else {
        format!("  (repeat {repeat})")
    };
    format!(
        "{:<6} {}  {:<8} {:<10} {}{rep}",
        r.line,
        r.get(0),
        r.get(2),
        range,
        r.get(6)
    )
}

fn plain_error(r: &Row) -> String {
    let exit = r.get(2);
    let code = if exit.is_empty() {
        String::new()
    } else {
        format!("exit {exit}  ")
    };
    format!(
        "{:<6} {}  {:<5} {}\n         ! {code}{}",
        r.line,
        r.get(0),
        r.get(1),
        r.get(5),
        r.get(4)
    )
}

fn plain_denied(r: &Row) -> String {
    format!(
        "{:<6} {}  {:<5} {}\n         ! {}  {}",
        r.line,
        r.get(0),
        r.get(1),
        r.get(5),
        r.get(2),
        r.get(4)
    )
}

/// How rows print: the format and the subcommand's schema.
#[derive(Debug, Clone, Copy)]
pub struct Output {
    /// The output format.
    pub format: Format,
    /// The rows' fields.
    pub schema: &'static Schema,
}

impl Output {
    /// A row as a JSON object: integer fields as integers, an empty one as
    /// null.
    #[must_use]
    pub fn record(&self, r: &Row) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("transcript".into(), Value::String(r.transcript.clone()));
        m.insert("line".into(), Value::from(r.line));
        for (name, v) in self.schema.fields[2..].iter().zip(&r.rest) {
            let value = if self.schema.ints.contains(name) {
                int_or_null(v)
            } else {
                Value::String(v.clone())
            };
            m.insert((*name).into(), value);
        }
        m
    }

    /// Group by transcript, name it once, then fixed columns; or one record
    /// per row in a machine format.
    ///
    /// # Errors
    ///
    /// A failed write.
    pub fn present(&self, lines: &[Line], out: &mut dyn Write) -> io::Result<()> {
        match self.format {
            Format::Tsv => {
                for r in lines.iter().filter_map(Line::row) {
                    writeln!(out, "{}", r.tsv())?;
                }
            }
            Format::Json => {
                for r in lines.iter().filter_map(Line::row) {
                    let rec = unwrap_tool(self.record(r));
                    writeln!(out, "{}", Value::Object(rec))?;
                }
            }
            Format::Toon => {
                // TOON's table wants one scalar per cell, so a tool call stays
                // the rendered string here; JSON is where it becomes an object.
                let recs: Vec<_> = lines
                    .iter()
                    .filter_map(Line::row)
                    .map(|r| self.record(r))
                    .collect();
                if !recs.is_empty() {
                    writeln!(out, "{}", toon::table("records", &recs))?;
                }
            }
            Format::Plain => {
                let mut current: Option<&str> = None;
                for line in lines {
                    match line {
                        Line::Raw(s) => writeln!(out, "{s}")?,
                        Line::Row(r) => {
                            if current != Some(r.transcript.as_str()) {
                                if current.is_some() {
                                    writeln!(out)?;
                                }
                                writeln!(out, "# {}", r.transcript)?;
                                current = Some(&r.transcript);
                            }
                            writeln!(out, "{}", (self.schema.plain)(r))?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Print at most `limit` lines, then the count held back and the flags
    /// that narrow or lift the cap. Machine output is never cut.
    ///
    /// # Errors
    ///
    /// A failed write.
    pub fn emit(
        &self,
        lines: &[Line],
        limit: i64,
        refine: &str,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> io::Result<()> {
        let cap = usize::try_from(limit).unwrap_or(0);
        if cap == 0 || lines.len() <= cap || self.format != Format::Plain {
            self.present(lines, out)?;
            if self.format != Format::Plain && cap > 0 && lines.len() > cap {
                writeln!(
                    err,
                    "tx: {} rows (cap {cap} not applied to machine output)",
                    lines.len()
                )?;
            }
            return Ok(());
        }
        // Cut from the middle: rows are in transcript order, so a tail cut
        // would drop the last records and read as a complete answer.
        let head = cap.div_ceil(2);
        let tail = cap - head;
        let omitted = lines.len() - cap;
        let mut kept: Vec<Line> = lines[..head].to_vec();
        kept.extend_from_slice(&lines[lines.len() - tail..]);
        let mut buf = Vec::new();
        self.present(&kept, &mut buf)?;
        let text = String::from_utf8_lossy(&buf);
        // The marker sits at the cut, after the last head row printed.
        let shown_head = lines[..head].iter().filter(|l| l.row().is_some()).count();
        let mut body: Vec<String> = Vec::new();
        let mut seen = 0;
        for part in text.split('\n') {
            body.push(part.to_owned());
            if part.starts_with(|c: char| c.is_ascii_digit()) {
                seen += 1;
                if seen == shown_head {
                    body.push(format!("... {omitted} lines omitted ..."));
                }
            }
        }
        writeln!(out, "{}", body.join("\n").trim_end())?;

        // Which transcripts the rest are in is the most useful way to
        // narrow, so name them with counts rather than only a total.
        let per = most_common(lines.iter().filter_map(Line::row).map(|r| {
            let name = r.transcript.strip_suffix(".jsonl").unwrap_or(&r.transcript);
            name.chars().take(8).collect::<String>()
        }));
        let mut spread = String::new();
        if per.len() > 1 {
            let top: Vec<String> = per
                .iter()
                .take(NAMED)
                .map(|(n, c)| format!("{n} ({c})"))
                .collect();
            let more = if per.len() > NAMED {
                format!(" +{} more", per.len() - NAMED)
            } else {
                String::new()
            };
            spread = format!(
                "  across {} transcripts: {}{more}",
                per.len(),
                top.join(", ")
            );
        }
        writeln!(
            out,
            "... {omitted} of {} lines omitted from the middle.{spread}",
            lines.len()
        )?;
        writeln!(out, "    narrow: {refine}   all: -n 0")
    }
}

/// Transcripts the elision footer names.
const NAMED: usize = 4;

/// Counts of each item, most common first, ties in first-seen order.
fn most_common(items: impl Iterator<Item = String>) -> Vec<(String, usize)> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    let mut at: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for item in items {
        if let Some(&i) = at.get(&item) {
            counts[i].1 += 1;
        } else {
            at.insert(item.clone(), counts.len());
            counts.push((item, 1));
        }
    }
    counts.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
    counts
}

/// A field's text as an integer, or null when it is not one.
fn int_or_null(v: &str) -> Value {
    let digits = v.trim_start_matches('-');
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        let sign = if v.starts_with('-') { "-" } else { "" };
        if let Ok(n) = format!("{sign}{digits}").parse::<i64>() {
            return Value::from(n);
        }
    }
    Value::Null
}

/// A rendered tool call: `[Name] {json}`.
static TOOL_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)\A\[([A-Za-z_][\w.-]*)\]\s+(\{.*\})\z")
        .unwrap_or_else(|e| unreachable!("constant pattern: {e}"))
});

/// A tool call's JSON text replaced by `tool` and a nested `input`, so a
/// consumer decodes once.
///
/// The text is either rendered, `[Name] {json}`, or the bare input of a row
/// that names its `tool`. A result whose text is a JSON object is not a call.
#[must_use]
pub fn unwrap_tool(rec: Map<String, Value>) -> Map<String, Value> {
    let text = rec.get("text").and_then(Value::as_str).unwrap_or("");
    let (key, name, raw) = if let Some(m) = TOOL_TEXT.captures(text) {
        if &m[1] == "tool_result" {
            return rec;
        }
        ("text", m[1].to_owned(), m[2].to_owned())
    } else {
        let key = if rec.contains_key("input") {
            "input"
        } else {
            "text"
        };
        let name = match rec.get("tool") {
            Some(Value::String(s)) => s.clone(),
            _ => String::new(),
        };
        let raw = rec
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        (key, name, raw)
    };
    if name.is_empty() || !raw.starts_with('{') {
        return rec;
    }
    let Ok(Value::Object(args)) = serde_json::from_str::<Value>(&raw) else {
        return rec;
    };
    let mut out: Map<String, Value> = rec.into_iter().filter(|(k, _)| k != key).collect();
    out.insert("tool".into(), Value::String(name));
    out.insert("input".into(), Value::Object(args));
    out
}

/// Drop the second copy of a message the transcript records twice.
///
/// A message typed mid-turn is written when queued and again when
/// delivered, a few records apart, with identical text; the earlier line
/// wins. Bounded by `window` lines, so a phrase repeated later still shows
/// twice. Only `user` rows echo; a repeated tool call is a second call.
#[must_use]
pub fn dedupe_echo(lines: Vec<Line>, window: u64) -> Vec<Line> {
    let mut seen: std::collections::HashMap<(String, String), u64> =
        std::collections::HashMap::new();
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        if let Line::Row(r) = &line
            && r.get(1) == "user"
        {
            let key = (r.transcript.clone(), r.last().to_owned());
            if seen.get(&key).is_some_and(|&prev| r.line - prev <= window) {
                continue;
            }
            seen.insert(key, r.line);
        }
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn row(t: &str, n: u64, role: &str, text: &str) -> Line {
        Line::Row(Row::new(
            t,
            n,
            vec!["2026-10-01".into(), role.into(), text.into()],
        ))
    }

    fn plain(lines: &[Line], limit: i64) -> String {
        let o = Output {
            format: Format::Plain,
            schema: &TEXT,
        };
        let mut out = Vec::new();
        o.emit(lines, limit, "-s <id>", &mut out, &mut io::sink())
            .unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn cut_collapses_whitespace_then_truncates() {
        assert_eq!(cut("  a \n\t b  c ", 4), "a b ");
        assert_eq!(cut("héllo", 2), "hé");
    }

    #[test]
    fn plain_groups_by_transcript() {
        let lines = [
            row("a.jsonl", 3, "user", "hi"),
            row("b.jsonl", 12, "asst", "yo"),
        ];
        assert_eq!(
            plain(&lines, 0),
            "# a.jsonl\n3      2026-10-01  user  hi\n\n# b.jsonl\n12     2026-10-01  asst  yo\n"
        );
    }

    #[test]
    fn plain_elides_the_middle_and_names_transcripts() {
        let lines: Vec<Line> = (1..=5)
            .map(|n| row("abcdefghij.jsonl", n, "user", "x"))
            .collect();
        let text = plain(&lines, 2);
        assert_eq!(
            text,
            "# abcdefghij.jsonl\n1      2026-10-01  user  x\n... 3 lines omitted ...\n\
             5      2026-10-01  user  x\n\
             ... 3 of 5 lines omitted from the middle.\n    narrow: -s <id>   all: -n 0\n"
        );
    }

    #[test]
    fn a_denied_call_shows_who_refused_it_beneath() {
        let r = Row::new(
            "a.jsonl",
            7,
            vec![
                "2026-10-01".into(),
                "Bash".into(),
                "classifier".into(),
                String::new(),
                "[Git Destructive]".into(),
                "git push -f".into(),
            ],
        );
        assert_eq!(
            plain_denied(&r),
            "7      2026-10-01  Bash  git push -f\n         ! classifier  [Git Destructive]"
        );
        let rec = Output {
            format: Format::Json,
            schema: &DENIED,
        }
        .record(&r);
        assert_eq!(rec["by"], json!("classifier"));
        assert_eq!(rec["reason"], json!("[Git Destructive]"));
    }

    #[test]
    fn json_nests_a_rendered_tool_call() {
        let rec = json!({"transcript": "a", "line": 1, "text": "[Bash] {\"command\": \"ls\"}"});
        let Value::Object(m) = rec else {
            unreachable!()
        };
        let out = Value::Object(unwrap_tool(m)).to_string();
        assert_eq!(
            out,
            r#"{"transcript":"a","line":1,"tool":"Bash","input":{"command":"ls"}}"#
        );
    }

    #[test]
    fn dedupe_drops_a_near_echo_only() {
        let lines = vec![
            row("a", 10, "user", "same"),
            row("a", 15, "user", "same"),
            row("a", 100, "user", "same"),
        ];
        let kept: Vec<u64> = dedupe_echo(lines, 60)
            .iter()
            .filter_map(|l| l.row().map(|r| r.line))
            .collect();
        assert_eq!(kept, [10, 100]);
    }

    #[test]
    fn ints_are_typed_and_empty_is_null() {
        assert_eq!(int_or_null("-3"), json!(-3));
        assert_eq!(int_or_null(""), Value::Null);
        assert_eq!(int_or_null("x1"), Value::Null);
    }
}

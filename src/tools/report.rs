//! `stats`, `reads`, `errors` and `denied`: scanned transcripts as rows and
//! tables.

use std::collections::HashMap;
use std::io::{self, Write};

use jiff::tz::TimeZone;
use serde_json::{Map, Value};

use super::denied::refusal;
use super::{Call, Transcript, by_file, by_tool, by_transcript, error_line};
use crate::cli::args::Format;
use crate::clock;
use crate::encode;
use crate::error::{Error, Result};
use crate::paths::{self, Env};
use crate::pattern::Patterns;
use crate::reads::path_filter;
use crate::render::{self, Line, Output, Row, cut, field};
use crate::shell;
use crate::toon;
use crate::verbs::values;

/// How one tooling subcommand prints its results.
#[derive(Debug)]
pub struct Report<'a, E: Env> {
    /// Home, working directory and the password database, for paths.
    pub env: &'a E,
    /// The output format.
    pub format: Format,
    /// The zone plain output shows times in.
    pub local: &'a TimeZone,
    /// Characters of time shown in rows.
    pub tslen: usize,
    /// `-W` as given; the last column of a `stats` table gives way to it.
    pub width: i64,
    /// Characters of text kept per row field.
    pub cut: usize,
    /// `-n`: rows shown before eliding, 0 for all.
    pub limit: i64,
    /// Shown names by path.
    pub labels: &'a HashMap<String, String>,
}

fn write_err(e: io::Error) -> Error {
    Error::Io {
        path: "<stdout>".into(),
        source: e,
    }
}

/// Columns of `stats` in plain output: (heading, key). Machine formats carry
/// every key.
fn plain_columns(by: &str) -> &'static [(&'static str, &'static str)] {
    match by {
        "tool" => &[
            ("TOOL", "tool"),
            ("CALLS", "calls"),
            ("ERR", "errors"),
            ("TRANSCRIPTS", "transcripts"),
        ],
        "file" => &[
            ("READS", "reads"),
            ("REPEATS", "repeats"),
            ("TRANSCRIPTS", "transcripts"),
            ("PATH", "path"),
        ],
        _ => &[
            ("TRANSCRIPT", "transcript"),
            ("TIME", "duration_s"),
            ("CALLS", "calls"),
            ("ERR", "errors"),
            ("IN", "input_tokens"),
            ("OUT", "output_tokens"),
            ("CACHE_RD", "cache_read_tokens"),
            ("CACHE_WR", "cache_creation_tokens"),
            ("FILES", "files_read"),
            ("TOOLS", "tools"),
        ],
    }
}

/// Seconds as `1h02m03s`, `2m03s` or `3s`; `-` for none.
fn duration(v: Option<&Value>) -> String {
    let Some(secs) = v.and_then(Value::as_i64) else {
        return "-".into();
    };
    let (h, rest) = (secs.div_euclid(3600), secs.rem_euclid(3600));
    let (m, s) = (rest / 60, rest % 60);
    if h != 0 {
        format!("{h}h{m:02}m{s:02}s")
    } else if m != 0 {
        format!("{m}m{s:02}s")
    } else {
        format!("{s}s")
    }
}

/// A scalar as [`encode::text`] writes it; a mapping as `k=v` pairs joined by
/// `sep`.
fn cell(v: &Value, sep: &str) -> String {
    match v {
        Value::Object(m) => m
            .iter()
            .map(|(k, v)| format!("{k}={}", encode::text(v)))
            .collect::<Vec<_>>()
            .join(sep),
        other => encode::text(other).into_owned(),
    }
}

/// A value for TSV and TOON: a mapping becomes `k=v,k=v`.
fn flat(v: &Value) -> Value {
    match v {
        Value::Object(_) => Value::String(cell(v, ",")),
        other => other.clone(),
    }
}

impl<E: Env> Report<'_, E> {
    fn machine(&self) -> bool {
        self.format != Format::Plain
    }

    fn label<'s>(&'s self, path: &'s str) -> &'s str {
        self.labels.get(path).map_or(path, String::as_str)
    }

    fn time(&self, ts: &str) -> String {
        clock::show(ts, self.tslen, self.machine(), self.local)
    }

    fn emit(
        &self,
        schema: &'static render::Schema,
        lines: &[Line],
        refine: &str,
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<u8> {
        let o = Output {
            format: self.format,
            schema,
        };
        o.emit(lines, self.limit, refine, out, err)
            .map_err(write_err)?;
        Ok(u8::from(lines.is_empty()))
    }

    /// Per-transcript totals, or the same calls grouped by tool or by
    /// `file`, as a table; 1 when there is no record to total.
    ///
    /// # Errors
    ///
    /// A failed write.
    pub fn stats(&self, mut ts: Vec<Transcript>, by: &str, out: &mut dyn Write) -> Result<u8> {
        for t in &mut ts {
            t.parse_reads(self.env);
        }
        let recs = match by {
            "tool" => by_tool(&ts),
            "file" => by_file(&ts),
            _ => {
                let mut recs = Vec::new();
                for t in ts.iter().filter(|t| t.records > 0) {
                    let mut r = by_transcript(t, self.label(&t.path), &t.path);
                    for key in ["first", "last"] {
                        if let Some(Value::String(s)) = r.get(key) {
                            let shown = clock::show(s, 19, self.machine(), self.local);
                            r.insert(key.into(), Value::String(shown));
                        }
                    }
                    recs.push(r);
                }
                recs
            }
        };
        self.table(&recs, plain_columns(by), out)
            .map_err(write_err)?;
        Ok(u8::from(recs.is_empty()))
    }

    /// Records without a transcript line in a machine format, one per line;
    /// false in plain output, which [`Self::table`] lays out.
    fn machine_table(&self, recs: &[Map<String, Value>], out: &mut dyn Write) -> io::Result<bool> {
        match self.format {
            Format::Json => {
                for r in recs {
                    writeln!(out, "{}", Value::Object(r.clone()))?;
                }
            }
            Format::Toon => {
                if !recs.is_empty() {
                    let flat: Vec<Map<String, Value>> = recs
                        .iter()
                        .map(|r| r.iter().map(|(k, v)| (k.clone(), flat(v))).collect())
                        .collect();
                    writeln!(out, "{}", toon::table("records", &flat))?;
                }
            }
            Format::Tsv => {
                for r in recs {
                    let cells: Vec<String> = r
                        .values()
                        .map(|v| match v {
                            Value::Null => String::new(),
                            v => field(&cell(v, ",")),
                        })
                        .collect();
                    writeln!(out, "{}", cells.join("\t"))?;
                }
            }
            Format::Plain => return Ok(false),
        }
        Ok(true)
    }

    /// Records without a transcript line: aligned columns under a heading,
    /// or one record per line in a machine format.
    fn table(
        &self,
        recs: &[Map<String, Value>],
        cols: &[(&str, &str)],
        out: &mut dyn Write,
    ) -> io::Result<()> {
        if self.machine_table(recs, out)? {
            return Ok(());
        }
        let cap = usize::try_from(self.limit).unwrap_or(0);
        let shown = if cap > 0 && cap < recs.len() {
            &recs[..cap]
        } else {
            recs
        };
        let cells: Vec<Vec<String>> = shown
            .iter()
            .map(|r| {
                cols.iter()
                    .map(|&(_, k)| match r.get(k) {
                        _ if k == "duration_s" => duration(r.get(k)),
                        None | Some(Value::Null) => "-".into(),
                        Some(v) => cell(v, " "),
                    })
                    .collect()
            })
            .collect();
        let heads: Vec<String> = cols.iter().map(|&(h, _)| h.to_owned()).collect();
        let len = |s: &str| s.chars().count();
        let widths: Vec<usize> = (0..cols.len())
            .map(|i| {
                cells
                    .iter()
                    .map(|c| len(&c[i]))
                    .fold(len(&heads[i]), usize::max)
            })
            .collect();
        let numeric: Vec<bool> = (0..cols.len())
            .map(|i| {
                cells.iter().all(|c| {
                    c[i] == "-" || (!c[i].is_empty() && c[i].bytes().all(|b| b.is_ascii_digit()))
                })
            })
            .collect();
        for row in std::iter::once(&heads).chain(&cells) {
            let Some((last, rest)) = row.split_last() else {
                continue;
            };
            let mut head = String::new();
            for (i, v) in rest.iter().enumerate() {
                if i > 0 {
                    head.push_str("  ");
                }
                let pad = widths[i].saturating_sub(len(v));
                if numeric[i] {
                    head.extend(std::iter::repeat_n(' ', pad));
                    head.push_str(v);
                } else {
                    head.push_str(v);
                    head.extend(std::iter::repeat_n(' ', pad));
                }
            }
            head.push_str("  ");
            // The last column alone gives way to -W, and never below 20 characters.
            let room = self
                .width
                .saturating_sub(i64::try_from(len(&head)).unwrap_or(i64::MAX))
                .max(20);
            let room = usize::try_from(room).unwrap_or(usize::MAX);
            let tail: String = last.chars().take(room).collect();
            writeln!(out, "{head}{tail}")?;
        }
        if shown.len() < recs.len() {
            writeln!(
                out,
                "... {} more rows.    all: -n 0",
                recs.len() - shown.len()
            )?;
        }
        Ok(())
    }

    /// Every file read, one row per file per call, repeats counted; `globs`
    /// and `excludes` select by path. 1 when no row is left.
    ///
    /// # Errors
    ///
    /// A failed write, a glob too large to compile, or a `./` glob when the
    /// working directory cannot be read.
    pub fn reads(
        &self,
        mut ts: Vec<Transcript>,
        globs: &[String],
        excludes: &[String],
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<u8> {
        let abs = |gs: &[String]| -> Result<Vec<String>> {
            gs.iter().map(|g| paths::arg_glob(g, self.env)).collect()
        };
        let keep = path_filter(abs(globs)?, abs(excludes)?)?;
        let mut lines = Vec::new();
        for t in &mut ts {
            t.parse_reads(self.env);
            let label = self.label(&t.path);
            let mut seen: HashMap<_, u64> = HashMap::new();
            for c in &t.calls {
                for r in &c.reads {
                    let n = seen.entry((&r.path, r.start, r.end)).or_default();
                    let repeat = *n;
                    *n += 1;
                    if keep.is_active() && !keep.matches(&r.path) {
                        continue;
                    }
                    let num = |v: Option<i64>| v.map_or_else(String::new, |n| n.to_string());
                    lines.push(Line::Row(Row::new(
                        label,
                        c.line,
                        vec![
                            self.time(&c.time),
                            c.tool.clone(),
                            r.via.clone(),
                            num(r.start),
                            num(r.end),
                            repeat.to_string(),
                            r.path.to_string(),
                        ],
                    )));
                }
            }
        }
        self.emit(
            &render::READS,
            &lines,
            "a path glob, --tool, --this-session or -s <id>",
            out,
            err,
        )
    }

    /// Failed tool calls, each with the head of its input and of its error;
    /// 1 when none failed.
    ///
    /// # Errors
    ///
    /// A failed write.
    pub fn errors(
        &self,
        ts: &[Transcript],
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<u8> {
        let mut lines = Vec::new();
        for t in ts {
            let label = self.label(&t.path);
            for c in t.calls.iter().filter(|c| c.failed()) {
                let shown = self.input(c);
                let result_line = if c.result_line == 0 {
                    String::new()
                } else {
                    c.result_line.to_string()
                };
                lines.push(Line::Row(Row::new(
                    label,
                    c.line,
                    vec![
                        self.time(&c.time),
                        c.tool.clone(),
                        c.exit.map_or_else(String::new, |n| n.to_string()),
                        result_line,
                        cut(&error_line(&c.result), self.cut),
                        cut(&shown, self.cut),
                    ],
                )));
            }
        }
        self.emit(
            &render::ERRORS,
            &lines,
            "--tool, --this-session or -s <id>, --since",
            out,
            err,
        )
    }

    /// A call's input as a row shows it.
    fn input(&self, c: &Call) -> String {
        // A shell command reads best bare; machine formats nest every input
        // as the object it is, so the field has one type.
        let shown = if self.machine() {
            None
        } else {
            shell::command(&c.tool, &c.input).map(str::to_owned)
        };
        shown.unwrap_or_else(|| encode::json_ascii(&c.input))
    }

    /// Calls the harness refused before they ran, each with who refused it
    /// and why; `keep` matches the input, `by` names the kinds kept, none
    /// for all. 1 when none is left.
    ///
    /// # Errors
    ///
    /// A failed write.
    pub fn denied(
        &self,
        ts: &[Transcript],
        keep: &Patterns,
        by: &[String],
        out: &mut dyn Write,
        err: &mut dyn Write,
    ) -> Result<u8> {
        let mut lines = Vec::new();
        for t in ts {
            let label = self.label(&t.path);
            for c in t.calls.iter().filter(|c| c.is_error) {
                let Some(r) = refusal(&c.result) else {
                    continue;
                };
                if !by.is_empty() && !by.iter().any(|b| b == r.by) {
                    continue;
                }
                let mut vals = Vec::new();
                values(&c.input, &mut vals);
                if !keep.keeps(&vals.join("\n")) {
                    continue;
                }
                let mut row = Row::new(
                    label,
                    c.line,
                    vec![
                        self.time(&c.time),
                        c.tool.clone(),
                        r.by.to_owned(),
                        r.hook,
                        cut(&r.reason, self.cut),
                        cut(&self.input(c), self.cut),
                    ],
                );
                // `Row::new` flattens every field but the last.
                if matches!(self.format, Format::Json | Format::Toon) {
                    row.rest[4] = r.reason;
                }
                lines.push(Line::Row(row));
            }
        }
        self.emit(
            &render::DENIED,
            &lines,
            "--by, --tool, --this-session or -s <id>, --since",
            out,
            err,
        )
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    #[rstest]
    #[case(None, "-")]
    #[case(Some(0), "0s")]
    #[case(Some(59), "59s")]
    #[case(Some(1800), "30m00s")]
    #[case(Some(3723), "1h02m03s")]
    #[case(Some(-5), "-1h59m55s")]
    fn duration_reads_as_clock_time(#[case] secs: Option<i64>, #[case] want: &str) {
        assert_eq!(duration(secs.map(Value::from).as_ref()), want);
    }

    #[test]
    fn a_mapping_flattens_to_pairs() {
        let v = json!({"Read": 2, "Bash": 1});
        assert_eq!(cell(&v, " "), "Read=2 Bash=1");
        assert_eq!(flat(&v), json!("Read=2,Bash=1"));
    }
}

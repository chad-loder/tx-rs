//! Tool calls paired with their results, and what they add up to.
//!
//! A call is a `tool_use` block in an `assistant` record; its result is a
//! `tool_result` block in a later `user` record, joined by `tool_use_id`.
//!
//! Corpus trap: one API message is written as several records, one per
//! content block, each carrying the same `usage`, so token totals count each
//! `message.id` once.

pub mod denied;
mod report;

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Map, Value};

pub use self::report::Report;
use crate::abbrev;
use crate::clock;
use crate::encode;
use crate::harness::{self, Source};
use crate::paths::{Env, RecordedPath};
use crate::reads::{Read, reads_of};
use crate::record::{is_space, result_text, truthy};
use crate::scan::Latest;
use crate::shell;
use crate::verbs::NameFilter;

/// The `usage` keys summed per transcript, in output order.
pub const TOKENS: [&str; 4] = [
    "input_tokens",
    "output_tokens",
    "cache_read_input_tokens",
    "cache_creation_input_tokens",
];

/// One tool call and, once seen, its result.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    /// The call's line in its transcript, from 1.
    pub line: u64,
    /// The record's own timestamp, "" when it has none.
    pub time: String,
    /// The tool's name.
    pub tool: String,
    /// The `tool_use` id.
    pub id: String,
    /// The call's input; an empty object when it has none.
    pub input: Value,
    /// The session's directory when the call was made.
    pub cwd: Option<RecordedPath>,
    /// The result's line, 0 when no result was seen.
    pub result_line: u64,
    /// The result as text.
    pub result: String,
    /// The result's `is_error`.
    pub is_error: bool,
    /// The exit status the result records, if it records one.
    pub exit: Option<i64>,
    /// The files the call reads, once [`Transcript::parse_reads`] has run.
    pub reads: Vec<Read>,
}

impl Call {
    /// `is_error`, or a non-zero exit status in the result text.
    #[must_use]
    pub fn failed(&self) -> bool {
        self.is_error || self.exit.is_some_and(|n| n != 0)
    }

    /// The files this call reads; none for a call that never ran: refused
    /// with no exit status, or a shell exit of 126 or 127, which is the
    /// command not executing.
    #[must_use]
    pub fn parse_reads(&self, env: &impl Env) -> Vec<Read> {
        let never_ran = self.is_error && matches!(self.exit, None | Some(126 | 127));
        if never_ran {
            return Vec::new();
        }
        reads_of(&self.tool, &self.input, self.cwd.as_ref(), env)
    }
}

/// What one transcript's tool calls and records add up to.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Transcript {
    /// The transcript's path, as discovered.
    pub path: String,
    /// The calls, in file order.
    pub calls: Vec<Call>,
    /// The first record's timestamp inside the bounds, "" when none.
    pub first: String,
    /// The last record's timestamp inside the bounds, "" when none.
    pub last: String,
    /// Records inside the bounds.
    pub records: u64,
    /// Each of [`TOKENS`] summed over distinct messages; `None` when no
    /// assistant record carries `usage`.
    pub usage: Option<[i64; 4]>,
}

impl Transcript {
    /// Fills each call's `reads`.
    pub fn parse_reads(&mut self, env: &impl Env) {
        for c in &mut self.calls {
            c.reads = c.parse_reads(env);
        }
    }
}

/// Which records and calls a scan keeps.
#[derive(Debug, Clone, Copy)]
pub struct Bounds<'a> {
    /// `--since` as a clock key, "" when unset.
    pub since: &'a str,
    /// `--until` as a clock key, "" when unset.
    pub until: &'a str,
    /// `--from-line`, 0 when unset.
    pub lo: u64,
    /// `--to-line`, 0 when unset.
    pub hi: u64,
    /// Calls kept by tool name; `None` keeps all.
    pub keep: Option<&'a NameFilter>,
    /// Skip, unparsed, each line that holds neither a call nor a result;
    /// timestamps and usage are then not collected.
    pub calls_only: bool,
}

/// Whether a clock key lies in the half-open range [since, until); "" is
/// unbounded.
#[must_use]
pub fn in_bounds(when: &str, since: &str, until: &str) -> bool {
    (since.is_empty() || when >= since) && (until.is_empty() || when < until)
}

/// The exit status a result records, if it records one. A shell tool's
/// status is read in its own form; any other tool's in either.
#[must_use]
pub fn exit_code(tool: &str, text: &str) -> Option<i64> {
    match shell::shell(tool) {
        Some(spec) => (spec.exit)(text),
        None => shell::exit_lead(text).or_else(|| shell::exit_trailer(text)),
    }
}

/// The line of an error worth reading: the first that looks like a failure
/// (see [`abbrev::is_error`]), else the last, where a shell, a traceback or a
/// usage error ends. Never the exit-status line.
#[must_use]
pub fn error_line(text: &str) -> String {
    let text = shell::strip_exit_trailer(text);
    let mut last = "";
    for (i, line) in text.split('\n').enumerate() {
        if i == 0 && shell::opens_with_exit(line) {
            continue;
        }
        let stripped = line.trim_matches(is_space);
        if stripped.is_empty() {
            continue;
        }
        if abbrev::is_error(line) {
            return stripped.to_owned();
        }
        last = stripped;
    }
    last.to_owned()
}

/// `v` as [`encode::text`] writes it when [`truthy`], else empty.
fn str_or_empty(v: Option<&Value>) -> String {
    v.filter(|v| truthy(v))
        .map(|v| encode::text(v).into_owned())
        .unwrap_or_default()
}

/// A `usage` count as an integer, 0 when unset.
#[allow(
    clippy::cast_possible_truncation,
    reason = "a float count truncates toward zero"
)]
fn count(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Bool(true)) => 1,
        Some(Value::Number(n)) => n
            .as_i64()
            .unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// Each of [`TOKENS`] summed over `usage`, one entry per message; `None`
/// when there is none.
fn totals<'a>(usage: impl Iterator<Item = &'a Map<String, Value>>) -> Option<[i64; 4]> {
    usage.fold(None, |sums, u| {
        let mut sums: [i64; 4] = sums.unwrap_or_default();
        for (sum, k) in sums.iter_mut().zip(TOKENS) {
            *sum = sum.saturating_add(count(u.get(k)));
        }
        Some(sums)
    })
}

impl Bounds<'_> {
    /// Every tool call in the transcript at `path` inside the bounds,
    /// results attached; an empty transcript when it cannot be read.
    #[must_use]
    pub fn scan(&self, source: &Source) -> Transcript {
        let mut t = Transcript {
            path: source.path.to_string(),
            ..Transcript::default()
        };
        let Ok(blob) = source.read() else {
            return t;
        };
        let mut by_id: HashMap<String, usize> = HashMap::new();
        let mut usage: HashMap<String, Map<String, Value>> = HashMap::new();
        let harness = source.harness;
        let reader = source.reader();
        let mut latest = Latest::new(harness.lines.stamp);
        for (lineno, raw) in (1..).zip(blob.split(|&b| b == b'\n')) {
            if raw.is_empty() || (self.lo != 0 && lineno < self.lo) {
                continue;
            }
            if self.hi != 0 && lineno > self.hi {
                break;
            }
            if self.calls_only && !harness::holds(raw, harness.lines.tooling) {
                continue;
            }
            let Ok(Value::Object(rec)) = reader.parse(raw) else {
                continue;
            };
            let recorded = rec.get("timestamp").and_then(Value::as_str).unwrap_or("");
            if !self.holds(&mut latest, recorded, &blob, raw) {
                continue;
            }
            t.records += 1;
            if !recorded.is_empty() {
                if t.first.is_empty() {
                    recorded.clone_into(&mut t.first);
                }
                recorded.clone_into(&mut t.last);
            }
            let Some(Value::Object(msg)) = rec.get("message") else {
                continue;
            };
            // A harness may record a response's usage apart from its turn.
            if let Some(Value::Object(u)) = msg.get("usage") {
                let id = msg.get("id").filter(|v| truthy(v));
                let key = id.map_or_else(|| lineno.to_string(), |v| encode::text(v).into_owned());
                usage.insert(key, u.clone());
            }
            let Some(Value::Array(blocks)) = msg.get("content") else {
                continue;
            };
            for b in blocks {
                match b.get("type").and_then(Value::as_str) {
                    Some("tool_use") => {
                        let name = str_or_empty(b.get("name"));
                        if self.keep.is_some_and(|k| !k.matches(&name)) {
                            continue;
                        }
                        let input = b
                            .get("input")
                            .filter(|v| truthy(v))
                            .cloned()
                            .unwrap_or_else(|| Value::Object(Map::new()));
                        let call = Call {
                            line: lineno,
                            time: recorded.to_owned(),
                            tool: name,
                            id: str_or_empty(b.get("id")),
                            input,
                            cwd: rec
                                .get("cwd")
                                .and_then(Value::as_str)
                                .and_then(|dir| RecordedPath::read(dir, None)),
                            result_line: 0,
                            result: String::new(),
                            is_error: false,
                            exit: None,
                            reads: Vec::new(),
                        };
                        by_id.insert(call.id.clone(), t.calls.len());
                        t.calls.push(call);
                    }
                    Some("tool_result") => {
                        let Some(&i) = by_id.get(&str_or_empty(b.get("tool_use_id"))) else {
                            continue;
                        };
                        let c = &mut t.calls[i];
                        c.result_line = lineno;
                        c.result = result_text(b);
                        c.is_error = b.get("is_error").is_some_and(truthy);
                        c.exit = exit_code(&c.tool, &c.result);
                    }
                    _ => {}
                }
            }
        }
        t.usage = totals(usage.values());
        t
    }

    /// Whether line `raw` of `blob`, recorded at `own`, is inside the bounds.
    fn holds(&self, latest: &mut Latest, own: &str, blob: &[u8], raw: &[u8]) -> bool {
        let at = raw.as_ptr().addr() - blob.as_ptr().addr();
        in_bounds(
            &clock::key(latest.or(own, blob, at)),
            self.since,
            self.until,
        )
    }

    /// Every transcript in `files` scanned on `jobs` threads, sorted by path.
    #[must_use]
    pub fn scan_all(&self, files: &[Source], jobs: usize) -> Vec<Transcript> {
        let mut done: Vec<Transcript> = if jobs <= 1 || files.len() <= 1 {
            files.iter().map(|f| self.scan(f)).collect()
        } else {
            // Biggest first, so the largest transcript does not start last.
            let mut order: Vec<(u64, &Source)> = files
                .iter()
                .map(|f| (f.path.metadata().map_or(0, |m| m.len()), f))
                .collect();
            order.sort_by_key(|&(n, _)| std::cmp::Reverse(n));
            let next = AtomicUsize::new(0);
            let out = Mutex::new(Vec::new());
            std::thread::scope(|s| {
                for _ in 0..jobs.min(files.len()) {
                    s.spawn(|| {
                        let mut mine = Vec::new();
                        while let Some(&(_, f)) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
                            mine.push(self.scan(f));
                        }
                        out.lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .extend(mine);
                    });
                }
            });
            out.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        done.sort_by(|a, b| a.path.cmp(&b.path));
        done
    }
}

/// Counts of each item, most common first, ties in first-seen order.
fn most_common<'a>(items: impl Iterator<Item = &'a str>) -> Vec<(&'a str, usize)> {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    let mut at: HashMap<&str, usize> = HashMap::new();
    for item in items {
        if let Some(&i) = at.get(item) {
            counts[i].1 += 1;
        } else {
            at.insert(item, counts.len());
            counts.push((item, 1));
        }
    }
    counts.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
    counts
}

/// Whole seconds from `first` to `last`, truncated toward zero; `None`
/// when either is not a time.
fn seconds(first: &str, last: &str) -> Option<i64> {
    let (a, b) = (clock::utc(first)?, clock::utc(last)?);
    Some(b.duration_since(a).as_secs())
}

fn opt_int(v: Option<i64>) -> Value {
    v.map_or(Value::Null, Value::from)
}

fn opt_str(s: &str) -> Value {
    if s.is_empty() {
        Value::Null
    } else {
        Value::String(s.to_owned())
    }
}

/// One transcript's totals, keyed as `stats` prints them; `path` is the
/// absolute path. `tools` maps each tool name to its calls. Reads count only
/// once [`Transcript::parse_reads`] has run.
#[must_use]
pub fn by_transcript(t: &Transcript, label: &str, path: &str) -> Map<String, Value> {
    let tools: Map<String, Value> = most_common(t.calls.iter().map(|c| c.tool.as_str()))
        .into_iter()
        .map(|(k, n)| (k.to_owned(), Value::from(n)))
        .collect();
    let files: HashSet<&RecordedPath> = t
        .calls
        .iter()
        .flat_map(|c| &c.reads)
        .map(|r| &r.path)
        .collect();
    let u = |i: usize| opt_int(t.usage.map(|u| u[i]));
    let errors = t.calls.iter().filter(|c| c.failed()).count();
    let mut m = Map::new();
    m.insert("transcript".into(), label.into());
    m.insert("path".into(), path.into());
    m.insert("first".into(), opt_str(&t.first));
    m.insert("last".into(), opt_str(&t.last));
    m.insert("duration_s".into(), opt_int(seconds(&t.first, &t.last)));
    m.insert("records".into(), t.records.into());
    m.insert("calls".into(), t.calls.len().into());
    m.insert("errors".into(), errors.into());
    m.insert("input_tokens".into(), u(0));
    m.insert("output_tokens".into(), u(1));
    m.insert("cache_read_tokens".into(), u(2));
    m.insert("cache_creation_tokens".into(), u(3));
    m.insert("files_read".into(), files.len().into());
    m.insert("tools".into(), Value::Object(tools));
    m
}

/// One record per tool name across `ts`, most used first.
#[must_use]
pub fn by_tool(ts: &[Transcript]) -> Vec<Map<String, Value>> {
    let mut errors: HashMap<&str, usize> = HashMap::new();
    let mut seen_in: HashMap<&str, HashSet<&str>> = HashMap::new();
    for t in ts {
        for c in &t.calls {
            *errors.entry(&c.tool).or_default() += usize::from(c.failed());
            seen_in.entry(&c.tool).or_default().insert(&t.path);
        }
    }
    let calls = most_common(ts.iter().flat_map(|t| &t.calls).map(|c| c.tool.as_str()));
    calls
        .into_iter()
        .map(|(k, n)| {
            let mut m = Map::new();
            m.insert("tool".into(), k.into());
            m.insert("calls".into(), n.into());
            m.insert("errors".into(), errors.get(k).copied().unwrap_or(0).into());
            m.insert(
                "transcripts".into(),
                seen_in.get(k).map_or(0, HashSet::len).into(),
            );
            m
        })
        .collect()
}

/// One record per file read across `ts`, most read first, then by path.
///
/// `repeats` counts reads of a range the same transcript had already read.
#[must_use]
pub fn by_file(ts: &[Transcript]) -> Vec<Map<String, Value>> {
    let mut reads: HashMap<&RecordedPath, (usize, usize)> = HashMap::new();
    let mut seen_in: HashMap<&RecordedPath, HashSet<&str>> = HashMap::new();
    for t in ts {
        let mut seen: HashSet<(&RecordedPath, Option<i64>, Option<i64>)> = HashSet::new();
        for r in t.calls.iter().flat_map(|c| &c.reads) {
            let e = reads.entry(&r.path).or_default();
            e.0 += 1;
            e.1 += usize::from(!seen.insert((&r.path, r.start, r.end)));
            seen_in.entry(&r.path).or_default().insert(&t.path);
        }
    }
    let mut rows: Vec<(&RecordedPath, (usize, usize))> = reads.into_iter().collect();
    rows.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.as_str().cmp(b.0.as_str())));
    rows.into_iter()
        .map(|(k, (n, repeats))| {
            let mut m = Map::new();
            m.insert("path".into(), k.as_str().into());
            m.insert("reads".into(), n.into());
            m.insert("repeats".into(), repeats.into());
            m.insert(
                "transcripts".into(),
                seen_in.get(k).map_or(0, HashSet::len).into(),
            );
            m
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use rstest::rstest;
    use serde_json::json;

    use super::*;
    use crate::paths::tests::{at, rec};

    #[rstest]
    #[case(
        "Exit code 2\n343 passed\n0 errors, 0 warnings\ntx: unrecognized arguments: --x",
        "tx: unrecognized arguments: --x"
    )]
    #[case(
        "Exit code 1\nok\nerror: BLOCKED by policy\ndone",
        "error: BLOCKED by policy"
    )]
    #[case("Exit code 1\n", "")]
    #[case("nothing [exit:2]", "nothing")]
    fn error_line_names_the_failure(#[case] result: &str, #[case] want: &str) {
        assert_eq!(error_line(result), want);
    }

    fn bounds() -> Bounds<'static> {
        Bounds {
            since: "",
            until: "",
            lo: 0,
            hi: 0,
            keep: None,
            calls_only: false,
        }
    }

    fn transcript(lines: &[Value]) -> (tempfile::NamedTempFile, Transcript) {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
        let t = bounds().scan(&Source::named(at(f.path())));
        (f, t)
    }

    fn call(id: &str, msg: &str, usage: &Value) -> Value {
        json!({"type": "assistant", "timestamp": "2026-10-01T10:00:00.000Z", "cwd": "/w",
            "message": {"id": msg, "usage": usage,
                "content": [{"type": "tool_use", "id": id, "name": "Bash", "input": {"command": "cat a"}}]}})
    }

    fn result(id: &str, text: &str, ts: &str) -> Value {
        json!({"type": "user", "timestamp": ts,
            "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": text}]}})
    }

    #[test]
    fn scan_pairs_results_and_counts_usage_once_per_message() {
        let u = json!({"input_tokens": 2, "output_tokens": 7});
        let (_f, t) = transcript(&[
            call("t1", "m1", &u),
            call("t2", "m1", &u),
            result("t1", "Exit code 1\nboom", "2026-10-01T10:30:00.000Z"),
        ]);
        assert_eq!(t.records, 3);
        assert_eq!(t.usage, Some([2, 7, 0, 0]));
        assert_eq!((t.calls[0].result_line, t.calls[0].exit), (3, Some(1)));
        assert!(t.calls[0].failed() && !t.calls[1].failed());
        let rec = by_transcript(&t, "x.jsonl", "/x.jsonl");
        assert_eq!(rec["duration_s"], json!(1800));
        assert_eq!(rec["tools"], json!({"Bash": 2}));
    }

    #[test]
    fn a_call_that_never_ran_reads_nothing() {
        assert_eq!(bounds().scan(&Source::named(at("/nonexistent"))).calls, []);
        let (_f, mut t) = transcript(&[
            call("t1", "m1", &json!({})),
            json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": "Exit code 127\nno", "is_error": true}]}}),
        ]);
        t.parse_reads(&crate::paths::ProcessEnv);
        assert_eq!(t.calls[0].reads, []);
    }

    #[test]
    fn by_file_counts_repeats_within_a_transcript() {
        let read = |path: &str| Read {
            path: rec(path),
            start: None,
            end: None,
            via: "Read".into(),
        };
        let mut c = bounds().scan(&Source::named(at("/nonexistent")));
        let mut one = Call {
            line: 1,
            time: String::new(),
            tool: "Read".into(),
            id: String::new(),
            input: json!({}),
            cwd: None,
            result_line: 0,
            result: String::new(),
            is_error: false,
            exit: None,
            reads: vec![read("/b"), read("/a"), read("/b")],
        };
        c.calls.push(one.clone());
        one.reads = vec![read("/a")];
        c.calls.push(one);
        let rows = by_file(&[c]);
        assert_eq!(
            Value::Array(rows.into_iter().map(Value::Object).collect()),
            json!([
                {"path": "/a", "reads": 2, "repeats": 1, "transcripts": 1},
                {"path": "/b", "reads": 2, "repeats": 1, "transcripts": 1},
            ])
        );
    }

    #[rstest]
    #[case("", "", "2026", true)]
    #[case("2026-02", "", "2026-01", false)]
    #[case("", "2026-02", "2026-02", false)]
    #[case("2026-01", "2026-02", "2026-01", true)]
    fn bounds_are_half_open(
        #[case] since: &str,
        #[case] until: &str,
        #[case] when: &str,
        #[case] want: bool,
    ) {
        assert_eq!(in_bounds(when, since, until), want);
    }
}

//! Reading around a hit: `cite` prints one record whole, `span` every record
//! between two lines, and `-A`/`-B`/`-C` the turns around each search hit.
//!
//! All three show records of any kind through [`render_context`], so the
//! exchange around a hit reads whole: a `heard` match shows the agent's reply
//! and the tool calls that followed, not only more of the user's prose.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, BufRead, Write};
use std::sync::LazyLock;

use jiff::tz::TimeZone;
use regex::Regex;
use serde_json::Value;

use crate::abbrev::{BUDGET, abbreviate};
use crate::cite;
use crate::cli::args::Format;
use crate::encode::{self, quote};
use crate::error::{Error, Result};
use crate::harness::{self, Root, Source};
use crate::kinds::{self, Classifier};
use crate::paths::{self, Env, LocalPath};
use crate::record::{body_attachment, body_message, body_queued, result_text, truthy};
use crate::render::{Line, Row, Schema, cut, field};
use crate::{clock, search};

/// Raw records read per turn of context asked for: bookkeeping records
/// outnumber turns, so a literal window finds nothing.
pub const SPREAD: u64 = 12;

/// What a context row is drawn with.
#[derive(Debug, Clone, Copy)]
pub struct Style<'a> {
    /// Characters of text kept.
    pub width: usize,
    /// Characters of time shown.
    pub tslen: usize,
    /// The output format.
    pub format: Format,
    /// The zone plain output shows times in.
    pub local: &'a TimeZone,
}

impl Style<'_> {
    fn machine(&self) -> bool {
        self.format != Format::Plain
    }

    fn stamp(&self, rec: &Value) -> String {
        let ts = rec.get("timestamp").and_then(Value::as_str).unwrap_or("");
        clock::show(ts, self.tslen, self.machine(), self.local)
    }
}

/// Tool names by `tool_use` id.
pub type Names = HashMap<String, String>;

/// Transcript paths by shown name.
pub type Located = HashMap<String, Source>;

/// One record as context: time, role, text and the tools it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    /// The record's time.
    pub time: String,
    /// The row tag.
    pub role: String,
    /// The text.
    pub text: String,
    /// The tools the record calls or answers.
    pub tools: Vec<String>,
}

/// The dict blocks of a record's `message.content` list.
fn blocks(rec: &Value) -> impl Iterator<Item = &serde_json::Map<String, Value>> {
    rec.get("message")
        .and_then(Value::as_object)
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
}

/// The row tag each conversation kind shows under; the rest show their name.
fn tag(kind: &str) -> &str {
    match kind {
        "user" | "queued" => "user",
        "file" => "file",
        "assistant" => "asst",
        "tool_result" => "tool",
        other => other,
    }
}

/// Any record as a context row, or `None` where it says nothing.
///
/// `names` maps a `tool_use` id to its tool, naming the call a result
/// answers. Machine formats abbreviate a long result, citing `place`
/// (`FILE:LINE`) as the record that holds it whole. `kind` is the record's kind
/// from a [`Classifier`] that read the records before it; without one, a file
/// read back in after compaction passes for the user's.
///
/// Only conversation kinds render, plus a one-line row for a marker kind.
#[must_use]
pub fn render_context(
    rec: &Value,
    style: &Style<'_>,
    names: Option<&Names>,
    place: &str,
    kind: Option<&str>,
) -> Option<Shown> {
    let owned;
    let name = if let Some(k) = kind {
        k
    } else {
        owned = Classifier::new().name(rec).into_owned();
        &owned
    };
    let k = kinds::kind(name);
    let time = style.stamp(rec);
    let shown = |role: &str, text: String, tools: Vec<String>| Shown {
        time: time.clone(),
        role: role.to_owned(),
        text,
        tools,
    };
    if !k.conversation {
        if !k.marker {
            return None;
        }
        let said = rec.get("content").and_then(Value::as_str).unwrap_or("");
        return Some(shown(
            "sys ",
            format!("<{name}> {}", cut(said, style.width)),
            vec![],
        ));
    }
    let role = tag(name);
    if rec.get("type").and_then(Value::as_str) == Some("queue-operation") {
        return Some(shown(
            role,
            cut(body_queued(rec).unwrap_or(""), style.width),
            vec![],
        ));
    }
    if name == "file" {
        let filename = rec
            .get("attachment")
            .and_then(|a| a.get("filename"))
            .filter(|v| truthy(v))
            .map(|v| encode::text(v).into_owned())
            .unwrap_or_default();
        let base = paths::file_name(&filename);
        let label = if base.is_empty() { "file" } else { base };
        let body = body_attachment(rec);
        if body.trim().is_empty() || body == "null" || body == "None" {
            return None;
        }
        let text = format!("[{}] {}", field(label), cut(&body, style.width));
        return Some(shown(role, text, vec![]));
    }
    let mut text = body_message(rec)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_default();
    let mut tools = Vec::new();
    if text.is_empty() {
        let (parts, results) = block_parts(rec, style, names, place, &mut tools);
        // JSON and TOON escape newlines, so a result keeps its lines there;
        // plain and TSV rows are one line each.
        if results > 0 && matches!(style.format, Format::Json | Format::Toon) {
            return Some(shown(role, parts.join("\n"), tools));
        }
        text = parts.join(" ");
    }
    // Bookkeeping records (session mode, latches, titles) carry no text.
    if text.is_empty() {
        return None;
    }
    Some(shown(role, cut(&text, style.width), tools))
}

/// A record's tool calls and results as text, one part each, and how many
/// are results; the tools they name go to `tools`.
fn block_parts(
    rec: &Value,
    style: &Style<'_>,
    names: Option<&Names>,
    place: &str,
    tools: &mut Vec<String>,
) -> (Vec<String>, usize) {
    let shown =
        |v: Option<&Value>| v.map_or_else(|| "None".into(), |v| encode::text(v).into_owned());
    let mut parts = Vec::new();
    let mut results = 0;
    for b in blocks(rec) {
        match b.get("type").and_then(Value::as_str) {
            Some("tool_use") => {
                let tool = b.get("name");
                tools.push(
                    tool.filter(|v| truthy(v))
                        .map_or(String::new(), |v| encode::text(v).into_owned()),
                );
                let input = b
                    .get("input")
                    .filter(|v| truthy(v))
                    .cloned()
                    .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
                parts.push(format!("[{}] {}", shown(tool), encode::json_ascii(&input)));
            }
            Some("tool_result") => {
                results += 1;
                let id = shown(b.get("tool_use_id"));
                if let Some(n) = names.and_then(|m| m.get(&id)).filter(|n| !n.is_empty()) {
                    tools.push(n.clone());
                }
                let error = b.get("is_error").is_some_and(truthy);
                let label = if error {
                    "tool_result error"
                } else {
                    "tool_result"
                };
                let mut body = result_text(&Value::Object(b.clone()));
                if style.machine() {
                    body = abbreviate(&body, place, None, BUDGET);
                }
                parts.push(format!("[{label}] {body}").trim_end().to_owned());
            }
            _ => {}
        }
    }
    (parts, results)
}

/// The lines of `blob` by number from 1, as iterating a file yields them.
fn numbered(blob: &[u8]) -> impl Iterator<Item = (u64, &[u8])> {
    let end = blob.strip_suffix(b"\n").unwrap_or(blob);
    (!blob.is_empty())
        .then(|| end.split(|&b| b == b'\n'))
        .into_iter()
        .flatten()
        .zip(1..)
        .map(|(raw, i)| (i, raw))
}

/// grep's `-A`/`-B`/`-C` over records: `before` and `after` turns around
/// each hit, groups apart separated by `--`.
///
/// A hit keeps its own row; only its neighbors take the generic form.
/// `paths` maps each shown transcript name to its file.
///
/// # Errors
///
/// Never; files that cannot be read add no context.
#[must_use]
pub fn with_context(
    hits: &[Line],
    before: u64,
    after: u64,
    style: &Style<'_>,
    schema: &Schema,
    paths: &Located,
) -> Vec<Line> {
    let mut marks: HashMap<&str, HashMap<u64, &Line>> = HashMap::new();
    let mut want: BTreeMap<&str, BTreeSet<u64>> = BTreeMap::new();
    let band = before.max(after) * SPREAD + SPREAD;
    for h in hits {
        let Line::Row(r) = h else { continue };
        marks.entry(&r.transcript).or_default().insert(r.line, h);
        want.entry(&r.transcript)
            .or_default()
            .extend(r.line.saturating_sub(band).max(1)..=r.line + band);
    }
    let mut out = Vec::new();
    for (name, wanted) in want {
        let Some(source) = paths.get(name) else {
            continue;
        };
        let Ok(blob) = source.read() else {
            continue;
        };
        let got: HashMap<u64, &[u8]> = numbered(&blob)
            .filter(|(i, _)| wanted.contains(i))
            .collect();
        let mine = &marks[name];
        let reader = source.reader();
        let mut speaking: Vec<(Line, bool)> = Vec::new();
        for &i in &wanted {
            if let Some(&hit) = mine.get(&i) {
                speaking.push((hit.clone(), true));
                continue;
            }
            let Some(raw) = got.get(&i) else { continue };
            let Ok(rec) = reader.parse(raw) else {
                continue;
            };
            let Some(s) = render_context(&rec, style, None, &format!("{name}:{i}"), None) else {
                continue;
            };
            let row = schema.row(name, i, s.time, s.role, s.tools.join(","), s.text);
            speaking.push((Line::Row(row), false));
        }
        let mut keep = BTreeSet::new();
        let (before, after) = (
            usize::try_from(before).unwrap_or(usize::MAX),
            usize::try_from(after).unwrap_or(usize::MAX),
        );
        for (pos, (_, is_hit)) in speaking.iter().enumerate() {
            if *is_hit {
                keep.extend(
                    pos.saturating_sub(before)
                        ..speaking
                            .len()
                            .min(pos.saturating_add(after).saturating_add(1)),
                );
            }
        }
        let mut prev: Option<usize> = None;
        for pos in keep {
            if prev.is_some_and(|p| pos != p + 1) {
                out.push(Line::Raw("--".into()));
            }
            out.push(speaking[pos].0.clone());
            prev = Some(pos);
        }
    }
    out
}

/// The transcripts a FILE argument names, in the order tried.
///
/// A path to a file, relative to the working directory or to a root, wins.
/// Otherwise any transcript under the roots whose path ends in `name`, and
/// then, for a bare `name`, any whose file name starts with it: short ids
/// are what the grouped header and the footer print. Both test the
/// [`Source::logical`] path, the one a transcript is shown under.
///
/// # Errors
///
/// A root that is not a usable path.
pub fn resolve_transcript(
    name: &str,
    roots: &[Root],
    discover: &mut dyn FnMut() -> Result<Vec<Source>>,
    env: &impl Env,
) -> Result<Vec<Source>> {
    let p = paths::expand_user(name, env);
    let p = paths::slashed(&p);
    if let Ok(given) = paths::arg_path(name, env)
        && given.is_file()
    {
        return Ok(vec![Source::named(given)]);
    }
    for r in roots {
        let top = paths::arg_path(&r.path, env)?;
        let q = LocalPath::read(&p, Some(&top)).filter(LocalPath::is_file);
        if let Some(q) = q.filter(|_| top.is_dir()) {
            return Ok(vec![Source::under(r, q)]);
        }
    }
    let files = discover()?;
    let want = format!("/{}", paths::normpath(&p).trim_start_matches('/'));
    let exact: Vec<Source> = files
        .iter()
        .filter(|f| paths::normpath(&f.logical()).ends_with(&want))
        .cloned()
        .collect();
    if !exact.is_empty() || p.contains('/') {
        return Ok(exact);
    }
    Ok(files
        .into_iter()
        .filter(|f| {
            let shown = f.logical();
            shown
                .rsplit('/')
                .next()
                .is_some_and(|b| b.starts_with(name))
        })
        .collect())
}

/// The bytes of line `want` of the transcript `source`, without its newline.
fn line_of(source: &Source, want: u64) -> Option<Vec<u8>> {
    let blob = source.read().ok()?;
    let (_, raw) = numbered(&blob).find(|&(i, _)| i == want)?;
    Some(raw.to_vec())
}

/// The record on line `want` of `source`, whose bytes are `raw`. A model
/// turn that does not name its model takes the one the nearest line before
/// it sets, where the harness sets a turn's model apart from the turn.
fn record_at(source: &Source, want: u64, raw: &[u8]) -> serde_json::Result<Value> {
    let reader = source.reader();
    let mut rec = reader.parse(raw)?;
    let turn = rec.get("type").and_then(Value::as_str) == Some("assistant");
    let unnamed = rec.get("message").is_some_and(|m| m.get("model").is_none());
    if let (true, true, Some(sets)) = (turn, unnamed, source.harness.lines.model) {
        let blob = source.read().unwrap_or_default();
        let before = numbered(&blob).take_while(|&(i, _)| i < want);
        let set = before
            .filter(|(_, line)| harness::holds(line, &[sets]))
            .filter_map(|(_, line)| reader.parse(line).ok()?.get_mut("model").map(Value::take))
            .last();
        if let Some(model) = set {
            rec["message"]["model"] = model;
        }
    }
    Ok(rec)
}

/// `tx cite FILE:LINE`: one record whole, with `-B`/`-A` turns before it.
pub struct Cite<'a, E: Env> {
    /// The roots transcripts are found under.
    pub roots: &'a [Root],
    /// Every transcript under the roots, subagents included.
    pub discover: &'a mut dyn FnMut() -> Result<Vec<Source>>,
    /// Environment, for `~` and relative paths.
    pub env: &'a E,
    /// Turns shown before the record.
    pub before: u64,
    /// Turns shown after it.
    pub after: u64,
    /// How rows are drawn.
    pub style: Style<'a>,
}

impl<E: Env> Cite<'_, E> {
    /// Prints the record `target` names; 0 when it is printed.
    ///
    /// # Errors
    ///
    /// A citation that names no single line, as a message for `tx: `.
    pub fn one(&mut self, target: &str, out: &mut dyn Write) -> Result<u8> {
        let (fname, lineno) = target.rsplit_once(':').unwrap_or(("", target));
        if fname.is_empty() || lineno.is_empty() || !lineno.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::usage(format!(
                "cite {}: give FILE:LINE, or - to read citations from stdin",
                quote(target)
            )));
        }
        let cands = resolve_transcript(fname, self.roots, self.discover, self.env)?;
        let source = match cands.as_slice() {
            [] => return Err(Error::usage(format!("no transcript matching {fname}"))),
            [one] => one,
            many => {
                return Err(Error::usage(format!(
                    "{fname} matches {} transcripts; give more of its name",
                    many.len()
                )));
            }
        };
        let want: u64 = lineno.parse().unwrap_or(u64::MAX);
        let Some(raw) = (want > 0).then(|| line_of(source, want)).flatten() else {
            return Err(Error::usage(format!("{fname} has no line {want}")));
        };
        let w = |e: io::Error| Error::Io {
            path: "<stdout>".into(),
            source: e,
        };
        if self.before > 0 || self.after > 0 {
            let schema = &crate::render::TEXT;
            let hit = Line::Row(Row::new(
                fname,
                want,
                vec![String::new(), String::new(), "(cited)".into()],
            ));
            let paths = HashMap::from([(fname.to_owned(), source.clone())]);
            let around: Vec<Line> = with_context(
                std::slice::from_ref(&hit),
                self.before,
                self.after,
                &self.style,
                schema,
                &paths,
            )
            .into_iter()
            .filter(|l| *l != hit)
            .collect();
            let o = crate::render::Output {
                format: self.style.format,
                schema,
            };
            o.present(&around, out).map_err(w)?;
            writeln!(out).map_err(w)?;
        }
        let rec = record_at(source, want, &raw)
            .map_err(|e| Error::usage(format!("{fname}:{want}: not a JSON record ({e})")))?;
        print_record(&rec, &self.style, out).map_err(w)?;
        Ok(0)
    }
}

/// A record's header and its text, as `cite` prints it.
fn print_record(rec: &Value, style: &Style<'_>, out: &mut dyn Write) -> io::Result<()> {
    let get = |k: &str| {
        rec.get(k)
            .map_or_else(|| "None".into(), |v| encode::text(v).into_owned())
    };
    let ts = rec.get("timestamp").and_then(Value::as_str).unwrap_or("");
    let mut time = clock::show(ts, 19, style.machine(), style.local);
    if time.is_empty() {
        "-".clone_into(&mut time);
    }
    // Said only where there is something to say: most records are no
    // agent's side conversation, and only a model's turn has a model.
    let mut header = format!("── {}  {time}", get("type"));
    if rec.get("isSidechain").is_some_and(truthy) {
        header.push_str("  sidechain");
    }
    let model = rec.get("message").and_then(|m| m.get("model"));
    if let Some(model) = model.filter(|m| truthy(m)) {
        header.push_str("  model=");
        header.push_str(&encode::text(model));
    }
    writeln!(out, "{header}")?;
    let ty = rec.get("type").and_then(Value::as_str);
    if ty == Some("attachment") {
        let a = rec.get("attachment").filter(|v| truthy(v));
        let at = |k: &str| a.and_then(|a| a.get(k));
        let kind = at("type").map_or_else(|| "None".into(), |v| encode::text(v).into_owned());
        let file = at("filename")
            .filter(|v| truthy(v))
            .map_or_else(String::new, |v| encode::text(v).into_owned());
        writeln!(out, "   attachment.type={kind}  {file}\n")?;
        return writeln!(out, "{}", body_attachment(rec));
    }
    if ty == Some("queue-operation") {
        let op = rec
            .get("operation")
            .filter(|v| truthy(v))
            .map_or_else(|| "?".into(), |v| encode::text(v).into_owned());
        writeln!(out, "   operation={op}\n")?;
        let content = rec
            .get("content")
            .filter(|v| truthy(v))
            .map_or_else(String::new, |v| encode::text(v).into_owned());
        return writeln!(out, "{content}");
    }
    match (rec.get("message"), rec.get("content")) {
        (Some(Value::Object(m)), _) => {
            writeln!(
                out,
                "{}",
                cite::content(m.get("content").unwrap_or(&Value::Null))
            )
        }
        (_, Some(Value::String(s))) => writeln!(out, "{s}"),
        _ => writeln!(out, "{}", encode::json_indented(rec)),
    }
}

/// A row as tx prints it in TSV, a citation as given, as `rg` prints one,
/// or as `cut -f1,2` leaves one.
static CITED: LazyLock<Regex> = LazyLock::new(|| constant(r"^(\S+\.jsonl)[:\t-](\d+)\b"));
/// A row under a `# transcript` header in plain output.
static UNDER_HEADER: LazyLock<Regex> = LazyLock::new(|| constant(r"^\s*(\d+)\s"));

fn constant(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("constant pattern: {e}"))
}

/// `FILE:LINE` pairs out of whatever is piped in: tx's own TSV rows and
/// grouped output, so a search narrowed by eye is read in full without
/// retyping citations.
///
/// # Errors
///
/// A failed read.
pub fn citations(input: &mut dyn BufRead, fields: usize) -> io::Result<Vec<String>> {
    let mut out = Vec::new();
    let mut current: Option<String> = None;
    for line in input.lines() {
        let line = line?;
        #[allow(
            clippy::case_sensitive_file_extension_comparisons,
            reason = "matches the header tx prints, byte for byte"
        )]
        let header = line.strip_prefix("# ").filter(|_| line.ends_with(".jsonl"));
        if let Some(name) = header {
            current = Some(name.to_owned());
            continue;
        }
        let parts: Vec<&str> = line.splitn(fields, '\t').collect();
        if parts.len() == fields
            && !parts[1].is_empty()
            && parts[1].bytes().all(|b| b.is_ascii_digit())
        {
            let n: u64 = parts[1].parse().unwrap_or(0);
            out.push(format!("{}:{n}", parts[0]));
            continue;
        }
        if let Some(m) = CITED.captures(&line) {
            out.push(format!("{}:{}", &m[1], &m[2]));
            continue;
        }
        if let (Some(m), Some(cur)) = (UNDER_HEADER.captures(&line), &current) {
            out.push(format!("{cur}:{}", &m[1]));
        }
    }
    Ok(out)
}

/// `tx span [FILE:]LO-HI`'s rows: every record between two lines, in
/// order, whatever its kind.
pub struct Span<'a> {
    /// `--since` as a clock key, "" when unset.
    pub since: &'a str,
    /// `--until` as a clock key, "" when unset.
    pub until: &'a str,
    /// `--tool`: rows must name a tool it selects.
    pub tools: Option<&'a crate::verbs::NameFilter>,
    /// How rows are drawn.
    pub style: Style<'a>,
}

/// A span's bounds: `LO-HI`, or the whole file when a time bound narrows it.
///
/// # Errors
///
/// A range that is not `LO-HI` or runs backward.
pub fn span_range(target: &str, timed: bool) -> Result<(String, u64, u64)> {
    let (fname, rng) = target.rsplit_once(':').unwrap_or(("", target));
    let (mut lo_s, mut hi_s) = rng.split_once('-').unwrap_or((rng, ""));
    if timed && (rng.is_empty() || rng == "-") {
        (lo_s, hi_s) = ("1", "999999999");
    }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !(digits(lo_s) && digits(hi_s)) {
        return Err(Error::usage(format!(
            "span {}: give [FILE:]LO-HI, as in 120-180 with -s or --this-session",
            quote(target)
        )));
    }
    let (lo, hi): (u64, u64) = (
        lo_s.parse().unwrap_or(u64::MAX),
        hi_s.parse().unwrap_or(u64::MAX),
    );
    if lo > hi {
        return Err(Error::usage(format!(
            "span {}: starts after it ends",
            quote(target)
        )));
    }
    Ok((fname.to_owned(), lo, hi))
}

impl Span<'_> {
    /// The rows of lines `lo` to `hi` of the transcript at `path`, shown as
    /// `base`.
    #[must_use]
    pub fn rows(&self, source: &Source, base: &str, lo: u64, hi: u64) -> Vec<Line> {
        let Ok(blob) = source.read() else {
            return Vec::new();
        };
        let schema = &crate::render::SPAN;
        let mut rows = Vec::new();
        let mut names: HashMap<String, String> = HashMap::new();
        let mut kind_of = Classifier::new();
        let harness = source.harness;
        let reader = source.reader();
        for (i, raw) in numbered(&blob) {
            if i > hi {
                break;
            }
            // Before the span, only the records that name its calls.
            if i < lo && !harness::holds(raw, harness.lines.before_span) {
                continue;
            }
            let Ok(rec) = reader.parse(raw) else {
                continue;
            };
            if !rec.is_object() {
                continue;
            }
            for b in blocks(&rec) {
                if b.get("type").and_then(Value::as_str) == Some("tool_use") {
                    let id = b
                        .get("id")
                        .map_or_else(|| "None".into(), |v| encode::text(v).into_owned());
                    let name = b
                        .get("name")
                        .filter(|v| truthy(v))
                        .map_or_else(String::new, |v| encode::text(v).into_owned());
                    names.insert(id, name);
                }
            }
            let kind = kind_of.name(&rec).into_owned();
            if i < lo {
                continue;
            }
            if !(self.since.is_empty() && self.until.is_empty()) {
                let ts = rec.get("timestamp").and_then(Value::as_str).unwrap_or("");
                let when = clock::key(ts);
                if (!self.since.is_empty() && when.as_str() < self.since)
                    || (!self.until.is_empty() && when.as_str() >= self.until)
                {
                    continue;
                }
            }
            let place = format!("{base}:{i}");
            let Some(s) = render_context(&rec, &self.style, Some(&names), &place, Some(&kind))
            else {
                continue;
            };
            if self
                .tools
                .is_some_and(|f| !s.tools.iter().any(|n| f.matches(n)))
            {
                continue;
            }
            rows.push(Line::Row(schema.row(
                base,
                i,
                s.time,
                s.role,
                s.tools.join(","),
                s.text,
            )));
        }
        rows
    }
}

/// Shown names to paths, the inverse of [`search::labels`].
#[must_use]
pub fn label_paths(files: &[Source]) -> Located {
    let labels = search::labels(files);
    files
        .iter()
        .map(|f| (labels[f.path.as_str()].clone(), f.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_turn_takes_the_model_the_line_before_it_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-2026-12-12T21-29-43-7ead.jsonl");
        let context = |model: &str| {
            format!(
                r#"{{"timestamp":"t","type":"turn_context","payload":{{"cwd":"/w","model":"{model}"}}}}"#
            )
        };
        let said = r#"{"timestamp":"t","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"\"type\":\"turn_context\""}]}}"#;
        let asked = r#"{"timestamp":"t","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}}"#;
        let lines = [
            r#"{"timestamp":"t","type":"session_meta","payload":{"id":"7ead","cwd":"/w"}}"#
                .to_owned(),
            said.to_owned(),
            context("one"),
            said.to_owned(),
            asked.to_owned(),
            context("two"),
            said.to_owned(),
        ];
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let source = Source::named(paths::tests::at(path));
        let model = |line: u64| {
            let raw = line_of(&source, line).unwrap();
            record_at(&source, line, &raw).unwrap()["message"]["model"].clone()
        };
        assert_eq!(model(2), Value::Null);
        assert_eq!(model(4), "one");
        assert_eq!(model(5), Value::Null);
        assert_eq!(model(7), "two");
    }

    fn style(format: Format) -> Style<'static> {
        static UTC: TimeZone = TimeZone::UTC;
        Style {
            width: 130,
            tslen: 10,
            format,
            local: &UTC,
        }
    }

    #[test]
    fn a_marker_kind_is_one_sys_line() {
        let rec = json!({"type": "system", "subtype": "compact_boundary", "content": "Conversation  compacted"});
        let s = render_context(&rec, &style(Format::Plain), None, "", None).unwrap();
        assert_eq!(s.role, "sys ");
        assert_eq!(s.text, "<compact_boundary> Conversation compacted");
    }

    #[test]
    fn tool_calls_render_as_ascii_json_and_name_results() {
        let call = json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls é"}}
        ]}});
        let s = render_context(&call, &style(Format::Plain), None, "", None).unwrap();
        assert_eq!(s.text, "[Bash] {\"command\": \"ls \x5cu00e9\"}");
        assert_eq!(s.tools, ["Bash"]);
        let result = json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "a\nb", "is_error": true}
        ]}});
        let names = HashMap::from([("t1".to_owned(), "Bash".to_owned())]);
        let s = render_context(&result, &style(Format::Json), Some(&names), "x:2", None).unwrap();
        assert_eq!(s.text, "[tool_result error] a\nb");
        assert_eq!(s.tools, ["Bash"]);
    }

    #[test]
    fn citations_read_rows_headers_and_rg_output() {
        let piped = "# a.jsonl\n12     2026-10-01  user  hi\nb.jsonl\t7\t2026\tuser\tx\nc.jsonl:9:{...}\nnoise\n";
        let got = citations(&mut piped.as_bytes(), 5).unwrap();
        assert_eq!(got, ["a.jsonl:12", "b.jsonl:7", "c.jsonl:9"]);
    }

    #[test]
    fn span_ranges() {
        assert_eq!(
            span_range("a.jsonl:3-9", false).unwrap(),
            ("a.jsonl".into(), 3, 9)
        );
        assert_eq!(span_range("3-9", false).unwrap(), (String::new(), 3, 9));
        assert_eq!(span_range("a:", true).unwrap().1, 1);
        let e = span_range("9-2", false).unwrap_err().to_string();
        assert_eq!(e, "span '9-2': starts after it ends");
    }

    #[test]
    fn numbered_counts_a_last_line_without_newline() {
        let got: Vec<u64> = numbered(b"a\nb\nc").map(|(i, _)| i).collect();
        assert_eq!(got, [1, 2, 3]);
        assert_eq!(numbered(b"a\n").count(), 1);
    }
}

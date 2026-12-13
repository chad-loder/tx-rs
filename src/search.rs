//! Finding transcripts and scanning them for one search mode's hits.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use jiff::tz::TimeZone;
use memchr::memmem;
use serde_json::Value;

use crate::abbrev::{BUDGET, abbreviate};
use crate::cli::args::Format;
use crate::clock;
use crate::cwd::CwdFilter;
use crate::error::Result;
use crate::filter::Filter;
use crate::harness::{self, Dir, Harness, Root, Source};
use crate::kinds::{self, Classifier};
use crate::paths::{self, Env, join};
use crate::pending;
use crate::render::{Row, cut, field};
use crate::scan::{Latest, Prefilters, candidates, follows_compaction};
use crate::verbs::{Query, Verb};

/// `-s` and `--exclude-session`: a substring of a transcript's file name or
/// of any directory above it, tested on the transcript's path.
pub type SessionFilter = Filter<String, str>;

/// `-s` and `--exclude-session` values as a filter.
#[must_use]
pub fn session_filter<I, E>(includes: I, excludes: E) -> SessionFilter
where
    I: IntoIterator,
    I::Item: AsRef<str>,
    E: IntoIterator,
    E::Item: AsRef<str>,
{
    let parsed: std::result::Result<_, std::convert::Infallible> = Filter::new(
        includes,
        excludes,
        |v| Ok(v.to_owned()),
        |v: &String, path: &str| {
            let (dir, name) = path
                .rsplit_once('/')
                .map_or((None, path), |(d, n)| (Some(d), n));
            name.contains(v.as_str())
                || dir.is_some_and(|d| d.split('/').any(|p| p.contains(v.as_str())))
        },
    );
    match parsed {
        Ok(f) => f,
        Err(never) => match never {},
    }
}

/// Every transcript under `roots`, recursively, in directory order, each
/// real file once.
///
/// A conversation's own transcript is `<uuid>.jsonl`, and the agents it
/// dispatched are `<uuid>/subagents/*.jsonl`, named for themselves. The
/// session filter therefore tests the file name and every directory above
/// it, so with `subagents` one id selects a conversation and its agents.
/// Without `subagents`, a subagent transcript is kept only when a session
/// include names the file itself. A root that is a file is taken as given.
///
/// A directory that is one whole session of another agent (see
/// [`Root::dir`]) gives that session's transcript and is not
/// walked.
///
/// `cwd`, when given, skips the project folders it prunes and keeps only
/// the transcripts it selects.
///
/// # Errors
///
/// A root that is not a usable path.
pub fn discover(
    roots: &[Root],
    session: &SessionFilter,
    subagents: bool,
    mut cwd: Option<&mut CwdFilter>,
    env: &impl Env,
) -> Result<Vec<Source>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for given in roots {
        let top = paths::arg_path(&given.path, env)?;
        let one = fs::metadata(&top).is_ok_and(|m| m.is_file());
        let mut walk: Vec<(String, Vec<String>)> = Vec::new();
        if one {
            let (dir, name) = top
                .rsplit_once('/')
                .map_or(("", top.as_str()), |(d, n)| (d, n));
            let dir = if dir.is_empty() && top.starts_with('/') {
                "/"
            } else {
                dir
            };
            walk.push((dir.to_owned(), vec![name.to_owned()]));
        } else {
            walk_dir(given, &top, cwd.as_deref(), &mut walk);
        }
        for (dir, names) in walk {
            for n in names {
                if !harness::transcript(&n) {
                    continue;
                }
                let found = Source::under(given, join(&dir, &n));
                let path = &found.path;
                // An agent's transcript is also known by the conversations
                // it was dispatched under, wherever its harness keeps it.
                let above: &[String] = if one || (subagents && !session.is_active()) {
                    &[]
                } else {
                    &found.opening().above
                };
                let sub = !above.is_empty();
                let mut known = vec![path.as_str()];
                known.extend(above.iter().map(String::as_str));
                if session.is_active() && !session.matches_any(&known) {
                    continue;
                }
                if cwd.as_deref_mut().is_some_and(|c| !c.matches(&found)) {
                    continue;
                }
                if sub && !subagents && !(session.is_active() && session.included(&n)) {
                    continue;
                }
                let real = fs::canonicalize(path)
                    .map_or_else(|_| path.clone(), |p| p.to_string_lossy().into_owned());
                if seen.insert(real) {
                    out.push(found);
                }
            }
        }
    }
    Ok(out)
}

/// A top-down walk of `dir` without following links: each directory's
/// non-directory entries, then its subdirectories in turn. Unreadable
/// directories are skipped, and a session's own directory gives only its
/// transcript. `root` is the place `dir` is in.
fn walk_dir(root: &Root, dir: &str, cwd: Option<&CwdFilter>, out: &mut Vec<(String, Vec<String>)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut names = Vec::new();
    let mut dirs = Vec::new();
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let path = e.path();
        if path.is_dir() {
            let link = e.file_type().is_ok_and(|t| t.is_symlink());
            if !link && !cwd.is_some_and(|c| c.prunable(root.harness, &name)) {
                dirs.push(name);
            }
        } else {
            names.push(name);
        }
    }
    if let Dir::Session(transcript) = root.dir(dir, &dirs) {
        let found = transcript.as_deref().and_then(|t| t.rsplit_once('/'));
        out.extend(found.map(|(dir, name)| (dir.to_owned(), vec![name.to_owned()])));
        return;
    }
    out.push((dir.to_owned(), names));
    for d in dirs {
        walk_dir(root, &join(dir, &d), cwd, out);
    }
}

/// The name each transcript is shown under: its file name, or, where two
/// share one, the shortest trailing part of the path that tells them apart.
/// The path is the [`Source::logical`] one, so a session kept as a directory
/// is named for the session too.
#[must_use]
pub fn labels(paths: &[Source]) -> HashMap<String, String> {
    let logical: Vec<_> = paths.iter().map(Source::logical).collect();
    let parts: Vec<Vec<&str>> = logical
        .iter()
        .map(|p| {
            p.split('/')
                .filter(|s| !s.is_empty() && *s != ".")
                .collect()
        })
        .collect();
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, p) in parts.iter().enumerate() {
        by_name
            .entry(p.last().copied().unwrap_or(""))
            .or_default()
            .push(i);
    }
    let mut out = HashMap::new();
    for (i, p) in parts.iter().enumerate() {
        let peers = &by_name[p.last().copied().unwrap_or("")];
        let mut k = 1;
        while k < p.len() {
            let tail = &p[p.len() - k..];
            let same = peers
                .iter()
                .filter(|&&j| parts[j].len() >= k && &parts[j][parts[j].len() - k..] == tail)
                .count();
            if same == 1 {
                break;
            }
            k += 1;
        }
        out.insert(
            paths[i].path.clone(),
            p[p.len().saturating_sub(k)..].join("/"),
        );
    }
    out
}

/// The `"type"` members a record of one of the raw `types` holds in its line,
/// with or without a space after the colon. A line holding none is
/// skipped unparsed; one holding a nested `"type"` of the same name is only
/// parsed for nothing.
fn type_markers(types: &[&str]) -> Vec<memmem::Finder<'static>> {
    types
        .iter()
        .flat_map(|t| [format!(r#""type":"{t}""#), format!(r#""type": "{t}""#)])
        .map(|m| memmem::Finder::new(m.as_bytes()).into_owned())
        .collect()
}

/// What a scan collects from each record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A search verb's rows.
    Verb(Verb),
    /// The local day of each `heard` hit.
    When,
    /// `records KIND`: one kind's records as rows.
    Records,
    /// `records`: each record's kind.
    Kinds,
}

/// One scan's settings, shared by every file.
#[derive(Debug)]
pub struct Scan<'a> {
    /// What to collect.
    pub mode: Mode,
    /// The patterns and filters.
    pub query: &'a Query,
    /// Lines without one of these literals are skipped unparsed.
    pub pre: &'a Prefilters,
    /// Characters of text kept per row.
    pub width: usize,
    /// `--from-line`, 0 when unset.
    pub lo: u64,
    /// `--to-line`, 0 when unset.
    pub hi: u64,
    /// Characters of time shown.
    pub tslen: usize,
    /// `--since` as a clock key, "" when unset.
    pub since: &'a str,
    /// `--until` as a clock key, "" when unset.
    pub until: &'a str,
    /// The output format.
    pub format: Format,
    /// The zone plain output shows times in.
    pub local: &'a TimeZone,
    /// Shown names by path.
    pub labels: &'a HashMap<String, String>,
    /// This session's calls still awaiting a result; records holding one
    /// are skipped.
    pub pending: &'a HashSet<String>,
}

/// One thing a scan found.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Found {
    /// A row.
    Row(Row),
    /// A day, for `when`; a kind, for `records`.
    Key(String),
}

impl Scan<'_> {
    /// Whether the transcript at `path` can hold a record at or after
    /// `--since`: a record is written after its own timestamp, so a file last
    /// modified before the bound holds none. A day of slack covers clocks
    /// that disagree.
    fn may_reach_since(&self, path: &str) -> bool {
        if self.since.is_empty() {
            return true;
        }
        let modified = fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| jiff::Timestamp::try_from(t).ok())
            .and_then(|t| t.checked_add(jiff::SignedDuration::from_hours(24)).ok());
        modified.is_none_or(|t| clock::key_of(t).as_str() >= self.since)
    }

    /// Every hit in the transcript at `path`; none when it cannot be read.
    #[must_use]
    pub fn file(&self, source: &Source) -> Vec<Found> {
        let path = source.path.as_str();
        let Ok(blob) = source.read() else {
            return Vec::new();
        };
        let base = self.labels.get(path).cloned().unwrap_or_else(|| {
            Path::new(path)
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
        });
        let verb = match self.mode {
            Mode::Verb(v) => Some(v),
            Mode::When => Some(Verb::Heard),
            Mode::Records | Mode::Kinds => None,
        };
        let harness = source.harness;
        let markers = verb.map(|v| type_markers(&harness.raw_types(v.types())));
        let reader = source.reader();
        let mut names = Classifier::new();
        let mut hits = Vec::new();
        let mut latest = Latest::new(harness.lines.stamp);
        for c in candidates(&blob, self.pre.of(harness)) {
            if self.lo != 0 && c.line < self.lo {
                continue;
            }
            if self.hi != 0 && c.line > self.hi {
                break;
            }
            if markers
                .as_ref()
                .is_some_and(|m| !m.iter().any(|f| f.find(c.raw).is_some()))
            {
                continue;
            }
            let Ok(rec) = reader.parse(c.raw) else {
                continue;
            };
            if !rec.is_object() {
                continue;
            }
            let ty = rec.get("type").and_then(Value::as_str);
            if verb.is_some_and(|v| !ty.is_some_and(|t| v.types().contains(&t))) {
                continue;
            }
            if !self.pending.is_empty()
                && ty == Some("assistant")
                && pending::calls_in(&rec)
                    .iter()
                    .any(|id| self.pending.contains(id))
            {
                continue;
            }
            let mut name = names.name(&rec).into_owned();
            if name == "file" && follows_compaction(&blob, c.at) {
                "reread_file".clone_into(&mut name);
            }
            if verb.is_some_and(|v| !v.kinds().contains(&name.as_str())) {
                continue;
            }
            let own = rec.get("timestamp").and_then(Value::as_str).unwrap_or("");
            let ts = latest.or(own, &blob, c.at);
            if !(self.since.is_empty() && self.until.is_empty()) {
                let when = clock::key(ts);
                if (!self.since.is_empty() && when.as_str() < self.since)
                    || (!self.until.is_empty() && when.as_str() >= self.until)
                {
                    continue;
                }
            }
            self.collect(&rec, name, ts, &base, c.line, &mut hits);
        }
        hits
    }

    /// What the mode takes from one record that passed every filter.
    fn collect(
        &self,
        rec: &Value,
        name: String,
        ts: &str,
        base: &str,
        line: u64,
        hits: &mut Vec<Found>,
    ) {
        let shown = || clock::show(ts, self.tslen, self.format != Format::Plain, self.local);
        match self.mode {
            Mode::Kinds => hits.push(Found::Key(name)),
            Mode::Records => {
                if !self.query.kinds.as_ref().is_none_or(|k| k.matches(&name)) {
                    return;
                }
                let body = kinds::text(rec);
                if !self.query.patterns.keeps(&body) {
                    return;
                }
                let whole = || abbreviate(&body, &format!("{base}:{line}"), None, BUDGET);
                let text = match self.format {
                    Format::Json | Format::Toon => whole(),
                    Format::Tsv => cut(&whole(), self.width),
                    Format::Plain => cut(&body, self.width),
                };
                hits.push(Found::Row(Row::new(base, line, vec![shown(), name, text])));
            }
            Mode::When => {
                // Counted by local day, the date plain output shows.
                let n = Verb::Heard.hits(rec, self.query).len();
                if n > 0 {
                    let day = clock::show(ts, 10, false, self.local);
                    hits.extend(std::iter::repeat_n(Found::Key(day), n));
                }
            }
            Mode::Verb(v) => {
                for hit in v.hits(rec, self.query) {
                    let text = cut(&hit.text, self.width);
                    let text = if hit.label.is_empty() {
                        text
                    } else {
                        format!("{} {text}", field(&format!("[{}]", hit.label)))
                    };
                    let mut rest = vec![shown(), hit.role];
                    if v.is_call() {
                        rest.push(hit.tool);
                    }
                    rest.push(text);
                    hits.push(Found::Row(Row::new(base, line, rest)));
                }
            }
        }
    }

    /// Every hit in `files`, scanned on `jobs` threads, in no set order.
    #[must_use]
    pub fn run(&self, files: &[Source], jobs: usize) -> Vec<Found> {
        let recent: Vec<&Source> = files
            .iter()
            .filter(|f| self.may_reach_since(&f.path))
            .collect();
        let files = recent.as_slice();
        if jobs <= 1 || files.len() <= 1 {
            return files.iter().flat_map(|f| self.file(f)).collect();
        }
        // Biggest first: sizes span over 100x, and a big file drawn last
        // would run alone at the end.
        let mut order: Vec<(u64, &Source)> = files
            .iter()
            .map(|&f| (fs::metadata(&f.path).map_or(0, |m| m.len()), f))
            .collect();
        order.sort_by_key(|&(n, _)| std::cmp::Reverse(n));
        let next = AtomicUsize::new(0);
        let out = Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..jobs.min(files.len()) {
                s.spawn(|| {
                    let mut mine = Vec::new();
                    while let Some(&(_, f)) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
                        mine.extend(self.file(f));
                    }
                    out.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .extend(mine);
                });
            }
        });
        out.into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The calls this session still awaits, read from its own transcript among
/// `files`; empty outside a session.
#[must_use]
pub fn pending_here(files: &[Source], here: &[(&'static Harness, String)]) -> HashSet<String> {
    let own = |f: &Source| {
        here.iter()
            .any(|(h, id)| *h == f.harness && f.is_session(id))
    };
    files
        .iter()
        .filter(|f| own(f))
        .flat_map(pending::pending_calls)
        .collect()
}

/// The `tx: no transcripts under ...` message.
#[must_use]
pub fn no_transcripts(roots: &[Root], session: &SessionFilter) -> String {
    let places: Vec<&str> = roots.iter().map(|r| r.path.as_str()).collect();
    let mut msg = format!("no transcripts under {}", places.join(", "));
    if session.is_active() {
        msg.push_str(" matching the -s/--exclude-session filter");
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn labels_are_names_unless_shared() {
        let p = paths(&["/r/a/x.jsonl", "/r/b/x.jsonl", "/r/a/y.jsonl"]);
        let p: Vec<Source> = p.into_iter().map(Source::named).collect();
        let l = labels(&p);
        assert_eq!(l["/r/a/x.jsonl"], "a/x.jsonl");
        assert_eq!(l["/r/b/x.jsonl"], "b/x.jsonl");
        assert_eq!(l["/r/a/y.jsonl"], "y.jsonl");
    }

    #[test]
    fn session_matches_name_or_any_directory() {
        let f = session_filter(["abc"], [""; 0]);
        assert!(f.matches("/p/abc-1/subagents/agent-9.jsonl"));
        assert!(f.matches("/p/x/abc.jsonl"));
        assert!(!f.matches("/p/x/def.jsonl"));
        assert!(!f.included("agent-9.jsonl"));
    }

    #[test]
    fn discover_skips_subagents_unless_asked_or_named() {
        let dir = tempfile::tempdir().unwrap();
        let root = Root {
            path: dir.path().to_string_lossy().into_owned(),
            harness: None,
        };
        let sub = dir.path().join("proj/s1/subagents");
        fs::create_dir_all(&sub).unwrap();
        fs::write(dir.path().join("proj/s1.jsonl"), "").unwrap();
        fs::write(sub.join("agent-a.jsonl"), "").unwrap();
        fs::write(dir.path().join("proj/notes.txt"), "").unwrap();
        let env: HashMap<String, String> = HashMap::new();
        let none = session_filter([""; 0], [""; 0]);
        let found = |s: &SessionFilter, all: bool| {
            let found = discover(std::slice::from_ref(&root), s, all, None, &env).unwrap();
            let mut names: Vec<String> = found
                .iter()
                .map(|p| p.path.rsplit('/').next().unwrap().to_owned())
                .collect();
            names.sort();
            names
        };
        assert_eq!(found(&none, false), ["s1.jsonl"]);
        assert_eq!(found(&none, true), ["agent-a.jsonl", "s1.jsonl"]);
        assert_eq!(found(&session_filter(["s1"], [""; 0]), false), ["s1.jsonl"]);
        assert_eq!(
            found(&session_filter(["agent-a"], [""; 0]), false),
            ["agent-a.jsonl"]
        );
    }
}

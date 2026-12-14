//! Where transcripts come from: one [`Harness`] per coding agent.
//!
//! The rest of tx reads one record shape, Claude Code's. A harness says where
//! its transcripts are, which raw lines can matter to a scan, and how one of
//! its lines reads as a record of that shape. Supporting another agent is one
//! module here and one entry in [`ALL`]; no verb, filter or report changes.

pub mod antigravity;
#[cfg(test)]
mod check;
pub mod claude;
pub mod codex;
pub mod shape;

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::error::Result;
use crate::paths::{Env, LocalPath, RecordedPath};
use crate::shell::Shell;

/// Turns one harness's records into the shape tx reads.
///
/// Each line reads on its own: a scan parses only the lines it wants, and
/// `cite` only one.
pub trait Translate {
    /// `step`, one parsed line, as a record of Claude Code's shape.
    fn record(&self, step: Map<String, Value>) -> Value;
}

/// What a walk for transcripts finds a directory to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dir {
    /// A directory like any other: its files are looked at and its
    /// subdirectories walked.
    Plain,
    /// One whole session: its transcript, if it has one, and nothing else
    /// in or under it.
    Session(Option<LocalPath>),
}

/// What a transcript says of itself where it opens. Read once for each
/// transcript, and only when something asks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Opening {
    /// The directory its conversation started in, when it says.
    pub started: Option<RecordedPath>,
    /// The ids of the conversations it was dispatched under as an agent,
    /// nearest last; none when it is no agent's.
    pub above: Vec<String>,
}

/// What says where a harness's conversations started.
pub enum Started {
    /// Each transcript, where it opens: its [`Opening::started`].
    Itself,
    /// A record kept apart from the transcript.
    Recorded {
        /// The record that says where the conversation of the transcript
        /// at a path started, and the conversation's key in it; `None`
        /// when nothing records it.
        entry: fn(&LocalPath) -> Option<(LocalPath, String)>,
        /// Every conversation the record at a place lists, with the
        /// directories it started in. Read once for all it lists.
        read: fn(&LocalPath) -> HashMap<String, Vec<RecordedPath>>,
    },
}

/// Where a harness's conversations started, and what tells.
pub struct Launch {
    /// What says where a conversation started.
    pub started: Started,
    /// How the harness names a transcript's folder for the directory its
    /// conversation started in; `None` when it does not. Such a name can
    /// decide a `--cwd` without the record.
    pub folders: Option<Folders>,
}

/// How a harness names a transcript's folder for the one directory its
/// conversation started in.
pub struct Folders {
    /// The name of the folder of the transcript at a path.
    pub of: fn(&str) -> String,
    /// Whether a directory's name is one of these, with nothing lost from
    /// the directory it stands for that [`Self::names`] needs.
    pub decides: fn(&str) -> bool,
    /// A regex over these names that the name of every directory a `--cwd`
    /// glob selects matches.
    ///
    /// # Errors
    ///
    /// When the regex exceeds the `regex` crate's size limit.
    pub names: fn(&str) -> Result<Regex>,
}

/// What a harness's raw lines hold: literals that let a scan pass over a
/// line unparsed. Each is a promise about every line the harness writes,
/// kept to by the tests in `check`.
pub struct Lines {
    /// A literal in the first line of every transcript of this harness and
    /// of no other's; `None` when its transcripts open no way of their own.
    pub opens: Option<&'static [u8]>,
    /// The key of a record's own time, as a raw line holds it.
    pub stamp: &'static [u8],
    /// The raw `type` behind each record type tx reads, as
    /// `(tx's, the harness's)`; empty when they are the same.
    pub types: &'static [(&'static str, &'static str)],
    /// A literal in every raw line that holds a tool call.
    pub call: &'static [u8],
    /// A literal in every raw line whose record points at a file attached
    /// to a prompt and kept outside the transcript; `None` when attached
    /// text is in the transcript. A pattern cannot rule such a line out by
    /// its bytes.
    pub attached: Option<&'static [u8]>,
    /// A literal in every raw line that sets, in a `model` field once
    /// read, the model of the turns after it; `None` when each turn names
    /// its own.
    pub model: Option<&'static [u8]>,
    /// Literals, one of which is in every raw line holding a tool call or
    /// a result.
    pub tooling: &'static [&'static [u8]],
    /// Literals, one of which is in every raw line a span must read before
    /// its first line, to name the calls its results answer.
    pub before_span: &'static [&'static [u8]],
}

/// How a harness's own tools lay out their input and their result. A tool
/// is known by its name alone, so no two harnesses may give one name two
/// layouts.
pub struct Tools {
    /// Its shell-like tools, by name.
    pub shells: &'static [(&'static str, &'static Shell)],
    /// The names of its file-reading tools: those [`Self::read`] reads.
    pub readers: &'static [&'static str],
    /// What a call to its file-reading tool reads, given the tool's name
    /// and input, with the path as the input has it; `None` for any other
    /// tool.
    pub read: fn(&str, &Map<String, Value>) -> Option<crate::reads::Read<String>>,
}

/// One agent's transcripts: where they are and how they read.
pub struct Harness {
    /// The name `--harness` takes.
    pub name: &'static str,
    /// The environment variable holding the id of the session tx runs in.
    pub session_var: &'static str,
    /// The directories searched when no `--root` is given.
    pub roots: fn(&dyn Env) -> Vec<String>,
    /// Whether a transcript at this path is laid out this harness's way.
    pub owns: fn(&str) -> bool,
    /// What the directory at a path is, given its subdirectories' names.
    pub dir: fn(&LocalPath, &[String]) -> Dir,
    /// A transcript's path as if it were one file named for its session:
    /// what it is shown and cited as.
    pub logical: fn(&str) -> Cow<'_, str>,
    /// What its raw lines hold, for reading only those that can matter.
    pub lines: Lines,
    /// Where its conversations started.
    pub launch: Launch,
    /// How its own tools lay out what they take and give.
    pub tools: Tools,
    /// The records it keeps for itself that tx has no name for, by the
    /// type each has once read, with what each holds: what `tx records`
    /// says of them.
    pub kinds: &'static [(&'static str, &'static str)],
    /// What the transcript at a path says of itself where it opens.
    pub opening: fn(&LocalPath) -> Opening,
    /// A translator for a transcript; `None` when its records are read as
    /// they are.
    pub translator: fn(&Source) -> Option<Box<dyn Translate>>,
}

/// A place transcripts are looked for.
#[derive(Clone)]
pub struct Root {
    /// The directory, or one transcript, as it was named: `~` and a
    /// relative path are not yet resolved.
    pub path: String,
    /// The harness that keeps its transcripts there; `None` for a place
    /// the user named, where each transcript's layout tells.
    pub harness: Option<&'static Harness>,
}

impl Root {
    /// What `dir`, in this place and with subdirectories `subdirs`, is.
    #[must_use]
    pub fn dir(&self, dir: &LocalPath, subdirs: &[String]) -> Dir {
        self.harness
            .map_or_else(|| self::dir(dir, subdirs), |h| (h.dir)(dir, subdirs))
    }
}

/// A transcript, and the harness that reads it.
///
/// Whose a transcript is is settled once, where it is found, and travels
/// with it: nothing later reads it back off the path.
#[derive(Clone)]
pub struct Source {
    /// Where the transcript is.
    pub path: LocalPath,
    /// The harness that reads it.
    pub harness: &'static Harness,
    /// What it says of itself where it opens, once read.
    opening: OnceLock<Opening>,
}

impl Source {
    /// The transcript at `path`, read by `harness`.
    #[must_use]
    pub fn of(harness: &'static Harness, path: LocalPath) -> Self {
        Self {
            path,
            harness,
            opening: OnceLock::new(),
        }
    }

    /// What it says of itself where it opens.
    pub fn opening(&self) -> &Opening {
        self.opening
            .get_or_init(|| (self.harness.opening)(&self.path))
    }

    /// The transcript at `path`, found under `root`: its harness is the
    /// one that keeps its transcripts there, else the one whose layout the
    /// path has.
    #[must_use]
    pub fn under(root: &Root, path: LocalPath) -> Self {
        let harness = root.harness.unwrap_or_else(|| Harness::of(&path));
        Self::of(harness, path)
    }

    /// The transcript at `path`, named by the user: its harness is the one
    /// whose layout the path has.
    #[must_use]
    pub fn named(path: LocalPath) -> Self {
        Self::of(Harness::of(&path), path)
    }

    /// Its lines, as written before any compression.
    ///
    /// # Errors
    ///
    /// A file that cannot be read, or is not what its name says.
    pub fn read(&self) -> io::Result<Vec<u8>> {
        let mut blob = Vec::new();
        open(&self.path)?.read_to_end(&mut blob)?;
        Ok(blob)
    }

    /// A reader for its lines.
    #[must_use]
    pub fn reader(&self) -> Reader {
        Reader((self.harness.translator)(self))
    }

    /// Its path as if it were one file named for its session: what it is
    /// shown and cited as.
    #[must_use]
    pub fn logical(&self) -> Cow<'_, str> {
        (self.harness.logical)(self.path.as_str())
    }

    /// Whether it is the transcript of the session `id`: every harness
    /// ends a transcript's name, as [`Self::logical`] gives it, with its
    /// session's id.
    #[must_use]
    pub fn is_session(&self, id: &str) -> bool {
        let shown = self.logical();
        let name = shown.rsplit('/').next().unwrap_or("");
        !id.is_empty()
            && name
                .strip_suffix(TRANSCRIPT)
                .and_then(|stem| stem.strip_suffix(id))
                .is_some_and(|before| before.is_empty() || before.ends_with('-'))
    }
}

/// Harnesses are told apart by name: each is one static.
impl PartialEq for Harness {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

/// Every harness.
pub static ALL: [&Harness; 3] = [&claude::HARNESS, &antigravity::HARNESS, &codex::HARNESS];

/// The harness that reads a transcript no harness owns: one handed to tx
/// from outside any harness's own directories, in the record shape tx reads.
pub static DEFAULT: &Harness = &claude::HARNESS;

impl Harness {
    /// The harness of a transcript found nowhere a harness keeps its own:
    /// the one whose layout `path` has, else the one whose way of opening a
    /// transcript its first line has, else [`DEFAULT`].
    fn of(path: &LocalPath) -> &'static Self {
        let laid_out = ALL.into_iter().find(|h| (h.owns)(path.as_str()));
        laid_out
            .or_else(|| {
                let first = first_line(path)?;
                ALL.into_iter()
                    .find(|h| h.lines.opens.is_some_and(|o| holds(&first, &[o])))
            })
            .unwrap_or(DEFAULT)
    }

    /// The raw `type` values behind the record types `wanted`.
    #[must_use]
    pub fn raw_types(&self, wanted: &[&'static str]) -> Vec<&'static str> {
        if self.lines.types.is_empty() {
            return wanted.to_vec();
        }
        self.lines
            .types
            .iter()
            .filter(|(ours, _)| wanted.contains(ours))
            .map(|&(_, raw)| raw)
            .collect()
    }
}

/// Reads one transcript's lines as records.
pub struct Reader(Option<Box<dyn Translate>>);

impl Reader {
    /// The record on the line `raw`.
    ///
    /// # Errors
    ///
    /// A line that is not JSON.
    pub fn parse(&self, raw: &[u8]) -> serde_json::Result<Value> {
        Ok(match (serde_json::from_slice(raw)?, &self.0) {
            (Value::Object(step), Some(t)) => t.record(step),
            (rec, _) => rec,
        })
    }
}

/// How a transcript's name ends when it is kept compressed.
pub const COMPRESSED: &str = ".zst";
/// How a transcript's name ends, but for [`COMPRESSED`].
pub const TRANSCRIPT: &str = ".jsonl";

/// Whether a file of this name is a transcript.
#[must_use]
pub fn transcript(name: &str) -> bool {
    name.strip_suffix(COMPRESSED)
        .unwrap_or(name)
        .ends_with(TRANSCRIPT)
}

/// The bytes of the file at `path`, decompressed when its name says it is
/// kept [`COMPRESSED`].
fn open(path: &LocalPath) -> io::Result<Box<dyn Read>> {
    let file = path.open()?;
    if !path.name().ends_with(COMPRESSED) {
        return Ok(Box::new(file));
    }
    let plain = ruzstd::decoding::StreamingDecoder::new(file).map_err(io::Error::other)?;
    Ok(Box::new(plain))
}

/// The first line of the transcript at `path`; `None` when it cannot be
/// read.
#[must_use]
pub fn first_line(path: &LocalPath) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    BufReader::new(open(path).ok()?)
        .read_until(b'\n', &mut line)
        .ok()?;
    Some(line)
}

/// The tools that do what the tool `name` does under another harness, it
/// among them: each harness's shell is one tool under several names, and
/// so is each one's file reader. None for any other tool.
#[must_use]
pub fn alike(name: &str) -> Vec<&'static str> {
    let shells = ALL.iter().flat_map(|h| h.tools.shells).map(|(n, _)| *n);
    let readers = ALL.iter().flat_map(|h| h.tools.readers).copied();
    let classes: [Vec<&str>; 2] = [shells.collect(), readers.collect()];
    let class = classes.into_iter().find(|class| class.contains(&name));
    class.unwrap_or_default()
}

/// The harness `--harness name` selects.
#[must_use]
pub fn named(name: &str) -> Option<&'static Harness> {
    ALL.into_iter().find(|h| h.name == name)
}

/// The names [`named`] takes, for an error message.
#[must_use]
pub fn names() -> String {
    ALL.map(|h| h.name).join(", ")
}

/// Each harness tx runs in a session of, with that session's id: every one
/// whose [`Harness::session_var`] is set.
///
/// An agent gives the variable to the commands it runs, and they pass it
/// on. So an agent started from another's session has both, and nothing in
/// the environment says which is the nearer.
#[must_use]
pub fn here(env: &impl Env) -> Vec<(&'static Harness, String)> {
    ALL.into_iter()
        .filter_map(|h| Some((h, env.var(h.session_var).filter(|id| !id.is_empty())?)))
        .collect()
}

/// What `dir`, whose subdirectories are `subdirs`, is: a session of the
/// first harness that takes it for one, else plain.
#[must_use]
pub fn dir(dir: &LocalPath, subdirs: &[String]) -> Dir {
    ALL.into_iter()
        .map(|s| (s.dir)(dir, subdirs))
        .find(|found| *found != Dir::Plain)
        .unwrap_or(Dir::Plain)
}

/// Whether one of `literals` is in the raw line.
#[must_use]
pub fn holds(raw: &[u8], literals: &[&[u8]]) -> bool {
    literals
        .iter()
        .any(|l| memchr::memmem::find(raw, l).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::tests::at;

    #[test]
    fn a_transcript_kept_elsewhere_is_known_by_how_it_opens() {
        let dir = tempfile::tempdir().unwrap();
        let kept = |name: &str, first: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("{first}\n")).unwrap();
            Source::named(at(path)).harness.name
        };
        let meta = r#"{"timestamp":"t","type":"session_meta","payload":{"id":"7ead"}}"#;
        assert_eq!(kept("copied.jsonl", meta), "codex");
        assert_eq!(kept("other.jsonl", r#"{"type":"user"}"#), "claude");
        assert_eq!(Source::named(at("/nowhere/x.jsonl")).harness.name, "claude");
    }

    #[rstest::rstest]
    #[case::claude("/p/-w/4d74.jsonl", "4d74", true)]
    #[case::antigravity(
        "/h/brain/4d74/.system_generated/logs/transcript_full.jsonl",
        "4d74",
        true
    )]
    #[case::codex("/s/rollout-2026-12-12T21-29-43-4d74.jsonl", "4d74", true)]
    #[case::codex_kept_compressed("/s/rollout-2026-12-12T21-29-43-4d74.jsonl.zst", "4d74", true)]
    #[case::another("/p/-w/4d74.jsonl", "d74", false)]
    #[case::an_agent_of_it("/p/-w/4d74/subagents/agent-9.jsonl", "4d74", false)]
    #[case::no_session("/p/-w/4d74.jsonl", "", false)]
    fn a_transcript_is_its_sessions(#[case] path: &str, #[case] id: &str, #[case] want: bool) {
        assert_eq!(Source::named(at(path)).is_session(id), want);
    }

    #[test]
    fn harnesses_are_told_apart_by_name() {
        assert!(ALL.contains(&&codex::HARNESS));
        assert!(codex::HARNESS != claude::HARNESS);
        let mut names: Vec<&str> = ALL.map(|h| h.name).to_vec();
        names.dedup();
        assert_eq!(names.len(), ALL.len());
    }

    #[test]
    fn a_path_names_its_harness() {
        let agy = "/h/.gemini/antigravity/brain/4d74/.system_generated/logs/transcript_full.jsonl";
        let logical = |path: &str| Source::named(at(path)).logical().into_owned();
        let same = |path: &str| at(path).to_string();
        assert_eq!(Harness::of(&at(agy)).name, "antigravity");
        assert_eq!(
            logical(agy),
            same("/h/.gemini/antigravity/brain/4d74.jsonl")
        );
        let claude = "/h/.claude/projects/-w/4d74.jsonl";
        assert_eq!(Harness::of(&at(claude)).name, "claude");
        assert_eq!(logical(claude), same(claude));
        let codex = "/h/.codex/sessions/2026/12/12/rollout-2026-12-12T21-29-43-4d74.jsonl";
        assert_eq!(Harness::of(&at(codex)).name, "codex");
        assert_eq!(logical(codex), same(codex));
    }

    #[test]
    fn harnesses_by_name() {
        assert_eq!(named("antigravity").map(|h| h.name), Some("antigravity"));
        assert_eq!(named("codex").map(|h| h.name), Some("codex"));
        assert!(named("pi").is_none());
        assert_eq!(names(), "claude, antigravity, codex");
    }

    #[test]
    fn raw_types_follow_the_table() {
        let wanted = ["user", "queue-operation"];
        assert_eq!(claude::HARNESS.raw_types(&wanted), wanted);
        assert_eq!(antigravity::HARNESS.raw_types(&wanted), ["USER_INPUT"]);
        assert_eq!(codex::HARNESS.raw_types(&wanted), ["message", "compacted"]);
    }
}

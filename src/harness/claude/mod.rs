//! Claude Code: one `<session>.jsonl` per conversation under a folder per
//! project, in the record shape tx reads as it is.
//!
//! A conversation's folder is named for the directory it started in (see
//! [`layout`]), and its subagents' transcripts are in a directory of its
//! own beside its main one.

pub mod layout;

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Read as _;
use std::sync::LazyLock;

use regex::bytes::Regex;
use serde_json::{Map, Value};

use self::layout::NAME_MAX;
use super::{Dir, Folders, Harness, Launch, Lines, Opening, Started, Tools};
use crate::glob::folder_regex;
use crate::paths::{LocalPath, RecordedPath, join};
use crate::shell::{self, Shell, Syntax};
use crate::{encode, reads};

/// The directory beneath a conversation that holds its subagents.
pub const SUBAGENT_DIR: &str = "subagents";

/// Bytes read at a time while looking for the first `cwd`.
pub const CHUNK: usize = 1 << 16;

/// Claude Code's transcripts.
pub static HARNESS: Harness = Harness {
    name: "claude",
    session_var: "CLAUDE_CODE_SESSION_ID",
    roots: |env| vec![layout::projects_dir(&env)],
    // No path is Claude Code's by its shape: it is [`super::DEFAULT`], which
    // reads whatever no harness owns.
    owns: |_| false,
    dir: |_, _| Dir::Plain,
    logical: |path| Cow::Borrowed(path),
    lines: Lines {
        opens: None,
        // Inside a string the quotes are escaped, so text that quotes a record
        // never matches.
        stamp: br#""timestamp":""#,
        types: &[],
        call: br#""tool_use""#,
        attached: None,
        model: None,
        tooling: &[br#""tool_"#],
        // Calls, and the compaction chain a file read back in descends from.
        // Exact pairs: a bare `file` token is in every Read result, the
        // costliest records to parse.
        before_span: &[
            br#""tool_use""#,
            br#""isCompactSummary":true"#,
            br#""isCompactSummary": true"#,
            br#""type":"file""#,
            br#""type": "file""#,
        ],
    },
    launch: Launch {
        // An agent's transcript started where its session's did, and that
        // one transcript records one conversation, so it needs no key.
        started: Started::Recorded {
            entry: |path| Some((recorded(path), String::new())),
            read: |main| HashMap::from([(String::new(), first_cwd(main).into_iter().collect())]),
        },
        folders: Some(Folders {
            of: |path| folder_and_main(path).0,
            decides: decidable,
            names: folder_regex,
        }),
    },
    tools: Tools {
        shells: &[
            ("Bash", &BASH),
            // Runs its command in Bash and returns at once, so its result
            // holds no status and none of the output.
            ("Monitor", &BASH),
            ("PowerShell", &POWERSHELL),
        ],
        readers: &["Read"],
        read,
    },
    kinds: &[],
    opening: |path| Opening {
        started: None,
        above: above(path.as_str()),
    },
    translator: |_| None,
};

/// Claude Code's built-in Bash tool.
pub static BASH: Shell = Shell {
    command: "command",
    cwd: None,
    exit: shell::exit_lead,
    syntax: Syntax::Posix,
};

/// Claude Code's built-in PowerShell tool, which it has on Windows beside
/// [`BASH`].
pub static POWERSHELL: Shell = Shell {
    command: "command",
    cwd: None,
    exit: shell::exit_lead,
    syntax: Syntax::PowerShell,
};

/// What a call to Read reads: `offset` and `limit` are a first line and a
/// count, and `pages` is for a PDF.
fn read(name: &str, input: &Map<String, Value>) -> Option<reads::Read<String>> {
    if name != "Read" {
        return None;
    }
    let (mut start, mut end, mut via) = (None, None, name.to_owned());
    if let Some(pages) = input.get("pages").filter(|v| reads::truthy(v)) {
        via = format!("Read pages={}", encode::text(pages));
    } else {
        let limit = reads::nonzero(input.get("limit"));
        start = reads::nonzero(input.get("offset")).or(limit.map(|_| 1));
        end = limit.map(|l| start.unwrap_or(1).saturating_add(l).saturating_sub(1));
    }
    Some(reads::Read {
        path: reads::str_or_empty(input, "file_path"),
        start,
        end,
        via,
    })
}

/// The session that dispatched the agent whose transcript is at `path`: the
/// one whose directory holds a [`SUBAGENT_DIR`] the transcript is under.
fn above(path: &str) -> Vec<String> {
    let parts: Vec<&str> = path.split('/').collect();
    let agents = parts.iter().rposition(|p| *p == SUBAGENT_DIR);
    agents
        .filter(|&i| i > 0)
        .map(|i| parts[i - 1].to_owned())
        .into_iter()
        .collect()
}

static CWD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?-u)"cwd"\s*:\s*"((?:[^"\\]|\\.)*)""#)
        .unwrap_or_else(|e| unreachable!("constant pattern: {e}"))
});

/// The absolute path a JSON string body holds.
fn decode(body: &[u8]) -> Option<RecordedPath> {
    let mut quoted = Vec::with_capacity(body.len() + 2);
    quoted.push(b'"');
    quoted.extend_from_slice(body);
    quoted.push(b'"');
    let s: String = serde_json::from_slice(&quoted).ok()?;
    RecordedPath::read(&s, None)
}

/// The first `cwd` a transcript records, read only as far as it.
/// `None` when there is none, or it cannot be read or decoded.
#[must_use]
pub fn first_cwd(path: &LocalPath) -> Option<RecordedPath> {
    let mut fh = path.open().ok()?;
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let before = buf.len();
        (&mut fh).take(CHUNK as u64).read_to_end(&mut buf).ok()?;
        if buf.len() == before {
            return None;
        }
        if let Some(m) = CWD.captures(&buf) {
            return decode(m.get(1)?.as_bytes());
        }
        // Keep a tail long enough to hold a key split across chunks.
        if buf.len() > CHUNK {
            buf.drain(..buf.len() - CHUNK);
        }
    }
}

/// (project folder name, the conversation's main transcript) for `path`.
#[must_use]
pub fn folder_and_main(path: &str) -> (String, String) {
    let parts: Vec<&str> = path.split('/').collect();
    if let Some(i) = parts.iter().rposition(|p| *p == SUBAGENT_DIR)
        && i > 1
    {
        let folder_dir = parts[..i - 1].join("/");
        let main = join(&folder_dir, &format!("{}.jsonl", parts[i - 1]));
        return (parts[i - 2].to_owned(), main);
    }
    let folder = if parts.len() > 1 {
        parts[parts.len() - 2]
    } else {
        ""
    };
    (folder.to_owned(), path.to_owned())
}

/// Whether folder `name` is a converted path short enough to test.
///
/// One like `C--work` is taken for a path only on Windows: elsewhere it can
/// only be a name the user chose, or a folder copied from Windows.
#[must_use]
pub fn decidable(name: &str) -> bool {
    decidable_for(name, cfg!(windows))
}

fn decidable_for(name: &str, windows: bool) -> bool {
    let drive = || name.get(1..3) == Some("--") && name.as_bytes()[0].is_ascii_alphabetic();
    (name.starts_with('-') || (windows && drive())) && name.chars().count() <= NAME_MAX
}

/// Where the starting directory of the conversation of the transcript at
/// `path` is recorded: its main transcript, else the transcript itself.
fn recorded(path: &LocalPath) -> LocalPath {
    let (_, main) = folder_and_main(path.as_str());
    LocalPath::read(&main, None)
        .filter(LocalPath::is_file)
        .unwrap_or_else(|| path.clone())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rstest::rstest;

    use super::*;
    use crate::paths::tests::at;

    /// [`super::first_cwd`] as text.
    fn first_cwd(path: &std::path::Path) -> Option<String> {
        super::first_cwd(&at(path)).map(|dir| dir.to_string())
    }

    // --- first_cwd ---

    #[test]
    fn first_cwd_skips_bookkeeping_and_takes_the_first() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.jsonl");
        fs::write(
            &p,
            concat!(
                r#"{"type": "mode", "mode": "normal"}"#,
                "\n",
                r#"{"type": "user", "cwd": "/srv/app"}"#,
                "\n",
                r#"{"type": "user", "cwd": "/elsewhere"}"#,
                "\n",
            ),
        )
        .unwrap();
        assert_eq!(first_cwd(&p).as_deref(), Some("/srv/app"));
    }

    #[test]
    fn first_cwd_unescapes() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.jsonl");
        fs::write(
            &p,
            concat!(r#"{"cwd": "C:\\x \"q\" cafe"#, "\x5cu0301", "\"}\n"),
        )
        .unwrap();
        assert_eq!(first_cwd(&p).as_deref(), Some("C:/x \"q\" cafe\u{301}"));
    }

    #[test]
    fn first_cwd_past_and_across_a_chunk_boundary() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.jsonl");
        let pad = serde_json::json!({"type": "user", "message": "x".repeat(CHUNK * 2)});
        fs::write(&p, format!("{pad}\n{{\"cwd\": \"/deep\"}}\n")).unwrap();
        assert_eq!(first_cwd(&p).as_deref(), Some("/deep"));
        let mut head = b"{\"pad\":\"".to_vec();
        head.extend(std::iter::repeat_n(b'y', CHUNK - 12));
        head.extend_from_slice(b"\",\"cwd\":\"/split\"}\n");
        let key = head.windows(5).position(|w| w == b"\"cwd\"").unwrap();
        let val = head.windows(6).position(|w| w == b"/split").unwrap();
        assert!(key < CHUNK && CHUNK < val, "the key straddles the boundary");
        fs::write(&p, &head).unwrap();
        assert_eq!(first_cwd(&p).as_deref(), Some("/split"));
    }

    #[rstest]
    #[case::absent(b"{\"type\":\"mode\"}\n")]
    #[case::escape_json_lacks(b"{\"cwd\":\"\\x\"}\n")]
    fn first_cwd_none_when_absent_or_malformed(#[case] content: &[u8]) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.jsonl");
        fs::write(&p, content).unwrap();
        assert_eq!(first_cwd(&p), None);
    }

    #[test]
    fn first_cwd_none_when_unreadable() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(first_cwd(&d.path().join("missing.jsonl")), None);
    }

    #[test]
    fn first_cwd_ignores_a_cwd_inside_a_string() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.jsonl");
        let fake = serde_json::json!({"text": "echo {\"cwd\":\"/fake\"}"});
        fs::write(&p, format!("{fake}\n{{\"cwd\": \"/real\"}}\n")).unwrap();
        assert_eq!(first_cwd(&p).as_deref(), Some("/real"));
    }

    // --- folder_and_main, decidable ---

    #[rstest]
    #[case("/p/-srv-app/S.jsonl", ("-srv-app", "/p/-srv-app/S.jsonl"))]
    #[case("/p/-srv-app/S/subagents/agent-1.jsonl", ("-srv-app", "/p/-srv-app/S.jsonl"))]
    #[case("subagents/agent-1.jsonl", ("subagents", "subagents/agent-1.jsonl"))]
    #[case("t.jsonl", ("", "t.jsonl"))]
    fn folder_and_main_cases(#[case] path: &str, #[case] want: (&str, &str)) {
        let (folder, main) = folder_and_main(path);
        assert_eq!((folder.as_str(), main.as_str()), want);
    }

    #[rstest]
    #[case("-srv-app", true, true)]
    #[case::override_name("shared", false, false)]
    #[case::cut_and_hashed(&format!("-{}", "a".repeat(NAME_MAX)), false, false)]
    #[case::on_a_drive("C--work", false, true)]
    #[case::not_a_drive("CD--work", false, false)]
    #[case::short("C", false, false)]
    #[case::empty("", false, false)]
    fn decidable_cases(#[case] name: &str, #[case] posix: bool, #[case] windows: bool) {
        assert_eq!(decidable_for(name, false), posix);
        assert_eq!(decidable_for(name, true), windows);
    }
}

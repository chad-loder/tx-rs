//! The tool calls still awaiting their result at the end of a transcript.
//!
//! Inside a Claude Code session, the call running tx is already written as the
//! transcript's last record, before its command starts; parallel calls of the
//! same turn sit just before it. None has a result yet. A search leaves them
//! out, so tx never finds its own command line.

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

use crate::harness::Source;

/// Bytes read back from the end of a transcript; a turn's pending calls fit.
pub const TAIL: u64 = 1 << 18;

/// Ids of the tool calls after the transcript's last `user` record.
///
/// Reads only the file's last [`TAIL`] bytes. Attachments and the agent's
/// text and thinking may sit among the calls; a `user` record, a tool result
/// or a prompt, ends the turn's tail. A file that cannot be read has none.
#[must_use]
pub fn pending_calls(source: &Source) -> HashSet<String> {
    let Ok((tail, size)) = read_tail(Path::new(&source.path)) else {
        return HashSet::new();
    };
    // The first line may be cut mid-record when the read starts past byte 0.
    let skip = usize::from(size > TAIL);
    let mut ids = HashSet::new();
    // Read backward, a record's call ids must not depend on those before it.
    let reader = source.reader();
    let lines: Vec<&[u8]> = tail.split(|&b| b == b'\n').skip(skip).collect();
    for &raw in lines.iter().rev() {
        // ASCII whitespace here includes vertical tab and form feed.
        if raw.iter().all(|b| b" \t\n\r\x0b\x0c".contains(b)) {
            continue;
        }
        let Ok(rec) = reader.parse(raw) else {
            break;
        };
        let Some(obj) = rec.as_object() else {
            break;
        };
        match obj.get("type").and_then(Value::as_str) {
            Some("user") => break,
            Some("assistant") => ids.extend(calls_in(&rec)),
            _ => {}
        }
    }
    ids
}

/// The last [`TAIL`] bytes of `path`, and the file's size.
fn read_tail(path: &Path) -> std::io::Result<(Vec<u8>, u64)> {
    let mut fh = File::open(path)?;
    let size = fh.seek(SeekFrom::End(0))?;
    fh.seek(SeekFrom::Start(size.saturating_sub(TAIL)))?;
    let mut tail = Vec::new();
    fh.read_to_end(&mut tail)?;
    Ok((tail, size))
}

/// Ids of the tool calls in an assistant record, each as
/// [`crate::encode::text`] writes it: a string id as is, a missing one as
/// `None`.
#[must_use]
pub fn calls_in(rec: &Value) -> Vec<String> {
    let Some(content) = rec
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    content
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
        .map(|b| match b.get("id") {
            Some(Value::String(s)) => s.clone(),
            None | Some(Value::Null) => "None".to_owned(),
            Some(Value::Bool(true)) => "True".to_owned(),
            Some(Value::Bool(false)) => "False".to_owned(),
            Some(other) => other.to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;

    fn ts(minute: u32) -> String {
        format!("2026-10-01T10:{minute:02}:00.000Z")
    }

    fn user(minute: u32, text: &str) -> Value {
        json!({"type": "user", "timestamp": ts(minute), "cwd": "/work", "isSidechain": false,
               "message": {"role": "user", "content": text}})
    }

    fn call(minute: u32, tid: &str, name: &str, args: &Value, msg: &str) -> Value {
        json!({"type": "assistant", "timestamp": ts(minute), "cwd": "/work", "isSidechain": false,
               "message": {"id": msg, "role": "assistant", "model": "claude-opus-5-5",
                           "content": [{"type": "tool_use", "id": tid, "name": name,
                                        "input": args, "caller": {"type": "direct"}}]}})
    }

    fn result(minute: u32, tid: &str, content: &str) -> Value {
        json!({"type": "user", "timestamp": ts(minute), "cwd": "/work", "isSidechain": false,
               "message": {"role": "user", "content": [
                   {"tool_use_id": tid, "type": "tool_result", "content": content}]}})
    }

    fn said(minute: u32, text: &str) -> Value {
        json!({"type": "assistant", "timestamp": ts(minute), "cwd": "/work", "isSidechain": false,
               "message": {"id": "msg_9", "role": "assistant",
                           "content": [{"type": "text", "text": text}]}})
    }

    fn turn() -> Vec<Value> {
        vec![
            user(0, "find the deploy"),
            call(
                1,
                "t1",
                "Bash",
                &json!({"command": "grep deploy notes.md"}),
                "m1",
            ),
            result(2, "t1", "deploy: friday"),
            said(3, "checking history"),
            call(4, "t2", "Bash", &json!({"command": "tx ran deploy"}), "m2"), // running
            call(
                4,
                "t3",
                "Bash",
                &json!({"command": "tx heard deploy"}),
                "m3",
            ), // its parallel twin
        ]
    }

    fn write_jsonl(dir: &Path, records: &[Value]) -> PathBuf {
        let path = dir.join("s.jsonl");
        let mut text = String::new();
        for r in records {
            writeln!(text, "{r}").unwrap();
        }
        std::fs::write(&path, text).unwrap();
        path
    }

    fn set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|&s| s.to_owned()).collect()
    }

    #[test]
    fn pending_calls_are_those_after_the_last_user_record() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            pending_calls(&Source::named(
                write_jsonl(dir.path(), &turn()).to_string_lossy()
            )),
            set(&["t2", "t3"])
        );
    }

    #[test]
    fn a_finished_turn_has_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            pending_calls(&Source::named(
                write_jsonl(dir.path(), &turn()[..3]).to_string_lossy()
            )),
            set(&[])
        );
    }

    #[test]
    fn only_the_tail_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let t = turn();
        let big = [
            user(0, &"x".repeat(usize::try_from(TAIL).unwrap())),
            t[1].clone(),
            t[2].clone(),
            t[4].clone(),
        ];
        assert_eq!(
            pending_calls(&Source::named(
                write_jsonl(dir.path(), &big).to_string_lossy()
            )),
            set(&["t2"])
        );
    }

    #[test]
    fn a_missing_file_has_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            pending_calls(&Source::named(
                dir.path().join("gone.jsonl").to_string_lossy()
            )),
            set(&[])
        );
    }
}

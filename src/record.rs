//! The text a transcript record carries, wherever its type keeps it.
//!
//! Corpus trap: not every `user` record holds typed prose. Subagent hand-backs,
//! other sessions, skill bodies and harness events all arrive as `user`
//! records; [`sender`] tells them apart.

use std::borrow::Cow;

use serde_json::Value;

use crate::encode;
use crate::paths::RecordedPath;

/// Markers of harness text that arrives as a `user` record but is not the
/// user's. Text holding any of them anywhere is the harness's.
pub const INJECTED: [&str; 7] = [
    "<task-notification>",
    "SYSTEM NOTIFICATION - NOT USER INPUT",
    "This session is being continued from a previous conversation",
    "<fork-boilerplate>",
    "<command-name>",
    "<local-command-stdout>",
    "Caveat: The messages below were generated",
];

/// The prefix the harness puts before text relayed from another session.
const RELAYED: &str = "Another Claude session sent a message:";

/// Whether `text` holds any [`INJECTED`] marker.
#[must_use]
pub fn is_injected(text: &str) -> bool {
    INJECTED.iter().any(|m| text.contains(m))
}

/// Who a `user` record's text is from: `user`, `agent` (a subagent's
/// hand-back), `peer` (another Claude Code session), `skill` (a skill's body,
/// loaded on use) or `sys` (the harness).
///
/// The markers count only at the start of the text, so prose that quotes one
/// later stays `user`.
#[must_use]
pub fn sender(text: &str) -> &'static str {
    let lead = text.trim_start_matches(is_space);
    let lead = lead
        .strip_prefix(RELAYED)
        .map_or(lead, |rest| rest.trim_start_matches(is_space));
    if opens_tag(lead, "<agent-message") {
        "agent"
    } else if opens_tag(lead, "<cross-session-message") {
        "peer"
    } else if text.starts_with("Base directory for this skill: ") {
        "skill"
    } else if is_injected(text) {
        "sys"
    } else {
        "user"
    }
}

/// Whether `c` is whitespace in a search: Unicode whitespace plus the ASCII
/// information separators `\x1c` to `\x1f`.
pub(crate) fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// Whether `text` starts with `open` followed by a word boundary.
fn opens_tag(text: &str, open: &str) -> bool {
    text.strip_prefix(open).is_some_and(|rest| {
        !rest
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

/// The text and thinking of a user or assistant record, joined by spaces.
/// `message.content` may be a string or a list of blocks; any other value
/// comes back as JSON.
#[must_use]
pub fn body_message(rec: &Value) -> Option<Cow<'_, str>> {
    let content = rec.get("message")?.as_object()?.get("content")?;
    Some(match content {
        Value::Null => return None,
        Value::String(s) => Cow::Borrowed(s.as_str()),
        Value::Array(blocks) => {
            let parts: Vec<&str> = blocks
                .iter()
                .filter_map(|b| {
                    let key = match b.get("type")?.as_str()? {
                        "text" => "text",
                        "thinking" => "thinking",
                        _ => return None,
                    };
                    Some(b.get(key).and_then(Value::as_str).unwrap_or_default())
                })
                .collect();
            Cow::Owned(parts.join(" "))
        }
        other => Cow::Owned(encode::json_ascii(other)),
    })
}

/// User prose typed while the agent was working.
///
/// A message sent mid-turn can exist only here, text at the top level rather
/// than under `message`, with no matching `user` record.
///
/// Each is written twice, `enqueue` then `remove`; only the enqueue counts.
/// Harness events arrive the same way, and callers drop them with
/// [`is_injected`].
#[must_use]
pub fn body_queued(rec: &Value) -> Option<&str> {
    if rec.get("operation").and_then(Value::as_str) != Some("enqueue") {
        return None;
    }
    rec.get("content")?.as_str()
}

/// The attached file's own text, which sits two levels down. Any other
/// content comes back as JSON.
#[must_use]
pub fn body_attachment(rec: &Value) -> Cow<'_, str> {
    let content = rec.get("attachment").and_then(|a| a.get("content"));
    if let Some(text) = content
        .and_then(|c| c.get("file"))
        .and_then(|f| f.get("content"))
        .and_then(Value::as_str)
    {
        return Cow::Borrowed(text);
    }
    match content {
        Some(Value::String(s)) => Cow::Borrowed(s.as_str()),
        Some(other) => Cow::Owned(encode::json_ascii(other)),
        None => Cow::Borrowed("null"),
    }
}

/// Each file a record's message points at whose type says it is text: its
/// path and what it holds, when it can be read. Such a file was attached to
/// the prompt and is kept outside the transcript.
pub fn attached_text(rec: &Value) -> impl Iterator<Item = (&str, String)> {
    let content = rec.get("message").and_then(|m| m.get("content"));
    let blocks = content.and_then(Value::as_array).into_iter().flatten();
    blocks.filter_map(|b| {
        if b.get("type")?.as_str()? != "file" || !textual(b.get("media_type")?.as_str()?) {
            return None;
        }
        let path = b.get("path")?.as_str()?;
        let held = RecordedPath::read(path, None)?.local()?.bytes().ok()?;
        Some((path, String::from_utf8_lossy(&held).into_owned()))
    })
}

/// The `application/` media types that are text.
const TEXT_FORMATS: [&str; 8] = [
    "json",
    "xml",
    "javascript",
    "typescript",
    "yaml",
    "x-yaml",
    "toml",
    "x-sh",
];

/// Whether a media type names text: `text/*`, or a format written as text.
fn textual(media_type: &str) -> bool {
    let essence = media_type.split(';').next().unwrap_or("").trim();
    let essence = essence.to_ascii_lowercase();
    match essence.split_once('/') {
        Some(("text", _)) => true,
        Some(("application", sub)) => {
            TEXT_FORMATS.contains(&sub)
                || ["+json", "+xml", "+yaml"]
                    .iter()
                    .any(|end| sub.ends_with(end))
        }
        _ => false,
    }
}

/// Whether `rec` holds a file attached at the prompt, not one a harness event
/// carries.
#[must_use]
pub fn is_user_attachment(rec: &Value) -> bool {
    rec.get("attachment")
        .and_then(|a| a.get("type"))
        .and_then(Value::as_str)
        == Some("file")
        && !rec.get("isSidechain").is_some_and(truthy)
}

/// A `tool_result` block's content as text; it is a string or a list of
/// blocks.
#[must_use]
pub fn result_text(block: &Value) -> String {
    match block.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_object)
            .map(|b| match b.get("type").and_then(Value::as_str) {
                Some("text") => b
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                Some("tool_reference") => match b.get("tool_name") {
                    Some(v) if truthy(v) => encode::text(v).into_owned(),
                    _ => String::new(),
                },
                _ => format!(
                    "[{}]",
                    b.get("type").map_or(Cow::Borrowed("None"), encode::text)
                ),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Whether a JSON value counts as set: not null, false, zero, or empty.
#[must_use]
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    const HAND_BACK: &str = r#"<agent-message from="a1b2"> [Subagent hand-back] done"#;
    const RELAYED_HAND_BACK: &str =
        r#"Another Claude session sent a message: <agent-message from="a1b2"> done"#;
    const RELAYED_ON_ITS_OWN_LINE: &str =
        "Another Claude session sent a message:\n<agent-message from=\"a1b2\"> done";
    const PEER: &str = r#"<cross-session-message from="uds:/tmp/s.sock"> hello"#;
    const RELAYED_PEER: &str = r#"Another Claude session sent a message: <cross-session-message from="uds:/tmp/s.sock"> hello"#;
    const SKILL: &str = "Base directory for this skill: /w/skills/x\n\n# X";
    const HARNESS: &str = "<task-notification>finished</task-notification>";
    const QUOTED: &str =
        r#"the hand-back said: <agent-message from="a1b2"> [Subagent hand-back] done"#;

    #[rstest]
    #[case(HAND_BACK, "agent")]
    #[case(RELAYED_HAND_BACK, "agent")]
    #[case(RELAYED_ON_ITS_OWN_LINE, "agent")]
    #[case(PEER, "peer")]
    #[case(RELAYED_PEER, "peer")]
    #[case(SKILL, "skill")]
    #[case(HARNESS, "sys")]
    #[case("deploy the app", "user")]
    #[case(QUOTED, "user")]
    fn sender_of(#[case] text: &str, #[case] want: &str) {
        assert_eq!(sender(text), want);
    }

    #[test]
    fn tag_needs_a_word_boundary() {
        assert_eq!(sender("<agent-messages>"), "user");
    }

    #[rstest]
    #[case::string(json!({"message": {"content": "hi"}}), Some("hi"))]
    #[case::blocks(
        json!({"message": {"content": [
            {"type": "text", "text": "a"},
            {"type": "tool_use", "input": {}},
            {"type": "thinking", "thinking": "b"},
            {"type": "text", "text": null},
            "stray",
        ]}}),
        Some("a b ")
    )]
    #[case::other(json!({"message": {"content": {"k": "\u{e9}"}}}), Some("{\"k\": \"\x5cu00e9\"}"))]
    #[case::null(json!({"message": {"content": null}}), None)]
    #[case::no_message(json!({"type": "system"}), None)]
    fn body_message_of(#[case] rec: Value, #[case] want: Option<&str>) {
        assert_eq!(body_message(&rec).as_deref(), want);
    }

    #[rstest]
    #[case::enqueue(json!({"operation": "enqueue", "content": "x"}), Some("x"))]
    #[case::remove(json!({"operation": "remove", "content": "x"}), None)]
    #[case::not_text(json!({"operation": "enqueue", "content": [1]}), None)]
    fn body_queued_of(#[case] rec: Value, #[case] want: Option<&str>) {
        assert_eq!(body_queued(&rec), want);
    }

    #[rstest]
    #[case::file(json!({"attachment": {"content": {"file": {"content": "f"}}}}), "f")]
    #[case::text(json!({"attachment": {"content": "t"}}), "t")]
    #[case::other(json!({"attachment": {"content": {"a": [1, true]}}}), r#"{"a": [1, true]}"#)]
    #[case::astral(json!({"attachment": {"content": ["\u{1f600}"]}}), "[\"\x5cud83d\x5cude00\"]")]
    #[case::missing(json!({}), "null")]
    fn body_attachment_of(#[case] rec: Value, #[case] want: &str) {
        assert_eq!(body_attachment(&rec), want);
    }

    #[rstest]
    #[case("text/markdown", true)]
    #[case("Text/X-Python; charset=utf-8", true)]
    #[case("application/json", true)]
    #[case("application/ld+json", true)]
    #[case("image/svg+xml", false)]
    #[case("image/png", false)]
    #[case("application/pdf", false)]
    #[case("", false)]
    fn textual_media_types(#[case] media_type: &str, #[case] want: bool) {
        assert_eq!(textual(media_type), want);
    }

    #[rstest]
    #[case::user(json!({"attachment": {"type": "file"}}), true)]
    #[case::sidechain(json!({"attachment": {"type": "file"}, "isSidechain": true}), false)]
    #[case::sidechain_false(json!({"attachment": {"type": "file"}, "isSidechain": false}), true)]
    #[case::harness(json!({"attachment": {"type": "hook"}}), false)]
    fn is_user_attachment_of(#[case] rec: Value, #[case] want: bool) {
        assert_eq!(is_user_attachment(&rec), want);
    }
}

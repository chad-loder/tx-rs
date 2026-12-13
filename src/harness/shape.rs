//! The records a translator writes: Claude Code's shape, and the little tx
//! adds to it.
//!
//! Every verb, filter and report reads this shape and no other, so a
//! translator builds its records here, not by hand: what tx reads of
//! another agent's transcript is then written down in one place.

use serde_json::{Map, Value, json};

/// A turn: `role` is `user` or `assistant`, `at` its time as the line
/// gives it, `content` its blocks.
#[must_use]
pub fn turn(role: &str, at: &Value, content: impl Into<Value>) -> Value {
    json!({"type": role, "timestamp": at,
        "message": {"role": role, "content": content.into()}})
}

/// What someone said: the user in a `user` turn, the model in its own.
#[must_use]
pub fn text(said: &str) -> Value {
    json!({"type": "text", "text": said})
}

/// What the model thought.
#[must_use]
pub fn thinking(thought: &str) -> Value {
    json!({"type": "thinking", "thinking": thought})
}

/// Text the harness put before the model, under the harness's name for it.
/// No verb takes it for the user's; `cite` and `records` show it as
/// `[kind]` and the text.
#[must_use]
pub fn added(kind: &str, text: &str) -> Value {
    json!({"type": kind, "text": text})
}

/// A file attached to a prompt and kept outside the transcript, at `path`
/// when it is known. `heard` searches it when its type is text.
#[must_use]
pub fn file(media_type: &str, path: Option<&str>) -> Value {
    json!({"type": "file", "media_type": media_type, "path": path})
}

/// A tool call. Its result carries the same `id`.
#[must_use]
pub fn tool_use(id: impl Into<Value>, name: impl Into<Value>, input: Value) -> Value {
    let mut block = Map::new();
    block.insert("type".into(), "tool_use".into());
    block.insert("id".into(), id.into());
    block.insert("name".into(), name.into());
    block.insert("input".into(), input);
    block.into()
}

/// A tool's result: the `id` of its call when it answers one, and whether
/// the call `failed`.
#[must_use]
pub fn tool_result(id: Option<Value>, content: impl Into<Value>, failed: bool) -> Value {
    let mut block = Map::new();
    block.insert("type".into(), "tool_result".into());
    block.extend(id.map(|id| ("tool_use_id".to_owned(), id)));
    block.insert("content".into(), content.into());
    block.extend(failed.then(|| ("is_error".to_owned(), true.into())));
    block.into()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_turn_is_a_message_under_its_role() {
        assert_eq!(
            turn("user", &"t".into(), vec![text("hi")]),
            json!({"type": "user", "timestamp": "t",
                "message": {"role": "user", "content": [{"type": "text", "text": "hi"}]}})
        );
    }

    #[test]
    fn a_result_says_only_what_is_so() {
        assert_eq!(
            tool_result(None, "ok", false),
            json!({"type": "tool_result", "content": "ok"})
        );
        assert_eq!(
            tool_result(Some("c".into()), "no", true),
            json!({"type": "tool_result", "content": "no", "tool_use_id": "c", "is_error": true})
        );
    }
}

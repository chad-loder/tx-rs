//! Whether a harness's raw-line literals keep their promises.
//!
//! A scan drops a line by its bytes before parsing it, on the word of its
//! harness: [`Harness::call`] is in every line holding a call, and so on.
//! A literal that is wrong drops lines silently, so each promise is checked
//! here against the records the harness's own translator reads.

use memchr::memmem;
use serde_json::Value;

use super::{Harness, Source, holds};

/// Each promise a line of `blob`, the transcript `source`, breaks: the line's
/// number and which.
pub(crate) fn broken(source: &Source, blob: &[u8]) -> Vec<String> {
    let reader = source.reader();
    let mut out = Vec::new();
    for (n, raw) in (1..).zip(blob.split(|&b| b == b'\n')) {
        let Ok(rec) = reader.parse(raw) else { continue };
        out.extend(
            unkept(source.harness, raw, &rec)
                .into_iter()
                .map(|what| format!("{}:{n}: {what}", source.path)),
        );
    }
    out
}

/// The promises the line `raw`, read as `rec`, breaks.
fn unkept(harness: &Harness, raw: &[u8], rec: &Value) -> Vec<&'static str> {
    let has = |literal: &[u8]| memmem::find(raw, literal).is_some();
    let content = rec.get("message").and_then(|m| m.get("content"));
    let blocks: Vec<&Value> = content
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let count = |ty: &str| {
        let is = |b: &&&Value| b.get("type").and_then(Value::as_str) == Some(ty);
        blocks.iter().filter(is).count()
    };
    let calls = count("tool_use") > 0;
    let results = count("tool_result");
    let mut out = Vec::new();
    if calls && !has(harness.lines.call) {
        out.push("a call without `call`");
    }
    if (calls || results > 0) && !holds(raw, harness.lines.tooling) {
        out.push("a call or result without any of `tooling`");
    }
    if calls && !holds(raw, harness.lines.before_span) {
        out.push("a call without any of `before_span`");
    }
    let attached = blocks
        .iter()
        .any(|b| b.get("type").and_then(Value::as_str) == Some("file") && b.get("path").is_some());
    if attached && !harness.lines.attached.is_some_and(has) {
        out.push("an attached file without `attached`");
    }
    if let Some(at) = rec.get("timestamp").and_then(Value::as_str)
        && !at.is_empty()
        && !has(&[harness.lines.stamp, at.as_bytes(), b"\""].concat())
    {
        out.push("a time not after `stamp`");
    }
    // A record that is all tool results is no verb's to find by its type.
    let ty = rec.get("type").and_then(Value::as_str).unwrap_or("");
    let spoken = results == 0 || results < blocks.len();
    if spoken && ["user", "assistant"].contains(&ty) {
        let typed = harness.raw_types(&[if ty == "user" { "user" } else { "assistant" }]);
        let marked = typed.iter().any(|t| {
            has(format!(r#""type":"{t}""#).as_bytes())
                || has(format!(r#""type": "{t}""#).as_bytes())
        });
        if !marked {
            out.push("a turn without its `types` marker");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use super::*;
    use crate::harness::codex::tests::{input, item, line, message};
    use crate::harness::{ALL, Root, antigravity, claude, codex};
    use crate::paths::ProcessEnv;
    use crate::paths::tests::at;
    use crate::search;

    fn lines(records: &[Value]) -> Vec<u8> {
        let lines: Vec<String> = records.iter().map(Value::to_string).collect();
        lines.join("\n").into_bytes()
    }

    fn source(harness: &'static Harness, path: &str) -> Source {
        Source::of(harness, at(path))
    }

    #[test]
    fn claudes_literals_keep_their_promises() {
        let at = "2026-12-10T07:00:05.000Z";
        let blob = lines(&[
            json!({"type": "user", "timestamp": at, "message": {"role": "user", "content": "hi"}}),
            json!({"type": "assistant", "timestamp": at, "message": {"role": "assistant",
                "content": [{"type": "text", "text": "on it"},
                    {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}}]}}),
            json!({"type": "user", "timestamp": at, "message": {"role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "a"}]}}),
        ]);
        let found = broken(&source(&claude::HARNESS, "/p/-w/s.jsonl"), &blob);
        assert_eq!(found, [""; 0]);
    }

    #[test]
    fn antigravitys_literals_keep_their_promises() {
        let step = |index: i64, source: &str, ty: &str, rest: Value| {
            let mut step = json!({"step_index": index, "source": source, "type": ty,
                "status": "DONE", "created_at": "2026-12-12T06:30:56Z"});
            if let (Some(s), Value::Object(r)) = (step.as_object_mut(), rest) {
                s.extend(r);
            }
            step
        };
        let blob = lines(&[
            step(
                0,
                "USER_EXPLICIT",
                "USER_INPUT",
                json!({
                "content": "<USER_REQUEST>\nlist it\n</USER_REQUEST>",
                "media": [{"mime_type": "text/markdown", "uri": "/x/media_1_aa.md"}]}),
            ),
            step(
                1,
                "MODEL",
                "PLANNER_RESPONSE",
                json!({"content": "on it",
                "tool_calls": [{"name": "run_command", "args": {"CommandLine": "ls"}}]}),
            ),
            step(2, "MODEL", "GENERIC", json!({"content": "a"})),
            step(3, "SYSTEM", "SYSTEM_MESSAGE", json!({"content": "note"})),
        ]);
        let path = "/h/brain/c1/.system_generated/logs/transcript_full.jsonl";
        assert_eq!(broken(&source(&antigravity::HARNESS, path), &blob), [""; 0]);
    }

    #[test]
    fn codexs_literals_keep_their_promises() {
        let blob = lines(&[
            line("session_meta", &json!({"id": "t", "cwd": "/w"})),
            message("user", &[("user.text", input("list it"))]),
            item(
                &json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": "hm"}]}),
            ),
            item(&json!({"type": "message", "role": "assistant",
                "content": [{"type": "output_text", "text": "on it"}]})),
            item(
                &json!({"type": "function_call", "name": "exec_command", "call_id": "c1",
                "arguments": "{\"cmd\": \"ls\"}"}),
            ),
            item(&json!({"type": "function_call_output", "call_id": "c1", "output": "a"})),
            item(
                &json!({"type": "custom_tool_call", "name": "apply_patch", "call_id": "c2", "input": "p"}),
            ),
            item(&json!({"type": "custom_tool_call_output", "call_id": "c2", "output": "ok"})),
            item(&json!({"type": "web_search_call", "id": "ws_1", "action": {"query": "q"}})),
            line(
                "event_msg",
                &json!({"type": "item_completed", "item": {"type": "AgentMessage"}}),
            ),
        ]);
        let path = "/h/.codex/sessions/2026/12/12/rollout-2026-12-12T21-29-43-t.jsonl";
        assert_eq!(broken(&source(&codex::HARNESS, path), &blob), [""; 0]);
    }

    #[test]
    fn a_broken_promise_is_named() {
        let blob = lines(&[json!({"type": "assistant", "timestamp": "t",
            "message": {"content": [{"type": "tool_use", "id": "t1", "name": "x"}]}})]);
        let found = broken(&source(&antigravity::HARNESS, "a.jsonl"), &blob);
        let want = [
            "a call without `call`",
            "a call or result without any of `tooling`",
            "a call without any of `before_span`",
            "a turn without its `types` marker",
        ];
        assert_eq!(found, want.map(|w| format!("{}:1: {w}", at("/a.jsonl"))));
    }

    /// Every transcript each harness keeps on this machine. Run it after a
    /// harness changes how it writes: `cargo test -- --ignored literals`.
    #[test]
    #[ignore = "reads this machine's own transcripts"]
    fn literals_hold_over_this_machines_transcripts() {
        let env = ProcessEnv;
        let roots: Vec<Root> = ALL
            .into_iter()
            .flat_map(|h| {
                (h.roots)(&env).into_iter().map(move |path| Root {
                    path,
                    harness: Some(h),
                })
            })
            .collect();
        let none = search::session_filter([""; 0], [""; 0]);
        let files = search::discover(&roots, &none, true, None, &env).unwrap();
        let mut count: HashMap<&str, usize> = HashMap::new();
        let mut found = Vec::new();
        for f in &files {
            *count.entry(f.harness.name).or_default() += 1;
            found.extend(broken(f, &f.read().unwrap_or_default()));
        }
        eprintln!("checked {count:?}");
        assert!(
            found.is_empty(),
            "{} broken, first: {:#?}",
            found.len(),
            &found[..found.len().min(20)]
        );
    }
}

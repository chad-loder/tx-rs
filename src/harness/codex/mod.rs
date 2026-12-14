//! Codex, from `OpenAI`: one file per thread,
//! `<home>/sessions/YYYY/MM/DD/rollout-<local time>-<thread id>.jsonl`,
//! one JSON line per item: `{"timestamp", "type", "payload"}`.
//!
//! A `response_item` line is one item of the conversation as the model has
//! it: a message, a tool call or a call's output, the last two sharing a
//! `call_id`. Those are the lines read as turns. Every other line keeps
//! its fields under its own type.
//!
//! Corpus traps:
//!
//! - A current thread (`history_mode` `paginated`) writes each message and
//!   most calls a second time, as an `event_msg` of type `item_completed`.
//!   An older one writes other events for the same. `response_item` is in
//!   both, so it alone is read as turns and nothing is counted twice.
//! - User and assistant messages share one raw type, `message`. So do what
//!   the user typed and what the harness put before the model as the user
//!   or the developer; only `content_item_kinds`, one per content item,
//!   tells those apart. An older thread has no kinds, and there an item
//!   that opens with a `<tag>` is taken for the harness's.
//! - A call's `arguments` is JSON in a string. A custom tool's `input` is
//!   free text.
//! - An output carries no failure flag: Codex knows whether a call
//!   succeeded and does not write it. A command's status is in its text;
//!   see [`EXEC_COMMAND`]. Anything else that failed says so
//!   in words only, and is known by them when they are Codex's own; see
//!   the `refusals` module.
//! - An output is a string, or content items when it holds an image. An
//!   image, attached or viewed, is in the line itself as a `data:` URL.
//! - An agent a thread spawned has its own file beside its parent's, named
//!   the same way. Only its first line's `parent_thread_id` says so.
//! - A thread untouched for a week may be rewritten as `.jsonl.zst` when
//!   the user has turned that on. It is shown and cited under the name it
//!   had.
//! - A failed `tool_search` leaves an output with nothing in it, so it is
//!   not known to have failed.
//! - A response's token counts are a line of their own,
//!   `token_usage_record`, and count what was read from cache as input.
//! - No line says where a command ran unless the call names a directory;
//!   the thread's first line says where it started.

mod refusals;

use std::borrow::Cow;

use serde_json::{Map, Value, json};

use super::{
    COMPRESSED, Dir, Harness, Launch, Lines, Opening, Started, Tools, Translate, first_line, shape,
};
use crate::paths::{self, Env, LocalPath, RecordedPath, join};
use crate::shell::{Shell, Syntax, status_after};

/// How a thread's file name starts.
const ROLLOUT: &str = "rollout-";
/// The directories of a Codex home that hold threads: live, then archived.
const THREADS: [&str; 2] = ["sessions", "archived_sessions"];
/// Where a message says what each of its content items is.
const META: &str = "internal_chat_message_metadata_passthrough";
/// How the kind of a content item the user gave starts.
const USERS: &str = "user.";
/// tx's name for text Codex adds, by Codex's name for it: the whole kind,
/// or what follows its last dot, which is also the tag an older thread
/// opens such text with.
const ADDED: [(&str, &str); 4] = [
    ("environment_context", "environment"),
    ("turn_aborted", "interrupted"),
    ("subagent_notification", "task_notification"),
    ("host_skills.instructions", "skill_listing"),
];

/// The name `tx records` knows text of Codex's `kind` by: tx's own where
/// it has one, else Codex's.
fn added(kind: &str) -> &str {
    let last = kind.rsplit('.').next().unwrap_or(kind);
    let known = ADDED
        .iter()
        .find(|(theirs, _)| *theirs == kind || *theirs == last);
    known.map_or(kind, |(_, ours)| ours)
}

/// tx's name for the AGENTS.md files Codex puts before the model as the
/// user, and how that text opens.
const AGENTS_MD: &str = "user_instructions";
const AGENTS_MD_OPENS: &str = "# AGENTS.md instructions for ";
/// The tools whose command is an argument list.
const SHELL_NAMES: [&str; 2] = ["shell", "container.exec"];

/// The namespace of a tool that has none.
const NO_NAMESPACE: &str = "functions";

/// Codex's transcripts.
pub static HARNESS: Harness = Harness {
    name: "codex",
    session_var: "CODEX_THREAD_ID",
    roots,
    owns: |path| {
        path.rsplit('/')
            .next()
            .is_some_and(|n| n.starts_with(ROLLOUT))
    },
    dir: |_, _| Dir::Plain,
    logical: |path| Cow::Borrowed(path.strip_suffix(COMPRESSED).unwrap_or(path)),
    lines: Lines {
        opens: Some(br#""type":"session_meta""#),
        stamp: br#""timestamp":""#,
        types: &[
            ("user", "message"),
            ("user", "compacted"),
            ("assistant", "message"),
            ("assistant", "reasoning"),
            ("assistant", "function_call"),
            ("assistant", "custom_tool_call"),
            ("assistant", "local_shell_call"),
            ("assistant", "tool_search_call"),
            ("assistant", "web_search_call"),
            ("assistant", "image_generation_call"),
        ],
        call: CALL,
        attached: None,
        model: Some(br#""type":"turn_context""#),
        tooling: &[CALL, br#"_output""#],
        before_span: &[CALL],
    },
    launch: Launch {
        started: Started::Itself,
        folders: None,
    },
    tools: Tools {
        shells: &[
            ("exec_command", &EXEC_COMMAND),
            ("shell_command", &SHELL_COMMAND),
            ("shell", &SHELL),
            ("container.exec", &SHELL),
        ],
        readers: &[],
        read: |_, _| None,
    },
    kinds: &[
        ("session_meta", "the thread's id, directory and origin"),
        ("turn_context", "a turn's directory, model and policies"),
        (
            "world_state",
            "what the thread works with: environments, instructions, mode",
        ),
        ("thread_settings_applied", "the settings a turn ran under"),
        ("task_started", "a turn starting"),
        ("task_complete", "a turn ending"),
        ("turn_aborted", "a turn the user stopped"),
        (
            "item_completed",
            "a message or call again, as the interface showed it",
        ),
        ("token_count", "the thread's running token totals"),
        (AGENTS_MD, "the AGENTS.md files put before the model"),
        ("token_usage_record", "one response's token counts"),
    ],
    opening,
    translator: |thread| {
        Some(Box::new(Rollout {
            cwd: thread.opening().started.as_ref().map(ToString::to_string),
        }))
    },
};

/// `exec_command`, which reports a finished command's status on a line of
/// its own among those before `Output:`. A command still running has none.
pub static EXEC_COMMAND: Shell = Shell {
    command: "cmd",
    cwd: Some("workdir"),
    exit: |text| {
        let header = text.split_inclusive('\n').take(4);
        let mut header = header;
        let (status, after) =
            header.find_map(|line| status_after(line, "Process exited with code "))?;
        (after == "\n").then_some(status)
    },
    syntax: Syntax::Native,
};

/// `shell_command`, the shell of a thread from late 2025 until Codex kept
/// only `exec_command` (August 2026). Its output opens with its status.
pub static SHELL_COMMAND: Shell = Shell {
    command: "command",
    cwd: Some("workdir"),
    exit: |text| {
        let (status, after) = status_after(text, "Exit code: ")?;
        after.starts_with('\n').then_some(status)
    },
    syntax: Syntax::Native,
};

/// `shell`, and `container.exec` which is the same tool: the shell before
/// `shell_command`, kept for some models until May 2026. Its command is an
/// argument list, which is read as one string, and its output is JSON
/// that holds the status.
pub static SHELL: Shell = Shell {
    command: "command",
    cwd: Some("workdir"),
    exit: refusals::reported,
    syntax: Syntax::Native,
};

/// How the type of every item that is a call ends, in its raw line.
const CALL: &[u8] = br#"_call""#;

/// The thread directories of `$CODEX_HOME`, else of `~/.codex`: those that
/// exist, else the live one.
fn roots(env: &dyn Env) -> Vec<String> {
    let home = env
        .var("CODEX_HOME")
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| join(&paths::home(&env), ".codex"));
    let all = THREADS.map(|d| join(&home, d));
    let found: Vec<String> = all
        .iter()
        .filter(|d| paths::arg_path(d, &env).is_ok_and(|p| p.is_dir()))
        .cloned()
        .collect();
    if found.is_empty() {
        all[..1].to_vec()
    } else {
        found
    }
}

/// What the first line of the thread at `path` says of it.
fn meta(path: &LocalPath) -> Option<Map<String, Value>> {
    match serde_json::from_slice(&first_line(path)?).ok()? {
        Value::Object(mut line) => match line.remove("payload")? {
            Value::Object(meta) => Some(meta),
            _ => None,
        },
        _ => None,
    }
}

/// What the thread at `path` says of itself: where it started, and the
/// threads above it.
fn opening(path: &LocalPath) -> Opening {
    meta(path).map_or_else(Opening::default, |meta| Opening {
        started: RecordedPath::read(&paths::nfc(text(&meta, "cwd")), None),
        above: above(&meta),
    })
}

/// The threads above the one whose first line says `meta`: the one every
/// agent in its tree descends from, then the one that spawned it. None for
/// a thread the user started.
fn above(meta: &Map<String, Value>) -> Vec<String> {
    // Before a thread named its parent at the top (May 2026), only what
    // it says of its origin did.
    let spawned = meta
        .get("source")
        .and_then(|source| source.pointer("/subagent/thread_spawn/parent_thread_id"))
        .and_then(Value::as_str);
    let parent = match text(meta, "parent_thread_id") {
        "" => spawned.unwrap_or_default(),
        named => named,
    };
    if parent.is_empty() {
        return Vec::new();
    }
    let root = text(meta, "session_id");
    let mut above = vec![root.to_owned(), parent.to_owned()];
    above.retain(|id| !id.is_empty());
    above.dedup();
    above
}

/// One thread's lines.
#[derive(Default)]
struct Rollout {
    /// Where the thread started: where a command ran that named no
    /// directory of its own.
    cwd: Option<String>,
}

impl Translate for Rollout {
    fn record(&self, mut line: Map<String, Value>) -> Value {
        let at = line.remove("timestamp").unwrap_or(Value::Null);
        let Some(Value::Object(mut item)) = line.remove("payload") else {
            line.insert("timestamp".into(), at);
            return line.into();
        };
        let of = text(&line, "type");
        let kind = text(&item, "type").to_owned();
        let turn = match of {
            "response_item" => turn(&kind, &mut item),
            // What the conversation was cut down to, put to the model as
            // the user.
            "compacted" => {
                let summary = item.remove("message").unwrap_or_default();
                let mut cut = shape::turn("user", &at, summary);
                cut["isCompactSummary"] = true.into();
                return cut;
            }
            "token_usage_record" => {
                let spent = spent(&item);
                item.insert("message".into(), spent);
                None
            }
            _ => None,
        };
        if let Some((role, content)) = turn {
            let mut turn = shape::turn(role, &at, content);
            turn["cwd"] = self.cwd.clone().into();
            return turn;
        }
        // Anything else keeps its fields, under the most particular type
        // it has: an event's or an item's own, else its line's.
        let ty = if kind.is_empty() { of } else { &kind };
        item.insert("type".into(), ty.into());
        item.insert("timestamp".into(), at);
        item.into()
    }
}

/// A conversation item of type `kind` as a turn: whose, and its blocks.
/// `None` for an item that is no turn.
fn turn(kind: &str, item: &mut Map<String, Value>) -> Option<(&'static str, Vec<Value>)> {
    match kind {
        "message" => match text(item, "role") {
            "assistant" => Some(("assistant", said(item))),
            "user" => Some(("user", prompt(item, true))),
            "developer" => Some(("user", prompt(item, false))),
            _ => None,
        },
        "reasoning" => {
            let summary = item.get("summary").and_then(Value::as_array);
            let thought: Vec<Value> = summary
                .into_iter()
                .flatten()
                .filter_map(|part| part.get("text")?.as_str())
                .map(shape::thinking)
                .collect();
            (!thought.is_empty()).then_some(("assistant", thought))
        }
        _ if kind.ends_with("_output") => Some(("user", vec![result(item)])),
        _ => {
            let tool = kind.strip_suffix("_call")?;
            Some(("assistant", vec![call(tool, item)]))
        }
    }
}

/// What the model said: its text items as text, any other as it is.
fn said(item: &mut Map<String, Value>) -> Vec<Value> {
    contents(item)
        .into_iter()
        .map(|part| match part.get("text") {
            Some(Value::String(t)) => shape::text(t),
            _ => part,
        })
        .collect()
}

/// A message put before the model as blocks. What the user typed is text;
/// what the harness added is a block of its own kind, which only `cite`
/// shows. `typed` is whether an item of no stated kind can be the user's.
fn prompt(item: &mut Map<String, Value>, typed: bool) -> Vec<Value> {
    let kinds = match item
        .get_mut(META)
        .and_then(|m| m.get_mut("content_item_kinds"))
    {
        Some(Value::Array(kinds)) => std::mem::take(kinds),
        _ => Vec::new(),
    };
    let kind_of = |i: usize| kinds.get(i).and_then(Value::as_str);
    contents(item)
        .into_iter()
        .enumerate()
        .map(|(i, part)| match part.get("text").and_then(Value::as_str) {
            Some(text) => {
                let ty = match kind_of(i) {
                    Some(kind) if !kind.starts_with(USERS) => kind,
                    _ if text.starts_with("<image ") || text == "</image>" => "image_label",
                    Some(_) => "text",
                    None if typed => marked(text).unwrap_or("text"),
                    None => "developer",
                };
                shape::added(added(ty), text)
            }
            None => block(part),
        })
        .collect()
}

/// The kind of what `text` is when it opens as something the harness
/// adds: all there is to know it by in a thread that states no kinds, as
/// none did before August 2026.
fn marked(text: &str) -> Option<&str> {
    if text.starts_with(AGENTS_MD_OPENS) {
        return Some(AGENTS_MD);
    }
    tag(text)
}

/// The name in the `<name>` that `text` opens with: how the harness marks
/// what it adds to a conversation. Attributes are no part of the name.
fn tag(text: &str) -> Option<&str> {
    let (name, _) = text.strip_prefix('<')?.split_once('>')?;
    let name = match name.split_once(' ') {
        Some((name, attributes)) if attributes.contains('=') => name,
        _ => name,
    };
    let named = !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'_' || b == b' ');
    named.then_some(name)
}

/// A tool call as a block. A namespaced tool is named
/// `<namespace>__<name>`, as an MCP tool is elsewhere; one with no name is
/// named for its item's type, given as `tool`. A call answered by no
/// output line has no `call_id`, and takes its item's id.
fn call(tool: &str, item: &mut Map<String, Value>) -> Value {
    let name = match (text(item, "namespace"), text(item, "name")) {
        (_, "") => tool.to_owned(),
        ("" | NO_NAMESPACE, name) => name.to_owned(),
        (space, name) => format!("{}__{name}", space.trim_end_matches("__")),
    };
    let id = ["call_id", "id"]
        .into_iter()
        .find_map(|key| item.remove(key).filter(Value::is_string));
    let input = match item.remove("arguments") {
        Some(Value::String(encoded)) => {
            serde_json::from_str(&encoded).unwrap_or(Value::String(encoded))
        }
        Some(given) => given,
        None => {
            let mut rest = Map::new();
            for key in ["input", "action"] {
                rest.extend(item.remove(key).map(|v| (key.to_owned(), v)));
            }
            rest.into()
        }
    };
    let input = if SHELL_NAMES.contains(&name.as_str()) {
        one_command(input)
    } else {
        input
    };
    shape::tool_use(id, name, input)
}

/// `input` with a `command` that is an argument list made the one string
/// a shell command is everywhere else: the script, when the list is a
/// shell told to run one (`["bash", "-lc", SCRIPT]`,
/// `["powershell.exe", "-Command", SCRIPT]`), else its words.
fn one_command(mut input: Value) -> Value {
    let Some(Value::Array(words)) = input.get("command") else {
        return input;
    };
    let words: Vec<&str> = words.iter().filter_map(Value::as_str).collect();
    let command = match words[..] {
        [_, "-lc" | "-c" | "-Command", script] | [_, "-NoProfile", "-Command", script] => {
            script.to_owned()
        }
        _ => words.join(" "),
    };
    input["command"] = command.into();
    input
}

/// One response's tokens as a message's usage, in the counts tx sums:
/// Codex counts what was read from cache as input too.
fn spent(record: &Map<String, Value>) -> Value {
    let count = |key| {
        let usage = record.get("usage").and_then(|u| u.get(key));
        usage.and_then(Value::as_i64).unwrap_or(0)
    };
    let cached = count("cached_input_tokens");
    json!({"id": record.get("response_id"), "model": record.get("model"), "usage": {
        "input_tokens": count("input_tokens").saturating_sub(cached),
        "output_tokens": count("output_tokens"),
        "cache_read_input_tokens": cached,
        "cache_creation_input_tokens": count("cache_write_input_tokens"),
    }})
}

/// A call's output as a result block, under the call's id when it has one.
/// It failed when it says so in Codex's own words; what an MCP call
/// returned comes after a block that times it. An output with no call to
/// answer is no tool's, and fails nothing.
fn result(item: &mut Map<String, Value>) -> Value {
    let call = item.remove("call_id");
    let content = match ["output", "tools"].into_iter().find_map(|k| item.remove(k)) {
        Some(Value::Array(parts)) => parts.into_iter().map(block).collect(),
        Some(text) => text,
        None => Value::Null,
    };
    let failed = match &content {
        Value::String(said) => refusals::failed(said),
        Value::Array(blocks) => blocks
            .get(1)
            .and_then(|b| b.get("text")?.as_str())
            .is_some_and(refusals::mcp_failed),
        _ => false,
    };
    let failed = failed && call.is_some();
    shape::tool_result(call, content, failed)
}

/// A content item that is no typed text, as a block: text as text, an
/// image held in the line as the image it is, anything else as it is.
fn block(mut part: Value) -> Value {
    if let Some(Value::String(t)) = part.get("text") {
        return shape::text(t);
    }
    let held = part
        .get("image_url")
        .and_then(Value::as_str)
        .and_then(|url| url.strip_prefix("data:")?.split_once(";base64,"));
    if let Some((media_type, data)) = held {
        return json!({"type": "image",
            "source": {"type": "base64", "media_type": media_type, "data": data}});
    }
    if part.get("type").and_then(Value::as_str) == Some("input_image") {
        part["type"] = "image".into();
    }
    part
}

/// A message's content items, taken from it.
fn contents(item: &mut Map<String, Value>) -> Vec<Value> {
    match item.remove("content") {
        Some(Value::Array(parts)) => parts,
        _ => Vec::new(),
    }
}

/// A string field, "" when there is none.
fn text<'a>(of: &'a Map<String, Value>, key: &str) -> &'a str {
    of.get(key).and_then(Value::as_str).unwrap_or("")
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;

    use super::*;
    use crate::harness::Reader;
    use crate::kinds::Classifier;
    use crate::paths::tests::{at, env, rec, s};
    use crate::record::body_message;

    const AT: &str = "2026-12-13T05:29:43.864Z";

    /// A line of type `of` holding `payload`.
    pub(crate) fn line(of: &str, payload: &Value) -> Value {
        json!({"timestamp": AT, "ordinal": 7, "type": of, "payload": payload})
    }

    /// A conversation item's line.
    pub(crate) fn item(payload: &Value) -> Value {
        line("response_item", payload)
    }

    /// A message of `role` whose content items are `(kind, item)`.
    pub(crate) fn message(role: &str, parts: &[(&str, Value)]) -> Value {
        let (kinds, content): (Vec<&str>, Vec<&Value>) = parts.iter().map(|(k, p)| (*k, p)).unzip();
        item(
            &json!({"type": "message", "id": "msg_1", "role": role, "content": content,
            META: {"turn_id": "t1", "content_item_kinds": kinds}}),
        )
    }

    pub(crate) fn input(text: &str) -> Value {
        json!({"type": "input_text", "text": text})
    }

    fn read(line: &Value) -> Value {
        Reader(Some(Box::new(Rollout::default())))
            .parse(line.to_string().as_bytes())
            .unwrap()
    }

    #[test]
    fn what_the_user_typed_is_the_prompt() {
        let rec = read(&message(
            "user",
            &[
                ("user.text", input("<image name=[Image #1] path=\"d.png\">")),
                (
                    "user.image",
                    json!({"type": "input_image", "image_url": "data:image/png;base64,QUJD", "detail": "original"}),
                ),
                ("user.text", input("</image>")),
                ("user.text", input("ship it")),
            ],
        ));
        assert_eq!(rec["type"], "user");
        assert_eq!(rec["timestamp"], AT);
        assert_eq!(body_message(&rec).as_deref(), Some("ship it"));
        assert_eq!(Classifier::new().name(&rec), "user");
        assert_eq!(
            rec["message"]["content"][1],
            json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}})
        );
    }

    #[rstest::rstest]
    #[case::context(
        "user",
        "environments.environment_context",
        "<environment_context>\n</environment_context>",
        "environment"
    )]
    #[case::abort(
        "user",
        "generic.turn_aborted",
        "<turn_aborted>\nstopped\n</turn_aborted>",
        "interrupted"
    )]
    #[case::agent(
        "user",
        "multi_agent.subagent_notification",
        "<subagent_notification>",
        "task_notification"
    )]
    #[case::skills(
        "developer",
        "host_skills.instructions",
        "<skills_instructions>",
        "skill_listing"
    )]
    #[case::developer(
        "developer",
        "permissions.instructions",
        "<permissions instructions>",
        "injected"
    )]
    fn what_the_harness_added_is_not(
        #[case] role: &str,
        #[case] kind: &str,
        #[case] text: &str,
        #[case] name: &str,
    ) {
        let rec = read(&message(role, &[(kind, input(text))]));
        let ty = if name == "injected" { kind } else { name };
        assert_eq!(
            rec["message"]["content"][0],
            json!({"type": ty, "text": text})
        );
        assert_eq!(Classifier::new().name(&rec), name);
    }

    #[rstest::rstest]
    #[case::typed("user", "fix the <b> tag", "text")]
    #[case::tagged("user", "<environment_context>\n</environment_context>", "environment")]
    #[case::spaced("user", "<permissions instructions>x", "permissions instructions")]
    #[case::developer("developer", "be brief", "developer")]
    #[case::agents_md(
        "user",
        "# AGENTS.md instructions for /srv/work\n\n<INSTRUCTIONS>\nbe brief\n</INSTRUCTIONS>",
        AGENTS_MD
    )]
    #[case::with_attributes(
        "user",
        "<hook_prompt hook_run_id=\"h1\">stop</hook_prompt>",
        "hook_prompt"
    )]
    #[case::typed_heading("user", "# AGENTS.md is missing a section", "text")]
    fn an_older_thread_tells_them_apart_by_tag(
        #[case] role: &str,
        #[case] text: &str,
        #[case] ty: &str,
    ) {
        let rec = read(&item(
            &json!({"type": "message", "role": role, "content": [input(text)]}),
        ));
        assert_eq!(rec["message"]["content"][0]["type"], ty);
    }

    #[test]
    fn the_model_speaks_and_thinks() {
        let rec = read(&item(
            &json!({"type": "message", "role": "assistant", "phase": "final_answer",
            "content": [{"type": "output_text", "text": "done"}]}),
        ));
        assert_eq!(rec["type"], "assistant");
        assert_eq!(body_message(&rec).as_deref(), Some("done"));
        let rec = read(&item(
            &json!({"type": "reasoning", "encrypted_content": "x",
            "summary": [{"type": "summary_text", "text": "look first"}]}),
        ));
        assert_eq!(
            rec["message"]["content"],
            json!([{"type": "thinking", "thinking": "look first"}])
        );
        let rec = read(&item(
            &json!({"type": "reasoning", "summary": [], "encrypted_content": "x"}),
        ));
        assert_eq!(rec["type"], "reasoning");
    }

    #[rstest::rstest]
    #[case::function(
        json!({"type": "function_call", "id": "fc_1", "name": "exec_command", "call_id": "c1",
            "arguments": "{\"cmd\": \"ls\"}"}),
        json!({"type": "tool_use", "id": "c1", "name": "exec_command", "input": {"cmd": "ls"}})
    )]
    #[case::namespaced(
        json!({"type": "function_call", "name": "get_pr", "namespace": "mcp__github__", "call_id": "c2",
            "arguments": "{}"}),
        json!({"type": "tool_use", "id": "c2", "name": "mcp__github__get_pr", "input": {}})
    )]
    #[case::cut_short(
        json!({"type": "function_call", "name": "f", "namespace": "functions", "call_id": "c3",
            "arguments": "{\"a\": "}),
        json!({"type": "tool_use", "id": "c3", "name": "f", "input": "{\"a\": "})
    )]
    #[case::custom(
        json!({"type": "custom_tool_call", "name": "apply_patch", "call_id": "c4", "input": "*** Begin Patch"}),
        json!({"type": "tool_use", "id": "c4", "name": "apply_patch", "input": {"input": "*** Begin Patch"}})
    )]
    #[case::hosted(
        json!({"type": "web_search_call", "id": "ws_1", "status": "completed",
            "action": {"type": "search", "query": "q"}}),
        json!({"type": "tool_use", "id": "ws_1", "name": "web_search",
            "input": {"action": {"type": "search", "query": "q"}}})
    )]
    fn a_call_is_a_tool_use(#[case] payload: Value, #[case] want: Value) {
        let rec = read(&item(&payload));
        assert_eq!(rec["type"], "assistant");
        assert_eq!(rec["message"]["content"], json!([want]));
    }

    #[rstest::rstest]
    #[case::text(
        json!({"type": "function_call_output", "call_id": "c1", "output": "ok"}),
        json!({"type": "tool_result", "tool_use_id": "c1", "content": "ok"})
    )]
    #[case::custom(
        json!({"type": "custom_tool_call_output", "call_id": "c4", "output": "Exit code: 0"}),
        json!({"type": "tool_result", "tool_use_id": "c4", "content": "Exit code: 0"})
    )]
    #[case::image(
        json!({"type": "function_call_output", "call_id": "c5",
            "output": [{"type": "input_image", "image_url": "data:image/png;base64,QUJD"}, input("seen")]}),
        json!({"type": "tool_result", "tool_use_id": "c5", "content": [
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}},
            {"type": "text", "text": "seen"}]})
    )]
    #[case::unasked(
        json!({"type": "function_call_output", "name": "goal_objective", "namespace": "agent", "output": "tidy"}),
        json!({"type": "tool_result", "content": "tidy"})
    )]
    fn an_output_is_a_tool_result(#[case] payload: Value, #[case] want: Value) {
        let rec = read(&item(&payload));
        assert_eq!(rec["type"], "user");
        assert_eq!(rec["message"]["content"], json!([want]));
        assert_eq!(Classifier::new().name(&rec), "tool_result");
    }

    #[rstest::rstest]
    #[case::event(
        line("event_msg", &json!({"type": "item_completed", "item": {"type": "UserMessage"}})),
        "item_completed"
    )]
    #[case::meta(line("session_meta", &json!({"id": "t", "cwd": "/w", "timestamp": "old"})), "session_meta")]
    #[case::bare(json!({"timestamp": AT, "type": "world_state"}), "world_state")]
    fn any_other_line_keeps_its_fields_under_its_own_type(#[case] line: Value, #[case] ty: &str) {
        let rec = read(&line);
        assert_eq!(rec["type"], ty);
        assert_eq!(rec["timestamp"], AT);
        assert!(rec.get("message").is_none());
    }

    #[rstest::rstest]
    #[case::refused(json!("unsupported call: update_plan"), "c", true)]
    #[case::ran(json!("Exit code: 0\nWall time: 0 seconds\nOutput:\nok"), "c", false)]
    #[case::mcp_refused(
        json!([input("Wall time: 0.0100 seconds\nOutput:"), input("user rejected MCP tool call")]),
        "c",
        true
    )]
    #[case::mcp_returned(
        json!([input("Wall time: 0.0100 seconds\nOutput:"), input("3 issues")]),
        "c",
        false
    )]
    #[case::no_call_to_fail(json!("unsupported call: quoted in a note"), "", false)]
    fn an_output_fails_in_codexs_own_words(
        #[case] output: Value,
        #[case] call: &str,
        #[case] failed: bool,
    ) {
        let mut payload = json!({"type": "function_call_output", "output": output});
        if !call.is_empty() {
            payload["call_id"] = call.into();
        }
        let rec = read(&item(&payload));
        let block = &rec["message"]["content"][0];
        assert_eq!(block.get("is_error").is_some(), failed);
    }

    #[test]
    fn a_compaction_is_what_the_conversation_continues_from() {
        let rec = read(&line(
            "compacted",
            &json!({"message": "so far: swept", "replacement_history": []}),
        ));
        assert_eq!(Classifier::new().name(&rec), "continuation");
        assert_eq!(body_message(&rec).as_deref(), Some("so far: swept"));
    }

    #[test]
    fn a_responses_tokens_are_its_usage() {
        let rec = read(&line(
            "token_usage_record",
            &json!({"response_id": "resp_1", "model": "gpt-5.5", "usage": {
                "input_tokens": 400, "cached_input_tokens": 10, "cache_write_input_tokens": 3,
                "output_tokens": 20, "reasoning_output_tokens": 5, "total_tokens": 420}}),
        ));
        assert_eq!(rec["type"], "token_usage_record");
        assert_eq!(
            rec["message"],
            json!({"id": "resp_1", "model": "gpt-5.5", "usage": {
                "input_tokens": 390, "output_tokens": 20,
                "cache_read_input_tokens": 10, "cache_creation_input_tokens": 3}})
        );
    }

    /// The command and status tx reads from a call of `name` given
    /// `arguments`, answered by `output`.
    fn ran(name: &str, arguments: &Value, output: &str) -> (Option<String>, Option<i64>) {
        let call = read(&item(
            &json!({"type": "function_call", "name": name, "call_id": "c",
            "arguments": arguments.to_string()}),
        ));
        let block = &call["message"]["content"][0];
        let shell = crate::shell::shell(block["name"].as_str().unwrap()).unwrap();
        let command = shell.command_of(&block["input"]).map(str::to_owned);
        (command, (shell.exit)(output))
    }

    #[rstest::rstest]
    #[case::shell_command(
        "shell_command",
        json!({"command": "cargo test", "workdir": "/srv/work"}),
        "Exit code: 101\nWall time: 2 seconds\nOutput:\nfailed",
        "cargo test",
        Some(101)
    )]
    #[case::a_script(
        "shell",
        json!({"command": ["bash", "-lc", "ls | wc -l"], "timeout_ms": 1000}),
        r#"{"output":"3\n","metadata":{"exit_code":0,"duration_seconds":0.1}}"#,
        "ls | wc -l",
        Some(0)
    )]
    #[case::a_powershell_script(
        "shell",
        json!({"command": ["powershell.exe", "-NoProfile", "-Command", "gc a.rs"]}),
        r#"{"output":"x","metadata":{"exit_code":0,"duration_seconds":0.1}}"#,
        "gc a.rs",
        Some(0)
    )]
    #[case::an_argument_list(
        "container.exec",
        json!({"command": ["git", "status"]}),
        r#"{"output":"fatal","metadata":{"exit_code":128,"duration_seconds":0.0}}"#,
        "git status",
        Some(128)
    )]
    #[case::refused("shell", json!({"command": ["ls"]}), "exec command rejected by user", "ls", None)]
    fn an_older_shell_is_a_shell(
        #[case] name: &str,
        #[case] arguments: Value,
        #[case] output: &str,
        #[case] command: &str,
        #[case] status: Option<i64>,
    ) {
        assert_eq!(
            ran(name, &arguments, output),
            (Some(command.to_owned()), status)
        );
    }

    #[test]
    fn a_turn_is_where_its_thread_started() {
        let rollout = Rollout {
            cwd: Some("/srv/work".into()),
        };
        let call = item(
            &json!({"type": "function_call", "name": "exec_command", "call_id": "c",
            "arguments": "{}"}),
        );
        let Value::Object(call) = call else {
            unreachable!()
        };
        assert_eq!(rollout.record(call)["cwd"], "/srv/work");
    }

    #[rstest::rstest]
    #[case::the_users(json!({"id": "t", "session_id": "t"}), &[])]
    #[case::spawned(json!({"id": "a", "session_id": "t", "parent_thread_id": "t"}), &["t"])]
    #[case::spawned_by_an_agent(
        json!({"id": "b", "session_id": "t", "parent_thread_id": "a"}),
        &["t", "a"]
    )]
    #[case::spawned_before_it_said_so_at_the_top(
        json!({"id": "a", "source": {"subagent": {"thread_spawn": {"parent_thread_id": "t", "depth": 1}}}}),
        &["t"]
    )]
    #[case::a_review(json!({"id": "r", "source": {"subagent": "review"}}), &[])]
    fn an_agents_thread_names_those_above_it(#[case] meta: Value, #[case] want: &[&str]) {
        let Value::Object(meta) = meta else {
            unreachable!()
        };
        assert_eq!(above(&meta), want);
    }

    #[test]
    fn a_compressed_thread_reads_as_the_one_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let first = line("session_meta", &json!({"id": "t", "cwd": "/srv/work"}));
        let plain = format!(
            "{first}\n{}\n",
            message("user", &[("user.text", input("hi"))])
        );
        let packed = ruzstd::encoding::compress_to_vec(
            plain.as_bytes(),
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        let path = dir.path().join("rollout-2026-12-12T21-29-43-t.jsonl.zst");
        fs::write(&path, packed).unwrap();
        let source = crate::harness::Source::named(at(path));
        assert_eq!(source.harness.name, "codex");
        assert_eq!(source.read().unwrap(), plain.as_bytes());
        assert_eq!(source.opening().started, Some(rec("/srv/work")));
        assert!(source.logical().ends_with("-t.jsonl"));
    }

    #[test]
    fn a_thread_started_where_its_first_line_says() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-2026-12-12T21-29-43-t.jsonl");
        let first = line("session_meta", &json!({"id": "t", "cwd": "/srv/work"}));
        fs::write(&path, format!("{first}\n{}\n", message("user", &[]))).unwrap();
        assert_eq!(opening(&at(path)).started, Some(rec("/srv/work")));
        assert_eq!(opening(&at("/nowhere")), Opening::default());
    }

    #[test]
    fn threads_are_under_the_codex_home() {
        let home = tempfile::tempdir().unwrap();
        let at = |d: &str| join(&s(home.path()), d);
        let env = env(&[("CODEX_HOME", &at(""))]);
        assert_eq!(roots(&env), [at("sessions")]);
        for d in THREADS {
            fs::create_dir(at(d)).unwrap();
        }
        assert_eq!(roots(&env), THREADS.map(at));
        assert!((HARNESS.owns)("/x/rollout-2026-12-12T21-29-43-t.jsonl"));
        assert!(!(HARNESS.owns)("/x/sessions/t.jsonl"));
    }
}

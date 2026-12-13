//! What each transcript record is, by name, and whether the verbs read it.
//!
//! Every record gets one kind. Conversation kinds are the prose typed at the
//! prompt and what agents said and did; the verbs and `span` read only those. Every other kind
//! is harness bookkeeping, reachable by name through `tx records KIND`. A kind
//! Claude Code adds later is harness until listed here, so it never leaks into
//! a search.
//!
//! Kinds come from structure first: the record's `type`, then its `subtype`,
//! `attachment.type` or `operation`, then flags such as `isMeta`,
//! `isCompactSummary` and `isApiErrorMessage`. Only a `user` record's text is
//! read, and only for the sender markers in [`crate::record`].
//!
//! Corpus trap: files the harness reads back in after compaction look like
//! files attached at the prompt; [`Classifier`] tells them apart by their chain.

use std::borrow::Cow;
use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::cite;
use crate::encode;
use crate::harness;
use crate::record::{body_message, body_queued, is_space, sender, truthy};

/// One record kind: whether the verbs read it, and what `tx records` says it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Kind {
    /// What records of this kind hold, in a phrase.
    pub about: &'static str,
    /// Whether the verbs and `span` read this kind.
    pub conversation: bool,
    /// Harness, but `span` shows a one-line row where it falls.
    pub marker: bool,
}

/// The conversation kinds and what each holds.
pub const CONVERSATION: [(&str, &str); 8] = [
    ("user", "the user's prose"),
    (
        "queued",
        "the user's prose, typed while the agent was working",
    ),
    ("file", "a file the user attached"),
    ("assistant", "the agent's text, thinking and tool calls"),
    ("tool_result", "what a tool call returned"),
    ("agent", "a subagent's hand-back"),
    ("peer", "a message from another Claude Code session"),
    ("skill", "a skill's body, loaded on use"),
];

/// The listed harness kinds and what each holds.
pub const HARNESS: [(&str, &str); 65] = [
    ("compact_boundary", "where the conversation was compacted"),
    (
        "continuation",
        "the summary a compacted conversation continues from",
    ),
    (
        "reread_file",
        "a file the harness read back in after compaction",
    ),
    ("task_notification", "a background task's completion notice"),
    (
        "system_notification",
        "a harness notice injected as user input",
    ),
    ("local_command", "a slash command and its output"),
    ("fork", "a fork's boilerplate prompt"),
    (
        "meta",
        "a prompt the harness sent as the user, such as a scheduled task",
    ),
    (
        "interrupted",
        "the marker left when the user interrupts a turn",
    ),
    ("injected", "other harness text sent as the user"),
    ("api_error", "an API error shown as an agent message"),
    ("synthetic", "a message the harness wrote as the agent"),
    ("queue_dequeue", "a queued message taken up"),
    ("queue_remove", "a queued message absorbed into the turn"),
    (
        "queued_command",
        "a queued message, as the harness renders it",
    ),
    ("hook_success", "a hook's run and output"),
    (
        "hook_additional_context",
        "text a hook added to the context",
    ),
    ("hook_blocking_error", "a hook that blocked a tool call"),
    ("hook_cancelled", "a hook that timed out or was canceled"),
    ("stop_hook_summary", "the hooks run when a turn stopped"),
    (
        "total_tokens_reminder",
        "the context budget, re-sent each turn",
    ),
    ("output_style", "the output style, re-sent each turn"),
    ("output_style_instructions", "the output style's full text"),
    ("instructions", "CLAUDE.md and memory files loaded at start"),
    ("nested_memory", "a CLAUDE.md loaded from a subdirectory"),
    ("diagnostics", "editor or linter diagnostics"),
    ("edited_text_file", "a note that a file changed on disk"),
    ("file-history-snapshot", "the editor's undo snapshot"),
    ("file-history-delta", "a change to the undo snapshot"),
    ("turn_duration", "how long a turn took"),
    ("away_summary", "a recap shown when the user returns"),
    ("ai-title", "the session's generated title"),
    ("agent-name", "the session's agent name"),
    ("last-prompt", "a pointer to the latest prompt"),
    ("mode", "the session's mode"),
    ("permission-mode", "the permission mode"),
    ("atis-latch", "a harness latch"),
    ("bridge-session", "the remote-control bridge"),
    ("pr-link", "a pull request the session opened"),
    ("cost-state", "running cost and duration totals"),
    ("environment", "the working directory and platform"),
    ("model", "the model's name and cutoff"),
    ("date", "today's date"),
    ("date_change", "the date rolling over"),
    (
        "session_context",
        "the user's email and git status at start",
    ),
    ("skill_listing", "the skills available"),
    ("agent_listing_delta", "agent types added or removed"),
    (
        "deferred_tools_record",
        "the deferred tools and their schemas",
    ),
    ("deferred_tools_delta", "deferred tools added or removed"),
    (
        "mcp_instructions_delta",
        "MCP server instructions added or removed",
    ),
    ("prompt_snapshot", "the system prompt"),
    ("silent_turn_reminder", "a nudge to report progress"),
    ("batching_reminder_sent", "a nudge to batch tool calls"),
    (
        "bash_output_audience_note",
        "a note on who sees shell output",
    ),
    (
        "compact_file_reference",
        "a file named, not read back, after compaction",
    ),
    ("read_truncation_notice", "a note that a read was partial"),
    ("task_status", "a background task's progress"),
    ("invoked_skills", "skills used, carried across compaction"),
    ("auto_mode", "auto mode's instructions"),
    ("auto_mode_exit", "auto mode ending"),
    ("plan_mode_exit", "plan mode ending"),
    ("bridge_status", "the remote-control bridge's status"),
    ("scheduled_task_fire", "a scheduled task starting"),
    ("informational", "a harness notice"),
    ("custom-title", "the session's title, as the user set it"),
];

/// The kind of any name not listed.
pub const UNLISTED: Kind = Kind {
    about: "",
    conversation: false,
    marker: false,
};

/// Every listed kind with its name, conversation kinds first.
pub fn listed() -> impl Iterator<Item = (&'static str, Kind)> {
    let conversation = CONVERSATION.iter().map(|&(name, about)| {
        (
            name,
            Kind {
                about,
                conversation: true,
                marker: false,
            },
        )
    });
    let harness = HARNESS.iter().map(|&(name, about)| {
        (
            name,
            Kind {
                about,
                conversation: false,
                marker: name == "compact_boundary",
            },
        )
    });
    let own = harness::ALL.into_iter().flat_map(|h| h.kinds);
    let harness = harness.chain(own.map(|&(name, about)| (name, Kind { about, ..UNLISTED })));
    conversation.chain(harness)
}

/// The harness kind a translator named the text it put before the model:
/// the type of the record's first block, when that is text under a listed
/// harness kind (see [`crate::harness::shape::added`]).
fn added(rec: &Value) -> Option<&'static str> {
    let first = rec.get("message")?.get("content")?.as_array()?.first()?;
    let name = first.get("type")?.as_str()?;
    first.get("text")?.as_str()?;
    let known = listed().find(|&(listed, kind)| listed == name && !kind.conversation);
    known.map(|(name, _)| name)
}

/// The listed kind `name`, or [`UNLISTED`].
#[must_use]
pub fn kind(name: &str) -> Kind {
    listed()
        .find(|&(n, _)| n == name)
        .map_or(UNLISTED, |(_, k)| k)
}

/// Harness text in a `user` record, by the markers it contains. The
/// interrupt marker counts only at the start and is checked last.
const INJECTED: [(&str, &[&str]); 5] = [
    (
        "continuation",
        &["This session is being continued from a previous conversation"],
    ),
    ("task_notification", &["<task-notification>"]),
    (
        "system_notification",
        &["SYSTEM NOTIFICATION - NOT USER INPUT"],
    ),
    ("fork", &["<fork-boilerplate>"]),
    (
        "local_command",
        &[
            "<command-name>",
            "<local-command-stdout>",
            "<local-command-caveat>",
            "Caveat: The messages below were generated",
        ],
    ),
];
const INTERRUPTED: (&str, &str) = ("interrupted", "[Request interrupted by user");

fn from_text(text: &str, rec: &Value) -> &'static str {
    let who = sender(text);
    if who != "user" && who != "sys" {
        return who;
    }
    for (name, needles) in INJECTED {
        if needles.iter().any(|n| text.contains(n)) {
            return name;
        }
    }
    if text.starts_with(INTERRUPTED.1) {
        return INTERRUPTED.0;
    }
    if flag(rec, "isMeta") {
        "meta"
    } else if who == "user" {
        "user"
    } else {
        "injected"
    }
}

fn flag(rec: &Value, key: &str) -> bool {
    rec.get(key).is_some_and(truthy)
}

/// `v` as [`encode::text`] writes it when [`truthy`], else `fallback`;
/// a string value is borrowed.
fn str_or<'a>(v: Option<&'a Value>, fallback: &'static str) -> Cow<'a, str> {
    v.filter(|v| truthy(v))
        .map_or(Cow::Borrowed(fallback), encode::text)
}

fn has_result(rec: &Value) -> bool {
    rec.get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .is_some_and(|c| {
            c.iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
        })
}

/// Names each record of one transcript, read in order.
///
/// The files Claude Code reads back in after compaction are attachments
/// like those made at the prompt, told apart only by descending from the compaction
/// summary through `parentUuid`. A classifier remembers that chain, so it
/// sees those as `reread_file` when it has seen the records before them;
/// a file whose chain began out of its view reads as `file`.
#[derive(Debug, Default)]
pub struct Classifier {
    after_compaction: HashSet<String>,
}

impl Classifier {
    /// A classifier that has seen no records.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The kind of `rec`, the next record of this transcript.
    pub fn name<'a>(&mut self, rec: &'a Value) -> Cow<'a, str> {
        let t = rec.get("type");
        let name = match t.and_then(Value::as_str) {
            Some("user") => {
                if flag(rec, "isCompactSummary") {
                    self.remember(rec);
                    "continuation"
                } else {
                    match body_message(rec) {
                        Some(text) if !text.is_empty() => from_text(&text, rec),
                        _ if has_result(rec) => "tool_result",
                        _ => added(rec).unwrap_or("injected"),
                    }
                }
            }
            Some("assistant") => {
                let model = rec.get("message").and_then(|m| m.get("model"));
                if flag(rec, "isApiErrorMessage") {
                    "api_error"
                } else if model.and_then(Value::as_str) == Some("<synthetic>") {
                    "synthetic"
                } else {
                    "assistant"
                }
            }
            Some("attachment") => {
                let Some(a) = rec.get("attachment").and_then(Value::as_object) else {
                    return Cow::Borrowed("attachment");
                };
                let sub = str_or(a.get("type"), "attachment");
                if sub != "file" {
                    return sub;
                }
                let parent = rec.get("parentUuid").and_then(Value::as_str);
                if parent.is_some_and(|p| self.after_compaction.contains(p)) {
                    self.remember(rec);
                    "reread_file"
                } else if flag(rec, "isSidechain") {
                    "sidechain_file"
                } else {
                    "file"
                }
            }
            Some("system") => return str_or(rec.get("subtype"), "system"),
            Some("queue-operation") => {
                let op = rec.get("operation");
                match op.and_then(Value::as_str) {
                    Some("enqueue") => match body_queued(rec) {
                        None => "queued_empty",
                        Some(text) => match from_text(text, rec) {
                            "user" => "queued",
                            other => other,
                        },
                    },
                    Some("dequeue") => "queue_dequeue",
                    Some("remove") => "queue_remove",
                    _ => {
                        let op = op.map_or(Cow::Borrowed("None"), encode::text);
                        return Cow::Owned(format!("queue_{op}"));
                    }
                }
            }
            _ => return str_or(t, "untyped"),
        };
        Cow::Borrowed(name)
    }

    fn remember(&mut self, rec: &Value) {
        let uuid = rec.get("uuid").map_or(Cow::Borrowed("None"), encode::text);
        self.after_compaction.insert(uuid.into_owned());
    }
}

/// Kinds this module derives from more than one field, or names itself, so no
/// single literal marks their records.
fn derived(name: &str) -> bool {
    CONVERSATION.iter().any(|&(n, _)| n == name)
        || INJECTED.iter().any(|&(n, _)| n == name)
        || matches!(
            name,
            "interrupted"
                | "continuation"
                | "reread_file"
                | "sidechain_file"
                | "meta"
                | "injected"
                | "api_error"
                | "synthetic"
                | "queued_empty"
                | "untyped"
                | "attachment"
                | "system"
        )
}

/// A lowercase literal every record of kind `pattern` contains, quoted as
/// JSON writes it, for the scan's prefilter; `None` for a glob or a derived
/// kind.
#[must_use]
pub fn literal(pattern: &str) -> Option<String> {
    if pattern.contains(['*', '?', '[']) || derived(pattern) || pattern.starts_with("queue_") {
        return None;
    }
    Some(format!("\"{}\"", pattern.to_lowercase()))
}

/// Fields every record carries, which say where it sits, not what it says.
pub const ENVELOPE: [&str; 20] = [
    "type",
    "uuid",
    "parentUuid",
    "logicalParentUuid",
    "sessionId",
    "session_id",
    "timestamp",
    "cwd",
    "version",
    "gitBranch",
    "userType",
    "isSidechain",
    "entrypoint",
    "slug",
    "requestId",
    "promptId",
    "isMeta",
    "rendered",
    "renderedRole",
    "renderedBesideToolResult",
];

/// `s` without a leading `<system-reminder>` tag and its newline, and
/// without a trailing `</system-reminder>` tag and the newline before it.
fn strip_reminder(s: &str) -> &str {
    let s = s
        .trim_start_matches(is_space)
        .strip_prefix("<system-reminder>")
        .map_or(s, |rest| rest.strip_prefix('\n').unwrap_or(rest));
    s.trim_end_matches(is_space)
        .strip_suffix("</system-reminder>")
        .map_or(s, |rest| rest.strip_suffix('\n').unwrap_or(rest))
}

/// What a record says, as `tx records` shows it.
///
/// An attachment Claude Code rendered for the model shows that rendering,
/// the text the model saw. Otherwise a message shows as `tx cite` renders
/// it, and any other record as its fields, one `key: value` per line.
#[must_use]
pub fn text(rec: &Value) -> Cow<'_, str> {
    if let Some(shown) = rec.get("rendered").and_then(Value::as_array) {
        let parts: Vec<&str> = shown
            .iter()
            .filter_map(|x| x.get("content")?.as_str())
            .map(strip_reminder)
            .collect();
        if !parts.is_empty() {
            return Cow::Owned(parts.join("\n"));
        }
    }
    if let Some(msg) = rec.get("message").and_then(Value::as_object) {
        return match msg.get("content") {
            Some(c) => cite::content(c),
            None => Cow::Borrowed(""),
        };
    }
    let Some(obj) = rec.as_object() else {
        return Cow::Owned(cite::fields(rec));
    };
    let mut rest: Map<String, Value> = obj
        .iter()
        .filter(|(k, _)| !ENVELOPE.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if rec.get("type").and_then(Value::as_str) == Some("attachment")
        && let Some(Value::Object(a)) = rest.get("attachment")
    {
        let mut merged: Map<String, Value> = a
            .iter()
            .filter(|(k, _)| *k != "type")
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        rest.shift_remove("attachment");
        // A key in both keeps its attachment position and takes the record's value.
        for (k, v) in rest {
            merged.insert(k, v);
        }
        rest = merged;
    }
    let head = rest.shift_remove("content").filter(truthy);
    rest.shift_remove("subtype");
    let body = if rest.is_empty() {
        String::new()
    } else {
        cite::fields(&Value::Object(rest.clone()))
    };
    match head {
        Some(Value::String(head)) => Cow::Owned(if body.is_empty() {
            head
        } else {
            format!("{head}\n{body}")
        }),
        Some(head) => {
            let mut with_head = Map::with_capacity(rest.len() + 1);
            with_head.insert("content".to_owned(), head);
            with_head.extend(rest);
            Cow::Owned(cite::fields(&Value::Object(with_head)))
        }
        None => Cow::Owned(body),
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    fn ts(minute: u32) -> String {
        format!("2026-10-01T10:{minute:02}:00.000Z")
    }

    fn with(mut rec: Value, extra: Value) -> Value {
        if let (Some(o), Value::Object(e)) = (rec.as_object_mut(), extra) {
            o.extend(e);
        }
        rec
    }

    fn user(minute: u32, text: &str, extra: Value) -> Value {
        with(
            json!({
                "type": "user",
                "timestamp": ts(minute),
                "cwd": "/work",
                "isSidechain": false,
                "message": {"role": "user", "content": text},
            }),
            extra,
        )
    }

    fn said(minute: u32, text: &str) -> Value {
        json!({
            "type": "assistant",
            "timestamp": ts(minute),
            "cwd": "/work",
            "isSidechain": false,
            "message": {"id": "msg_9", "role": "assistant", "content": [{"type": "text", "text": text}]},
        })
    }

    fn attachment(minute: u32, sub: &str, uuid: &str, parent: Option<&str>, body: Value) -> Value {
        let uuid = if uuid.is_empty() {
            format!("a{minute}")
        } else {
            uuid.to_owned()
        };
        let a = with(json!({"type": sub}), body);
        json!({
            "type": "attachment",
            "timestamp": ts(minute),
            "uuid": uuid,
            "parentUuid": parent,
            "attachment": a,
        })
    }

    fn system(minute: u32, sub: &str, content: &str, extra: Value) -> Value {
        with(
            json!({"type": "system", "subtype": sub, "timestamp": ts(minute), "content": content}),
            extra,
        )
    }

    fn none() -> Value {
        json!({})
    }

    fn api_error() -> Value {
        with(
            said(5, "API Error: deploy refused"),
            json!({"isApiErrorMessage": true}),
        )
    }

    fn synthetic() -> Value {
        let mut rec = said(6, "No response requested.");
        rec["message"]["model"] = json!("<synthetic>");
        rec
    }

    #[rstest]
    #[case::user(user(0, "deploy the app", none()), "user")]
    #[case::interrupted(user(0, "[Request interrupted by user]", none()), "interrupted")]
    #[case::meta(user(0, "Check whether the build finished", json!({"isMeta": true})), "meta")]
    #[case::task(
        user(0, "<task-notification>done</task-notification>", none()),
        "task_notification"
    )]
    #[case::local_command(
        user(0, "<local-command-caveat>x</local-command-caveat>", json!({"isMeta": true})),
        "local_command"
    )]
    #[case::assistant(said(0, "done"), "assistant")]
    #[case::api_error(api_error(), "api_error")]
    #[case::synthetic(synthetic(), "synthetic")]
    #[case::hook(
        attachment(0, "hook_additional_context", "", None, json!({"content": ["x"]})),
        "hook_additional_context"
    )]
    #[case::new_attachment(attachment(0, "brand_new_kind", "", None, none()), "brand_new_kind")]
    #[case::boundary(
        system(0, "compact_boundary", "Conversation compacted", none()),
        "compact_boundary"
    )]
    #[case::queued(json!({"type": "queue-operation", "operation": "enqueue", "content": "deploy"}), "queued")]
    #[case::queue_remove(json!({"type": "queue-operation", "operation": "remove", "content": "deploy"}), "queue_remove")]
    #[case::queue_other(json!({"type": "queue-operation"}), "queue_None")]
    #[case::title(json!({"type": "ai-title", "aiTitle": "t"}), "ai-title")]
    #[case::untyped(json!({"type": null}), "untyped")]
    fn kind_of(#[case] rec: Value, #[case] want: &str) {
        assert_eq!(Classifier::new().name(&rec), want);
    }

    #[test]
    fn a_file_read_back_after_compaction_is_known_by_its_chain() {
        let summary = user(
            1,
            "This session is being continued from a previous conversation.",
            json!({"isCompactSummary": true, "uuid": "s1"}),
        );
        let reread = attachment(
            2,
            "file",
            "f1",
            Some("s1"),
            json!({"filename": "/w/a.py", "content": "deploy here"}),
        );
        let reread_2 = attachment(
            3,
            "file",
            "f2",
            Some("f1"),
            json!({"filename": "/w/b.py", "content": "deploy there"}),
        );
        let attached = attachment(
            4,
            "file",
            "f3",
            Some("u9"),
            json!({"filename": "/w/c.py", "content": "deploy this"}),
        );
        let mut c = Classifier::new();
        let got: Vec<String> = [&summary, &reread, &reread_2, &attached]
            .into_iter()
            .map(|r| c.name(r).into_owned())
            .collect();
        assert_eq!(got, ["continuation", "reread_file", "reread_file", "file"]);
    }

    #[test]
    fn only_listed_conversation_kinds_reach_the_verbs() {
        assert!(kind("user").conversation);
        assert!(!kind("hook_success").conversation);
        assert!(!kind("brand_new_kind").conversation);
        assert!(kind("compact_boundary").marker);
    }

    #[rstest]
    #[case::listed("hook_success", Some("\"hook_success\""))]
    #[case::dashed("ai-title", Some("\"ai-title\""))]
    #[case::glob("hook_*", None)]
    #[case::derived("reread_file", None)]
    #[case::queue("queue_remove", None)]
    fn literal_of(#[case] pattern: &str, #[case] want: Option<&str>) {
        assert_eq!(literal(pattern).as_deref(), want);
    }

    #[test]
    fn text_shows_what_the_model_saw() {
        let rec = with(
            attachment(0, "date", "", None, json!({"date": "2026-10-01"})),
            json!({"rendered": [{"content": "<system-reminder>\nToday's date is 2026-10-01.\n</system-reminder>"}]}),
        );
        assert_eq!(text(&rec), "Today's date is 2026-10-01.");
    }

    #[test]
    fn text_of_an_unrendered_record_is_its_fields() {
        let rec = system(0, "turn_duration", "", json!({"durationMs": 75677}));
        assert_eq!(text(&rec), "durationMs: 75677");
        assert_eq!(
            text(&json!({"type": "ai-title", "aiTitle": "Deploy work"})),
            "aiTitle: Deploy work"
        );
    }

    #[test]
    fn text_puts_attachment_fields_first_and_content_on_top() {
        let rec = attachment(
            0,
            "hook_success",
            "",
            None,
            json!({"content": "ran", "hookName": "h"}),
        );
        assert_eq!(text(&rec), "ran\nhookName: h");
        let rec = attachment(
            0,
            "hook_additional_context",
            "",
            None,
            json!({"content": ["x"]}),
        );
        assert_eq!(text(&rec), "content: [\"x\"]");
    }
}

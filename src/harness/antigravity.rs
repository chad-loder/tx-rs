//! Google Antigravity: one directory per conversation,
//! `<app data>/brain/<id>/`, whose `.system_generated/logs/` holds the
//! conversation as one JSON step per line.
//!
//! A step is written once, when it ends, in step order. A model turn
//! (`PLANNER_RESPONSE`) ends before its tools run, so the steps after one
//! with K calls are those calls' results, in call order. Results carry no
//! id and no tool name; that position is what pairs them. So a call takes
//! the index of the step that answers it as its id, and each line reads
//! without the ones before it.
//!
//! Corpus traps:
//!
//! - `transcript.jsonl` is the same log cut down: long fields truncated,
//!   each tool argument re-encoded as a JSON string, and some steps left
//!   out. `transcript_full.jsonl` is read when it exists.
//! - `logs/chunks/` holds the same bytes again, cut every 100 KiB, mid-line.
//! - A tool result's type is `GENERIC` from the app and the CLI, but other
//!   surfaces give each tool its own type. A result is any step the model
//!   caused that is not its own turn.
//! - No step says where the conversation started. Its workspaces are in the
//!   app data directory's `*_summaries_proto.pb`, read only for `--cwd`.
//! - A file the user attached is a copy under the conversation's
//!   `.user_uploaded/`, named by the harness; the prompt's step points at it
//!   in `media` and holds none of its text.
//! - `content` is the step as the model saw it, so a prompt arrives wrapped
//!   in `<USER_REQUEST>` beside blocks the harness added.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::str;

use prost::Message as _;
use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

use super::{Dir, Harness, Launch, Lines, Opening, Started, Tools, Translate, shape};
use crate::paths::{self, Env, join};
use crate::reads;
use crate::shell::{Shell, status_after};

/// The directory in a conversation's own that the harness writes.
const HARNESS_DIR: &str = ".system_generated";
/// The directory in a conversation's own that holds the files attached to
/// its prompts.
const UPLOADS: &str = ".user_uploaded";
/// From a conversation's directory to its transcripts.
const LOGS: &str = "/.system_generated/logs/";
/// How an app data directory's lists of its conversations end their names.
const SUMMARIES: &str = "_summaries_proto.pb";
/// The whole log.
const FULL: &str = "transcript_full.jsonl";
/// The log cut down for the agent to read.
const COMPACT: &str = "transcript.jsonl";

/// The app data directory of each surface, under `~/.gemini`: the app, the
/// CLI and the IDE.
const SURFACES: [&str; 3] = ["antigravity", "antigravity-cli", "antigravity-ide"];

/// The block of a prompt that holds what the user typed.
const REQUEST: &str = "USER_REQUEST";
/// The lines a tool result opens with: when the tool started and ended.
const RESULT_HEADERS: [&str; 2] = ["Created At: ", "Completed At: "];

/// Antigravity's transcripts.
pub static HARNESS: Harness = Harness {
    name: "antigravity",
    session_var: "ANTIGRAVITY_CONVERSATION_ID",
    roots,
    owns: |path| conversation(path).is_some(),
    dir,
    logical: |path| match conversation(path) {
        Some((dir, _)) => Cow::Owned(format!("{dir}.jsonl")),
        None => Cow::Borrowed(path),
    },
    lines: Lines {
        opens: None,
        stamp: br#""created_at":""#,
        types: &[("user", "USER_INPUT"), ("assistant", "PLANNER_RESPONSE")],
        call: br#""tool_calls""#,
        attached: Some(br#""media":["#),
        model: None,
        // A model turn, or anything the model caused.
        tooling: &[br#""source":"MODEL""#],
        before_span: &[br#""tool_calls""#],
    },
    launch: Launch {
        started: Started::Recorded {
            entry,
            read: summaries,
        },
        folders: None,
    },
    tools: Tools {
        shells: &[("run_command", &RUN_COMMAND)],
        readers: &["read_file"],
        read,
    },
    kinds: &[],
    opening: |_| Opening::default(),
    translator: |source| {
        let path = source.path.as_str();
        Some(Box::new(Steps {
            compact: path.ends_with(&format!("/{COMPACT}")),
            uploads: path
                .rsplit_once(LOGS)
                .map(|(conversation, _)| format!("{conversation}/{UPLOADS}/")),
        }))
    },
};

/// `run_command`, which reports every command's status, zero included, as
/// a leading `Command exited with code N.`.
pub static RUN_COMMAND: Shell = Shell {
    command: "CommandLine",
    cwd: Some("Cwd"),
    exit: |text| match status_after(text, "Command exited with code ")? {
        (status, after) if after.starts_with('.') => Some(status),
        _ => None,
    },
};

/// What a call to `read_file` reads: `StartLine` and `EndLine` are 1-based
/// and inclusive.
fn read(name: &str, input: &Map<String, Value>) -> Option<reads::Read> {
    (name == "read_file").then(|| reads::Read {
        path: reads::str_or_empty(input, "Path"),
        start: reads::nonzero(input.get("StartLine")),
        end: reads::nonzero(input.get("EndLine")),
        via: name.to_owned(),
    })
}

/// The conversation directory and file name of a transcript path.
fn conversation(path: &str) -> Option<(&str, &str)> {
    let (dir, name) = path.rsplit_once(LOGS)?;
    matches!(name, FULL | COMPACT).then_some((dir, name))
}

/// `brain` under the app data directory a session names, else under each
/// surface's that exists.
fn roots(env: &dyn Env) -> Vec<String> {
    if let Some(dir) = env
        .var("ANTIGRAVITY_APP_DATA_DIR")
        .filter(|d| !d.is_empty())
    {
        return vec![join(&dir, "brain")];
    }
    let gemini = join(&paths::home(&env), ".gemini");
    let all = SURFACES.map(|s| join(&join(&gemini, s), "brain"));
    let found: Vec<String> = all
        .iter()
        .filter(|d| Path::new(d).is_dir())
        .cloned()
        .collect();
    if found.is_empty() {
        all[..1].to_vec()
    } else {
        found
    }
}

/// A directory with a [`HARNESS_DIR`] is one conversation: its whole log,
/// else its compact one. Nothing else in it is a transcript.
fn dir(dir: &str, subdirs: &[String]) -> Dir {
    if !subdirs.iter().any(|d| d == HARNESS_DIR) {
        return Dir::Plain;
    }
    Dir::Session(
        [FULL, COMPACT]
            .into_iter()
            .map(|name| format!("{dir}{LOGS}{name}"))
            .find(|path| Path::new(path).is_file()),
    )
}

/// The app data directory that lists the conversation whose transcript is at
/// `path`, and the conversation's id.
fn entry(path: &str) -> Option<(String, String)> {
    let (conversation, _) = path.rsplit_once(LOGS)?;
    let (brain, id) = conversation.rsplit_once('/')?;
    let (app, _) = brain.rsplit_once('/')?;
    Some((app.to_owned(), id.to_owned()))
}

// The schema of `<app data>/*_summaries_proto.pb`, reverse engineered.
//
// Nothing publishes it. The field numbers below were read off the bytes of
// `agyhub_summaries_proto.pb` (the app, 2.40.0) and
// `jetbox_summaries_proto.pb` (the `agy` CLI, 1.5.29), and checked against
// the `conversation_summaries` table of `conversation_summaries.db`, which
// holds the same facts under column names. The structs name only the fields
// tx reads; prost skips the rest. What the rest were seen to hold:
//
//   Summaries
//     1  repeated Listed
//     2  repeated { 1: conversation id, 2: a time in seconds }; the app's
//        file only, meaning unknown
//   Listed
//     1  conversation id, the name of its directory under `brain/`
//     2  Summary
//   Summary
//     1  title, or the prompt while untitled
//     2  step count
//     3  last modified { 1: seconds, 2: nanos }
//     4  trajectory id
//     7  created, 10 last user input, both { seconds, nanos }
//     9  repeated Workspace; absent when started outside a project
//     15 { 1: title }
//     17 { 1: Workspace, 6: conversation id, 7: workspace URI,
//          18: project id, e.g. `default-cli-project`, `outside-of-project` }
//   Workspace
//     1  `file://` URI, percent-encoded
//     3  a string, seen empty
//
// A renumbering upstream shows as `--cwd` matching no Antigravity
// conversation; nothing else reads these files.

/// An app data directory's list of its conversations: the `Summaries`
/// message, as much of it as tx reads.
#[derive(Clone, PartialEq, prost::Message)]
struct Summaries {
    /// Field 1: one entry per conversation.
    #[prost(message, repeated, tag = "1")]
    conversations: Vec<Listed>,
}

/// One conversation in [`Summaries`].
#[derive(Clone, PartialEq, prost::Message)]
struct Listed {
    /// Field 1: the conversation's id.
    #[prost(string, tag = "1")]
    id: String,
    /// Field 2: what is known of it.
    #[prost(message, optional, tag = "2")]
    summary: Option<Summary>,
}

/// What [`Summaries`] says of a conversation.
#[derive(Clone, PartialEq, prost::Message)]
struct Summary {
    /// Field 9: each directory the conversation was opened on; none when
    /// it was started outside a project.
    #[prost(message, repeated, tag = "9")]
    workspaces: Vec<Workspace>,
}

/// A directory a conversation was opened on.
#[derive(Clone, PartialEq, prost::Message)]
struct Workspace {
    /// Field 1: the directory as a percent-encoded `file://` URI.
    #[prost(string, tag = "1")]
    uri: String,
}

/// Every conversation the summaries in app data directory `app` list, with
/// the workspaces it was started in.
fn summaries(app: &str) -> HashMap<String, Vec<String>> {
    fs::read_dir(app)
        .into_iter()
        .flatten()
        .flatten()
        .map(|file| file.path())
        .filter(|path| path.to_string_lossy().ends_with(SUMMARIES))
        .filter_map(|path| Summaries::decode(&fs::read(path).ok()?[..]).ok())
        .flat_map(|list| list.conversations)
        .map(|listed| {
            let workspaces = listed.summary.unwrap_or_default().workspaces;
            let dirs = workspaces.iter().filter_map(|w| file_path(&w.uri));
            (listed.id, dirs.collect())
        })
        .collect()
}

/// The path a `file://` URI names, percent-decoded and in NFC.
fn file_path(uri: &str) -> Option<String> {
    let mut bytes = uri.strip_prefix("file://")?.bytes();
    let mut path = Vec::new();
    while let Some(byte) = bytes.next() {
        path.push(if byte == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            u8::from_str_radix(str::from_utf8(&hex).ok()?, 16).ok()?
        } else {
            byte
        });
    }
    Some(String::from_utf8(path).ok()?.nfc().collect())
}

/// One transcript's steps.
#[derive(Debug, Default)]
struct Steps {
    /// Whether tool arguments are JSON strings to decode.
    compact: bool,
    /// The directory holding the conversation's attached files, with its
    /// closing slash.
    uploads: Option<String>,
}

impl Translate for Steps {
    fn record(&self, mut step: Map<String, Value>) -> Value {
        let index = step.get("step_index").and_then(Value::as_i64);
        let ty = text(&step, "type").to_owned();
        let at = step.remove("created_at").unwrap_or(Value::Null);
        match ty.as_str() {
            "USER_INPUT" => shape::turn("user", &at, self.prompt(&step)),
            "PLANNER_RESPONSE" => self.turn(&mut step, index, &at),
            _ if text(&step, "source") == "MODEL" => {
                shape::turn("user", &at, vec![result(&step, index)])
            }
            // The harness's own steps keep their fields, under their type.
            _ => {
                step.remove("step_index");
                step.insert("type".into(), ty.to_lowercase().into());
                step.insert("timestamp".into(), at);
                Value::Object(step)
            }
        }
    }
}

impl Steps {
    /// A prompt as blocks: what the user typed as text, then each block the
    /// harness added under its own tag, which only `cite` shows, then each
    /// file the user attached.
    ///
    /// An attached file is copied into the conversation's [`UPLOADS`] and
    /// the step holds only that copy's path and type, under `media`. The
    /// file's text is nowhere else; the name it had is only in the
    /// conversation's database, which tx does not read. The copy is looked
    /// for by name beside this transcript, wherever the step says it was.
    fn prompt(&self, step: &Map<String, Value>) -> Vec<Value> {
        let mut blocks = Vec::new();
        let mut rest = text(step, "content").trim();
        while !rest.is_empty() {
            let Some((tag, body, after)) = tagged(rest) else {
                blocks.push(shape::text(rest));
                break;
            };
            let body = body.trim_matches('\n');
            blocks.push(if tag == REQUEST {
                shape::text(body)
            } else {
                shape::added(&tag.to_lowercase(), body)
            });
            rest = after.trim_start();
        }
        let media = step.get("media").and_then(Value::as_array);
        blocks.extend(media.into_iter().flatten().map(|file| {
            let part = |key| file.get(key).and_then(Value::as_str).unwrap_or("");
            let name = part("uri").rsplit('/').next().unwrap_or("");
            let path = self.uploads.as_ref().map(|dir| format!("{dir}{name}"));
            shape::file(part("mime_type"), path.as_deref())
        }));
        blocks
    }

    /// A model turn: thinking, text, then each call. A call's
    /// id is the index of the step that answers it: the results of a turn
    /// are the steps after it, in the order of its calls.
    fn turn(&self, step: &mut Map<String, Value>, index: Option<i64>, at: &Value) -> Value {
        let mut content = Vec::new();
        let said = |key| Some(text(step, key)).filter(|said| !said.is_empty());
        content.extend(said("thinking").map(shape::thinking));
        content.extend(said("content").map(shape::text));
        let calls = match step.remove("tool_calls") {
            Some(Value::Array(calls)) => calls,
            _ => Vec::new(),
        };
        for (answer, mut call) in (1..).zip(calls) {
            let mut input = call.get_mut("args").map(Value::take).unwrap_or_default();
            if let (true, Value::Object(args)) = (self.compact, &mut input) {
                args.values_mut().for_each(decode);
            }
            content.push(shape::tool_use(
                index.map(|turn| step_id(turn + answer)),
                call.get_mut("name").map(Value::take),
                input,
            ));
        }
        let mut turn = shape::turn("assistant", at, content);
        let message = &mut turn["message"];
        if let Some(model) = step.remove("model") {
            message["model"] = model;
        }
        let usage: Map<String, Value> = [
            ("input_tokens", "input_tokens"),
            ("output_tokens", "output_tokens"),
            ("cache_read_tokens", "cache_read_input_tokens"),
        ]
        .into_iter()
        .filter_map(|(theirs, ours)| Some((ours.to_owned(), step.remove(theirs)?)))
        .collect();
        if !usage.is_empty() {
            message["usage"] = usage.into();
        }
        turn
    }
}

/// A tool's step as a result block, under its own step's id. A step that did
/// not end `DONE` failed.
fn result(step: &Map<String, Value>, index: Option<i64>) -> Value {
    let failed = matches!(
        text(step, "status"),
        "ERROR" | "CANCELED" | "INTERRUPTED" | "INVALID"
    );
    let id = index.map(|index| step_id(index).into());
    shape::tool_result(id, output(text(step, "content")), failed)
}

/// The id a call and its result share: the index of the result's step.
fn step_id(index: i64) -> String {
    format!("step{index}")
}

/// A string field of a step, "" when it has none.
fn text<'a>(step: &'a Map<String, Value>, key: &str) -> &'a str {
    step.get(key).and_then(Value::as_str).unwrap_or("")
}

/// A compact log's argument, a JSON string, as the value it encodes; one cut
/// short stays the string it is.
fn decode(arg: &mut Value) {
    if let Some(decoded) = arg.as_str().and_then(|s| serde_json::from_str(s).ok()) {
        *arg = decoded;
    }
}

/// A tool's output without the lines that time it.
fn output(content: &str) -> &str {
    let mut rest = content;
    while let Some((line, after)) = rest.split_once('\n')
        && RESULT_HEADERS.iter().any(|h| line.starts_with(h))
    {
        rest = after;
    }
    rest
}

/// `<TAG>body</TAG>` at the start of `text`: the tag, the body and what
/// follows.
fn tagged(text: &str) -> Option<(&str, &str, &str)> {
    let (tag, after) = text.strip_prefix('<')?.split_once('>')?;
    let named = !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_uppercase() || b == b'_');
    let (body, after) = after.split_once(&format!("</{tag}>"))?;
    named.then_some((tag, body, after))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::harness::Reader;
    use crate::kinds::Classifier;
    use crate::record::body_message;

    fn read(steps: &[Value]) -> Vec<Value> {
        let reader = Reader(Some(Box::new(Steps::default())));
        steps
            .iter()
            .map(|s| reader.parse(s.to_string().as_bytes()).unwrap())
            .collect()
    }

    fn step(index: i64, source: &str, ty: &str, rest: Value) -> Value {
        let mut step = json!({"step_index": index, "source": source, "type": ty,
            "status": "DONE", "created_at": "2026-12-12T06:30:56Z"});
        if let (Some(s), Value::Object(r)) = (step.as_object_mut(), rest) {
            s.extend(r);
        }
        step
    }

    #[test]
    fn a_prompt_is_the_users_request() {
        let content = "<USER_REQUEST>\nship it\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe time is 10.\n</ADDITIONAL_METADATA>";
        let recs = read(&[step(
            0,
            "USER_EXPLICIT",
            "USER_INPUT",
            json!({"content": content}),
        )]);
        assert_eq!(recs[0]["timestamp"], "2026-12-12T06:30:56Z");
        assert_eq!(body_message(&recs[0]).as_deref(), Some("ship it"));
        assert_eq!(Classifier::new().name(&recs[0]), "user");
        assert_eq!(
            recs[0]["message"]["content"][1],
            json!({"type": "additional_metadata", "text": "The time is 10."})
        );
    }

    #[test]
    fn an_untagged_prompt_is_all_request() {
        let steps = Steps {
            compact: false,
            uploads: Some("/here/c1/.user_uploaded/".to_owned()),
        };
        let blocks = |step: Value| steps.prompt(step.as_object().unwrap());
        assert_eq!(
            blocks(json!({"content": "just this <b>"})),
            [json!({"type": "text", "text": "just this <b>"})]
        );
        assert_eq!(blocks(json!({"content": ""})), [Value::Null; 0]);
        assert_eq!(
            blocks(
                json!({"content": "<USER_REQUEST>\nread this\n</USER_REQUEST>",
                "media": [{"mime_type": "text/markdown", "uri": "/b/c1/.user_uploaded/media_1_a.md"}]})
            ),
            [
                json!({"type": "text", "text": "read this"}),
                json!({"type": "file", "media_type": "text/markdown",
                    "path": "/here/c1/.user_uploaded/media_1_a.md"}),
            ]
        );
    }

    #[test]
    fn results_answer_the_calls_before_them_in_order() {
        let recs = read(&[
            step(
                4,
                "MODEL",
                "PLANNER_RESPONSE",
                json!({
                    "model": "m", "input_tokens": 9, "cache_read_tokens": 4, "output_tokens": 2,
                    "thinking": "hm", "content": "",
                    "tool_calls": [
                        {"name": "read_file", "args": {"Path": "/a"}},
                        {"name": "run_command", "args": {"CommandLine": "ls"}},
                    ],
                }),
            ),
            step(
                5,
                "MODEL",
                "GENERIC",
                json!({"content": "Created At: x\nCompleted At: y\nShowing lines 1-1 of 1\n1: a"}),
            ),
            step(
                6,
                "MODEL",
                "RUN_COMMAND",
                json!({"status": "ERROR", "content": "denied"}),
            ),
            step(7, "MODEL", "GENERIC", json!({"content": "stray"})),
        ]);
        let message = &recs[0]["message"];
        assert_eq!(
            message["usage"],
            json!({"input_tokens": 9, "output_tokens": 2, "cache_read_input_tokens": 4})
        );
        assert_eq!(
            message["content"],
            json!([
                {"type": "thinking", "thinking": "hm"},
                {"type": "tool_use", "id": "step5", "name": "read_file", "input": {"Path": "/a"}},
                {"type": "tool_use", "id": "step6", "name": "run_command", "input": {"CommandLine": "ls"}},
            ])
        );
        assert_eq!(
            recs[1]["message"]["content"][0],
            json!({"type": "tool_result", "tool_use_id": "step5", "content": "Showing lines 1-1 of 1\n1: a"})
        );
        assert_eq!(
            recs[2]["message"]["content"][0],
            json!({"type": "tool_result", "tool_use_id": "step6", "content": "denied", "is_error": true})
        );
        assert_eq!(
            recs[3]["message"]["content"][0],
            json!({"type": "tool_result", "tool_use_id": "step7", "content": "stray"})
        );
        assert_eq!(Classifier::new().name(&recs[1]), "tool_result");
    }

    #[test]
    fn a_harness_step_keeps_its_fields_under_its_type() {
        let recs = read(&[step(
            3,
            "SYSTEM",
            "EPHEMERAL_MESSAGE",
            json!({"content": "be brief"}),
        )]);
        assert_eq!(
            recs[0],
            json!({"source": "SYSTEM", "type": "ephemeral_message", "status": "DONE",
                "content": "be brief", "timestamp": "2026-12-12T06:30:56Z"})
        );
        assert_eq!(Classifier::new().name(&recs[0]), "ephemeral_message");
    }

    #[test]
    fn a_compact_logs_arguments_are_decoded_unless_cut() {
        let reader = Reader(Some(Box::new(Steps {
            compact: true,
            uploads: None,
        })));
        let turn = step(
            0,
            "MODEL",
            "PLANNER_RESPONSE",
            json!({"tool_calls": [{"name": "t", "args": {"Path": "\"/a\"", "N": "5", "Cut": "\"/lo"}}]}),
        );
        let rec = reader.parse(turn.to_string().as_bytes()).unwrap();
        assert_eq!(
            rec["message"]["content"][0]["input"],
            json!({"Path": "/a", "N": 5, "Cut": "\"/lo"})
        );
    }

    #[test]
    fn a_conversation_directory_gives_its_whole_log() {
        let tmp = tempfile::tempdir().unwrap();
        let conv = tmp.path().join("brain/c1");
        let logs = conv.join(".system_generated/logs");
        fs::create_dir_all(logs.join("chunks/transcript")).unwrap();
        fs::write(logs.join(COMPACT), "").unwrap();
        let conv = conv.to_string_lossy().into_owned();
        let subdirs = [HARNESS_DIR.to_owned(), "scratch".to_owned()];
        let log = |name: &str| Dir::Session(Some(format!("{conv}{LOGS}{name}")));
        assert_eq!(dir(&conv, &subdirs), log(COMPACT));
        fs::write(logs.join(FULL), "").unwrap();
        assert_eq!(dir(&conv, &subdirs), log(FULL));
        assert_eq!(dir(&conv, &subdirs[1..]), Dir::Plain);
        assert_eq!(dir("/nowhere", &subdirs), Dir::Session(None));
    }

    #[test]
    fn summaries_list_each_conversations_workspaces() {
        let listed = |id: &str, uris: &[&str]| Listed {
            id: id.to_owned(),
            summary: Some(Summary {
                workspaces: uris
                    .iter()
                    .map(|&uri| Workspace {
                        uri: uri.to_owned(),
                    })
                    .collect(),
            }),
        };
        let list = |conversations: Vec<Listed>| Summaries { conversations }.encode_to_vec();
        let uris = [
            "file:///w/my%20app",
            "file:///w/caf%C3%A9",
            "https://not.a/file",
        ];
        let tmp = tempfile::tempdir().unwrap();
        // Fields tx does not read, here a varint numbered 2, are skipped.
        let mut app_list = vec![0x10, 0x96, 0x01];
        app_list.extend(list(vec![listed("c1", &uris), listed("c2", &[])]));
        fs::write(tmp.path().join("agyhub_summaries_proto.pb"), app_list).unwrap();
        let cli_list = list(vec![listed("c3", &["file:///w/late"])]);
        fs::write(tmp.path().join("jetbox_summaries_proto.pb"), cli_list).unwrap();
        fs::write(tmp.path().join("cut_summaries_proto.pb"), [0x0a, 0x7f, 1]).unwrap();
        fs::write(tmp.path().join("other.pb"), list(vec![listed("c4", &uris)])).unwrap();
        let app = tmp.path().to_string_lossy();
        assert_eq!(
            summaries(&app),
            HashMap::from([
                (
                    "c1".to_owned(),
                    vec!["/w/my app".to_owned(), "/w/café".to_owned()]
                ),
                ("c2".to_owned(), vec![]),
                ("c3".to_owned(), vec!["/w/late".to_owned()]),
            ])
        );
        assert_eq!(summaries("/nowhere"), HashMap::new());
        let log = format!("{app}/brain/c1{LOGS}{FULL}");
        assert_eq!(entry(&log), Some((app.into_owned(), "c1".to_owned())));
        assert_eq!(entry("/p/-w/c1.jsonl"), None);
    }

    #[test]
    fn roots_follow_the_session_then_the_surfaces() {
        let env = |vars: &[(&str, &str)]| -> HashMap<String, String> {
            vars.iter()
                .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                .collect()
        };
        assert_eq!(
            roots(&env(&[(
                "ANTIGRAVITY_APP_DATA_DIR",
                "/h/.gemini/antigravity-cli"
            )])),
            ["/h/.gemini/antigravity-cli/brain"]
        );
        let home = tempfile::tempdir().unwrap();
        let h = home.path().to_string_lossy().into_owned();
        assert_eq!(
            roots(&env(&[("HOME", &h)])),
            [format!("{h}/.gemini/antigravity/brain")]
        );
        fs::create_dir_all(home.path().join(".gemini/antigravity-cli/brain")).unwrap();
        assert_eq!(
            roots(&env(&[("HOME", &h)])),
            [format!("{h}/.gemini/antigravity-cli/brain")]
        );
    }
}

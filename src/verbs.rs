//! The search verbs: given one parsed record and the [`Query`], each yields
//! a [`Hit`] per thing in the record the query keeps.
//!
//! The scan does everything else: reading files, line and time bounds,
//! timestamps and row layout.

use std::path::Path;

use regex::Regex;
use serde_json::Value;

use crate::encode;
use crate::error::Result;
use crate::filter::Filter;
use crate::fnmatch;
use crate::harness;
use crate::pattern::Patterns;
use crate::record::{
    attached_text, body_attachment, body_message, body_queued, is_user_attachment, sender, truthy,
};
use crate::shell;

/// One matched row's role and text; `tool` for calls, `label` for an
/// attached file's name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Hit {
    /// The row's role column.
    pub role: String,
    /// The matched text.
    pub text: String,
    /// The exact tool name, for calls.
    pub tool: String,
    /// The attached file's name, for an attachment.
    pub label: String,
}

/// A case-insensitive name filter: `--tool`, and `records KIND`.
pub type NameFilter = Filter<Regex, str>;

/// `--tool`/`--exclude-tool` globs, matched case-insensitively. A glob
/// that names one harness's shell names every harness's, and so with their
/// file readers: see [`harness::alike`].
///
/// # Errors
///
/// A glob too large to compile.
pub fn tool_filter<I, E>(globs: I, excludes: E) -> Result<NameFilter>
where
    I: IntoIterator,
    I::Item: AsRef<str>,
    E: IntoIterator,
    E::Item: AsRef<str>,
{
    Filter::new(
        globs,
        excludes,
        |g| fnmatch::compile(&g.to_lowercase()),
        |rx: &Regex, name: &str| {
            let named = |name: &str| rx.is_match(&name.to_lowercase());
            named(name) || harness::alike(name).into_iter().any(named)
        },
    )
}

/// Globs over a name, matched case-insensitively.
///
/// # Errors
///
/// A glob too large to compile.
pub fn name_filter<I, E>(globs: I, excludes: E) -> Result<NameFilter>
where
    I: IntoIterator,
    I::Item: AsRef<str>,
    E: IntoIterator,
    E::Item: AsRef<str>,
{
    Filter::new(
        globs,
        excludes,
        |g| fnmatch::compile(&g.to_lowercase()),
        |rx: &Regex, name: &str| rx.is_match(&name.to_lowercase()),
    )
}

/// What a verb tests each record against.
#[derive(Debug, Default)]
pub struct Query {
    /// The include and exclude patterns.
    pub patterns: Patterns,
    /// `--tool`, when given.
    pub tools: Option<NameFilter>,
    /// Whether `heard` reads attached files.
    pub attachments: bool,
    /// `tx records KIND`: the kinds it shows.
    pub kinds: Option<NameFilter>,
}

/// A search verb.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    /// What the user told the agent: prose and attached files.
    Heard,
    /// What the agent said: its text and thinking.
    Said,
    /// Shell commands.
    Ran,
    /// Any tool call, by its input.
    Called,
}

impl Verb {
    /// The verb a subcommand names; `when` counts what `heard` finds.
    #[must_use]
    pub fn of(sub: &str) -> Option<Self> {
        match sub {
            "heard" | "when" => Some(Self::Heard),
            "said" => Some(Self::Said),
            "ran" => Some(Self::Ran),
            "called" => Some(Self::Called),
            _ => None,
        }
    }

    /// Whether rows are tool calls, with a `tool` column.
    #[must_use]
    pub fn is_call(self) -> bool {
        matches!(self, Self::Ran | Self::Called)
    }

    /// The record types the verb reads, tested before a record is
    /// classified.
    #[must_use]
    pub fn types(self) -> &'static [&'static str] {
        match self {
            Self::Heard => &["user", "queue-operation", "attachment"],
            _ => &["assistant"],
        }
    }

    /// The kinds among those types (see `kinds`) the verb is shown.
    #[must_use]
    pub fn kinds(self) -> &'static [&'static str] {
        match self {
            Self::Heard => &["user", "queued", "file"],
            _ => &["assistant"],
        }
    }

    /// The hits in `rec` the query keeps.
    #[must_use]
    pub fn hits(self, rec: &Value, q: &Query) -> Vec<Hit> {
        match self {
            Self::Heard => heard(rec, q),
            Self::Said => said(rec, q),
            Self::Ran => ran(rec, q),
            Self::Called => called(rec, q),
        }
    }
}

fn heard(rec: &Value, q: &Query) -> Vec<Hit> {
    let text = match rec.get("type").and_then(Value::as_str) {
        Some("user") if !rec.get("isSidechain").is_some_and(truthy) => body_message(rec),
        // The user typed it; whether the harness queued it is no distinction
        // the user makes.
        Some("queue-operation") => body_queued(rec).map(Into::into),
        Some("attachment") if q.attachments && is_user_attachment(rec) => {
            let body = body_attachment(rec);
            if !q.patterns.keeps(&body) {
                return Vec::new();
            }
            let name = rec
                .get("attachment")
                .and_then(|a| a.get("filename"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("?");
            let label = file_name(name);
            return vec![Hit {
                role: "file".into(),
                text: body.into_owned(),
                label: if name.ends_with('/') {
                    String::new()
                } else {
                    label
                },
                ..Hit::default()
            }];
        }
        _ => return Vec::new(),
    };
    let mut hits = match text {
        Some(t) if sender(&t) == "user" && q.patterns.keeps(&t) => vec![Hit {
            role: "user".into(),
            text: t.into_owned(),
            ..Hit::default()
        }],
        _ => Vec::new(),
    };
    // Files a prompt points at, kept outside the transcript.
    if q.attachments {
        let kept = attached_text(rec).filter(|(_, held)| q.patterns.keeps(held));
        hits.extend(kept.map(|(path, held)| Hit {
            role: "file".into(),
            text: held,
            label: file_name(path),
            ..Hit::default()
        }));
    }
    hits
}

/// The last part of a path.
fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

fn said(rec: &Value, q: &Query) -> Vec<Hit> {
    if rec.get("type").and_then(Value::as_str) != Some("assistant") {
        return Vec::new();
    }
    match body_message(rec) {
        Some(t) if q.patterns.keeps(&t) => vec![Hit {
            role: "asst".into(),
            text: t.into_owned(),
            ..Hit::default()
        }],
        _ => Vec::new(),
    }
}

fn ran(rec: &Value, q: &Query) -> Vec<Hit> {
    tool_uses(rec, q.tools.as_ref())
        .filter_map(|(name, args)| {
            let cmd = shell::command(name, args)?;
            q.patterns.keeps(cmd).then(|| Hit {
                role: if name == "Bash" {
                    "bash".into()
                } else {
                    name.to_lowercase()
                },
                text: cmd.to_owned(),
                tool: name.to_owned(),
                label: String::new(),
            })
        })
        .collect()
}

fn called(rec: &Value, q: &Query) -> Vec<Hit> {
    tool_uses(rec, q.tools.as_ref())
        .filter_map(|(name, args)| {
            let mut vals = Vec::new();
            values(args, &mut vals);
            q.patterns.keeps(&vals.join("\n")).then(|| {
                let empty = Value::Object(serde_json::Map::new());
                let shown = if truthy(args) { args } else { &empty };
                Hit {
                    role: if name.is_empty() {
                        "tool".into()
                    } else {
                        name.to_lowercase()
                    },
                    text: encode::json(shown),
                    tool: name.to_owned(),
                    label: String::new(),
                }
            })
        })
        .collect()
}

/// Every scalar in a call's input, as text, depth first; keys are not
/// values, and nulls are skipped.
pub fn values(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => m.values().for_each(|x| values(x, out)),
        Value::Array(a) => a.iter().for_each(|x| values(x, out)),
        Value::String(s) => out.push(s.clone()),
        Value::Null => {}
        other => out.push(encode::json_ascii(other)),
    }
}

/// The name and input of each tool call in an assistant record that
/// `tools` keeps.
pub fn tool_uses<'a>(
    rec: &'a Value,
    tools: Option<&'a NameFilter>,
) -> impl Iterator<Item = (&'a str, &'a Value)> + 'a {
    let blocks = (rec.get("type").and_then(Value::as_str) == Some("assistant"))
        .then(|| rec.get("message")?.get("content")?.as_array())
        .flatten()
        .map_or(&[][..], Vec::as_slice);
    blocks.iter().filter_map(move |b| {
        if b.get("type").and_then(Value::as_str) != Some("tool_use") {
            return None;
        }
        let name = match b.get("name") {
            Some(Value::String(s)) => s.as_str(),
            _ => "",
        };
        if tools.is_some_and(|t| t.is_active() && !t.matches(name)) {
            return None;
        }
        Some((name, b.get("input").unwrap_or(&Value::Null)))
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn all() -> Query {
        Query {
            attachments: true,
            ..Query::default()
        }
    }

    #[test]
    fn heard_skips_sidechain_prompts() {
        let rec = json!({"type": "user", "isSidechain": true, "message": {"content": "do it"}});
        assert_eq!(Verb::Heard.hits(&rec, &all()), []);
    }

    #[test]
    fn heard_reads_queued_text() {
        let rec =
            json!({"type": "queue-operation", "operation": "enqueue", "content": "also this"});
        let hits = Verb::Heard.hits(&rec, &all());
        assert_eq!(hits[0].role, "user");
        assert_eq!(hits[0].text, "also this");
    }

    #[test]
    fn called_shows_input_as_json_with_unicode() {
        let rec = json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": "Edit", "input": {"file_path": "café.py", "n": 1}}
        ]}});
        let hits = Verb::Called.hits(&rec, &all());
        assert_eq!(hits[0].role, "edit");
        assert_eq!(hits[0].text, r#"{"file_path": "café.py", "n": 1}"#);
    }

    #[rstest::rstest]
    #[case::its_own(&["Bash"], &[], "Bash", true)]
    #[case::a_shell_elsewhere(&["Bash"], &[], "exec_command", true)]
    #[case::and_back(&["run_command"], &[], "Bash", true)]
    #[case::a_reader_elsewhere(&["read"], &[], "read_file", true)]
    #[case::by_glob(&["exec*"], &[], "run_command", true)]
    #[case::excluded_alike(&[], &["bash"], "exec_command", false)]
    #[case::no_shell(&["Bash"], &[], "Read", false)]
    #[case::an_mcp_shell_is_its_own(&["Bash"], &[], "mcp__lean-ctx__ctx_shell", false)]
    #[case::any_other(&["Grep"], &[], "Grep", true)]
    fn a_tool_filter_names_what_each_harness_calls_a_tool(
        #[case] globs: &[&str],
        #[case] excludes: &[&str],
        #[case] tool: &str,
        #[case] want: bool,
    ) {
        assert_eq!(tool_filter(globs, excludes).unwrap().matches(tool), want);
    }

    #[test]
    fn ran_filters_by_tool_name() {
        let rec = json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": "Bash", "input": {"command": "ls"}}
        ]}});
        let q = Query {
            tools: Some(name_filter(["read"], [""; 0]).unwrap()),
            ..all()
        };
        assert_eq!(Verb::Ran.hits(&rec, &q), []);
        let q = Query {
            tools: Some(name_filter(["BASH"], [""; 0]).unwrap()),
            ..all()
        };
        assert_eq!(Verb::Ran.hits(&rec, &q)[0].role, "bash");
    }

    #[test]
    fn values_are_depth_first_and_skip_null() {
        let mut out = Vec::new();
        values(&json!({"a": [1, null, "x"], "b": {"c": true}}), &mut out);
        assert_eq!(out, ["1", "x", "true"]);
    }
}

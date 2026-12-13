//! One record's content as readable text, for `tx cite`.
//!
//! Strings print verbatim, never JSON-escaped, so a result's lines are the
//! lines its tool returned. Every block shape a transcript holds has a form
//! here; one it does not know prints as indented JSON under its type, and a
//! value of the wrong type never fails.

use std::borrow::Cow;

use serde_json::{Map, Value};

use crate::abbrev::size;
use crate::encode;
use crate::record::{is_space, truthy};

static NULL: Value = Value::Null;

/// A string as itself, null as nothing, anything else as JSON.
fn text_of(v: &Value) -> Cow<'_, str> {
    match v {
        Value::Null => Cow::Borrowed(""),
        Value::String(s) => Cow::Borrowed(s),
        other => Cow::Owned(encode::json(other)),
    }
}

/// A one-line value as itself; one that would read ambiguously bare, as JSON.
fn scalar(v: &Value) -> Cow<'_, str> {
    match v {
        Value::String(s)
            if !s.is_empty()
                && s.trim_matches(is_space) == s
                && !matches!(s.as_str(), "null" | "true" | "false") =>
        {
            Cow::Borrowed(s)
        }
        other => Cow::Owned(encode::json(other)),
    }
}

/// A tool call's input, one `key: value` line per field.
///
/// A multi-line string is a YAML-style literal block, `key: |` then each of
/// its lines indented two spaces, so a script or heredoc reads as written.
/// A value that is not an object prints as indented JSON.
#[must_use]
pub fn fields(value: &Value) -> String {
    let Value::Object(map) = value else {
        return encode::json_indented(value);
    };
    let mut out: Vec<Cow<'_, str>> = Vec::with_capacity(map.len());
    for (k, v) in map {
        match v {
            Value::String(s) if s.contains('\n') => {
                out.push(Cow::Owned(format!("{k}: |")));
                out.extend(s.split('\n').map(|line| {
                    if line.is_empty() {
                        Cow::Borrowed("")
                    } else {
                        Cow::Owned(format!("  {line}"))
                    }
                }));
            }
            Value::Object(_) | Value::Array(_) => {
                out.push(Cow::Owned(format!("{k}: {}", encode::json(v))));
            }
            _ => out.push(Cow::Owned(format!("{k}: {}", scalar(v)))),
        }
    }
    out.join("\n")
}

fn image(b: &Map<String, Value>) -> String {
    let src = b.get("source").and_then(Value::as_object);
    let field = |key: &str| src.and_then(|s| s.get(key)).filter(|v| truthy(v));
    let what = field("media_type")
        .or_else(|| field("type"))
        .map_or(Cow::Borrowed("?"), encode::text);
    match src.and_then(|s| s.get("data")) {
        // base64 carries 3 bytes in every 4 characters
        Some(Value::String(data)) => {
            format!("[image {what}, {}]", size(data.chars().count() * 3 / 4))
        }
        _ => format!("[image {what}]"),
    }
}

/// A `tool_result`'s content, a string or a list of blocks, as text.
#[must_use]
pub fn result_content(content: &Value) -> Cow<'_, str> {
    match content {
        Value::Array(blocks) => Cow::Owned(blocks.iter().map(block).collect::<Vec<_>>().join("\n")),
        other => text_of(other),
    }
}

/// One content block as text, headed by its type unless it is plain text.
#[must_use]
pub fn block(b: &Value) -> Cow<'_, str> {
    let Value::Object(map) = b else {
        return text_of(b);
    };
    let get = |key: &str| map.get(key).unwrap_or(&NULL);
    let t = get("type");
    let owned = match t.as_str() {
        Some("text") => return text_of(get("text")),
        Some("thinking") => format!("[thinking]\n{}", text_of(get("thinking"))),
        Some("redacted_thinking") => "[redacted_thinking]".to_owned(),
        Some("tool_use") => format!(
            "[tool_use {} {}]\n{}",
            text_of(get("name")),
            text_of(get("id")),
            fields(get("input"))
        ),
        Some("tool_result") => format!(
            "[tool_result{} {}]\n{}",
            if truthy(get("is_error")) {
                " error"
            } else {
                ""
            },
            text_of(get("tool_use_id")),
            result_content(get("content"))
        ),
        Some("tool_reference") => format!("[tool_reference {}]", text_of(get("tool_name"))),
        Some("image") => image(map),
        // A file attached to the prompt and kept outside the transcript.
        Some("file") if get("path").is_string() => format!(
            "[file {} {}]",
            text_of(get("media_type")),
            text_of(get("path"))
        ),
        // A block that is only text under some other name, as a harness's
        // harness blocks are: the name, then the text as written.
        Some(name) if map.len() == 2 && get("text").is_string() => {
            format!("[{name}]\n{}", text_of(get("text")))
        }
        _ => {
            let name = text_of(t);
            let name = if name.is_empty() { "?" } else { &name };
            let rest: Map<String, Value> = map
                .iter()
                .filter(|(k, _)| *k != "type")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if rest.is_empty() {
                format!("[{name}]")
            } else {
                format!("[{name}]\n{}", encode::json_indented(&Value::Object(rest)))
            }
        }
    };
    Cow::Owned(owned)
}

/// A message's content: a string, or blocks separated by a blank line.
#[must_use]
pub fn content(c: &Value) -> Cow<'_, str> {
    match c {
        Value::Array(blocks) => {
            Cow::Owned(blocks.iter().map(block).collect::<Vec<_>>().join("\n\n"))
        }
        other => text_of(other),
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    #[rstest]
    #[case::text(json!({"type": "text", "text": "a\n\tb"}), "a\n\tb")]
    #[case::thinking(json!({"type": "thinking", "thinking": "hm"}), "[thinking]\nhm")]
    #[case::redacted(json!({"type": "redacted_thinking", "data": "zz"}), "[redacted_thinking]")]
    #[case::result(
        json!({"type": "tool_result", "tool_use_id": "t1", "content": "out\nmore"}),
        "[tool_result t1]\nout\nmore"
    )]
    #[case::result_error(
        json!({"type": "tool_result", "tool_use_id": "t1", "is_error": true, "content": [{"type": "text", "text": "é"}]}),
        "[tool_result error t1]\né"
    )]
    #[case::result_null(json!({"type": "tool_result", "tool_use_id": "t1", "content": null}), "[tool_result t1]\n")]
    #[case::reference(json!({"type": "tool_reference", "tool_name": "Grep"}), "[tool_reference Grep]")]
    #[case::attached_file(
        json!({"type": "file", "media_type": "text/markdown", "path": "/c/.user_uploaded/media_1_a.md"}),
        "[file text/markdown /c/.user_uploaded/media_1_a.md]"
    )]
    #[case::image(
        json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "A".repeat(4096)}}),
        "[image image/png, 3 KB]"
    )]
    #[case::image_bogus(json!({"type": "image", "source": "bogus"}), "[image ?]")]
    #[case::document(json!({"type": "document", "title": "x"}), "[document]\n{\n  \"title\": \"x\"\n}")]
    #[case::mystery(json!({"type": "mystery"}), "[mystery]")]
    #[case::named_text(json!({"type": "additional_metadata", "text": "a\nb"}), "[additional_metadata]\na\nb")]
    #[case::untyped(json!({"text": "no type"}), "[?]\n{\n  \"text\": \"no type\"\n}")]
    #[case::bare_string(json!("a bare string"), "a bare string")]
    #[case::number(json!(7), "7")]
    fn block_of(#[case] b: Value, #[case] want: &str) {
        assert_eq!(block(&b), want);
    }

    #[test]
    fn tool_use_input_reads_as_written() {
        let b = json!({"type": "tool_use", "id": "t9", "name": "Bash", "input": {"command": "cat <<EOF\nx\n\nEOF", "timeout": 5}});
        assert_eq!(
            block(&b),
            "[tool_use Bash t9]\ncommand: |\n  cat <<EOF\n  x\n\n  EOF\ntimeout: 5"
        );
    }

    #[rstest]
    #[case::path(json!({"path": "/w/a b.txt"}), "path: /w/a b.txt")]
    #[case::empty(json!({"s": ""}), "s: \"\"")]
    #[case::padded(json!({"s": " padded "}), "s: \" padded \"")]
    #[case::null_word(json!({"s": "null"}), "s: \"null\"")]
    #[case::scalars(json!({"n": null, "b": true}), "n: null\nb: true")]
    #[case::list(json!({"xs": [1, "é"]}), "xs: [1, \"é\"]")]
    #[case::not_a_dict(json!("not a dict"), "\"not a dict\"")]
    fn fields_of(#[case] value: Value, #[case] want: &str) {
        assert_eq!(fields(&value), want);
    }

    #[test]
    fn content_separates_blocks_and_takes_any_shape() {
        assert_eq!(
            content(&json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}])),
            "a\n\nb"
        );
        assert_eq!(content(&json!("plain")), "plain");
        assert_eq!(content(&Value::Null), "");
        assert_eq!(content(&json!({"k": 1})), "{\"k\": 1}");
    }
}

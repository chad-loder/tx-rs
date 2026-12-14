//! File reads recovered from tool calls, whatever the mechanism.
//!
//! A harness's own reading tool and the MCP read tools name their file in
//! structured input. Shell tools do not, so [`shell_reads`] and
//! [`powershell_reads`] parse their command text.
//!
//! Paths are resolved lexically, by the rules of the system the agent ran
//! on: `~` expanded, made absolute against the call's directory, then
//! normalized. A path holding `$`, a glob character or a backtick cannot be
//! known and is skipped.

mod powershell;
mod shell;

use serde_json::{Map, Value};

pub use self::powershell::powershell_reads;
pub use self::shell::shell_reads;
use crate::encode;
use crate::error::Result;
use crate::filter::Filter;
use crate::glob::PathGlob;
use crate::harness;
use crate::paths::{Env, RecordedPath, expand_user};
use crate::record::is_space;

/// One file read. `start` and `end` are 1-based and inclusive; `None` is
/// open. The path is a `String` as a tool's input has it until it is
/// resolved.
///
/// A negative start counts from the end of the file: `tail -n 20` is -20.
/// Both `None` means the whole file, or a range that cannot be known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read<P = RecordedPath> {
    /// The file.
    pub path: P,
    /// The first line read.
    pub start: Option<i64>,
    /// The last line read.
    pub end: Option<i64>,
    /// How the file was read: the tool, or the shell program.
    pub via: String,
}

/// A line range: (start, end), as in [`Read`].
type Range = (Option<i64>, Option<i64>);

/// Last `__` segment of an MCP tool that reads files by path.
pub const MCP_READS: [&str; 5] = [
    "ctx_read",
    "ctx_multi_read",
    "read_file",
    "read_text_file",
    "read_multiple_files",
];

/// Whether a JSON value counts as set: not null, false, zero, or empty.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `args[key]` as [`encode::text`] writes it when [`truthy`], else empty.
pub(crate) fn str_or_empty(args: &Map<String, Value>, key: &str) -> String {
    args.get(key)
        .filter(|v| truthy(v))
        .map(|v| encode::text(v).into_owned())
        .unwrap_or_default()
}

/// ASCII digits as a number; `None` for anything else or a value past
/// `i64`.
fn digits(s: &str) -> Option<i64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// An integer input: a JSON integer or a string of digits. A boolean is not
/// one.
fn int(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => digits(s),
        _ => None,
    }
}

/// [`int`] of `v` when it is nonzero.
pub(crate) fn nonzero(v: Option<&Value>) -> Option<i64> {
    int(v).filter(|&n| n != 0)
}

/// `path` with `~` expanded, or `None` when what it names cannot be known.
fn known(path: &str, env: &impl Env) -> Option<String> {
    let plain = path.strip_prefix(r"\\?\").unwrap_or(path);
    if path.is_empty() || path == "-" || plain.contains(['$', '`', '*', '?', '[']) {
        return None;
    }
    Some(expand_user(path, env))
}

/// The file a tool working in `cwd` means by `path`, or `None` when it cannot
/// be known.
pub fn resolve(path: &str, cwd: Option<&RecordedPath>, env: &impl Env) -> Option<RecordedPath> {
    RecordedPath::read(&known(path, env)?, cwd)
}

/// Every file one tool call reads, `cwd` being the session's directory.
pub fn reads_of(name: &str, args: &Value, cwd: Option<&RecordedPath>, env: &impl Env) -> Vec<Read> {
    let Some(obj) = args.as_object() else {
        return Vec::new();
    };
    let own = harness::ALL
        .into_iter()
        .find_map(|h| (h.tools.read)(name, obj));
    if let Some(read) = own {
        let path = resolve(&read.path, cwd, env);
        let read = path.map(|path| Read {
            path,
            start: read.start,
            end: read.end,
            via: read.via,
        });
        return read.into_iter().collect();
    }
    if name.starts_with("mcp__")
        && let Some(short) = name.rsplit("__").next().filter(|s| MCP_READS.contains(s))
    {
        return mcp_reads(short, obj, cwd, env);
    }
    let Some(spec) = crate::shell::shell(name) else {
        return Vec::new();
    };
    let Some(cmd) = spec.command_of(args) else {
        return Vec::new();
    };
    let cwd = spec.cwd_of(args, cwd);
    if spec.is_powershell(cwd.as_ref()) {
        powershell_reads(cmd, cwd.as_ref(), env)
    } else {
        shell_reads(cmd, cwd.as_ref(), env)
    }
}

/// `^(\d+)(?:-(\d+))?$` over one `lines:` part, as a range.
fn line_range(part: &str) -> Option<(i64, i64)> {
    let (a, b) = part.split_once('-').unwrap_or((part, part));
    Some((digits(a)?, digits(b)?))
}

fn mcp_reads(
    short: &str,
    args: &Map<String, Value>,
    cwd: Option<&RecordedPath>,
    env: &impl Env,
) -> Vec<Read> {
    let mut paths: Vec<&str> = args
        .get("paths")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    paths.extend(
        ["path", "file_path"]
            .iter()
            .filter_map(|k| args.get(*k).and_then(Value::as_str)),
    );
    let mode = str_or_empty(args, "mode");
    let mut ranges: Vec<Range> = Vec::new();
    if let Some(spec) = mode.strip_prefix("lines:") {
        for part in spec.split(',') {
            if let Some((a, b)) = line_range(part.trim_matches(is_space)) {
                ranges.push((Some(a), Some(b)));
            }
        }
    } else if nonzero(args.get("start_line")).is_some() || nonzero(args.get("end_line")).is_some() {
        ranges.push((
            Some(nonzero(args.get("start_line")).unwrap_or(1)),
            int(args.get("end_line")),
        ));
    } else if let Some(head) = nonzero(args.get("head")) {
        ranges.push((Some(1), Some(head)));
    } else if let Some(tail) = nonzero(args.get("tail")) {
        ranges.push((Some(tail.saturating_neg()), None));
    }
    if ranges.is_empty() {
        ranges.push((None, None));
    }
    let via = if mode.is_empty() {
        short.to_owned()
    } else {
        format!("{short} {mode}")
    };
    let mut out = Vec::new();
    for p in paths {
        let Some(path) = resolve(p, cwd, env) else {
            continue;
        };
        out.extend(ranges.iter().map(|&(start, end)| Read {
            path: path.clone(),
            start,
            end,
            via: via.clone(),
        }));
    }
    out
}

/// Path globs (see [`crate::glob`]) under tx's include/exclude rule.
pub type PathFilter = Filter<PathGlob, RecordedPath>;

/// A [`PathFilter`] over `globs` and `excludes`.
///
/// # Errors
///
/// When a glob's regex exceeds the `regex` crate's size limit.
pub fn path_filter<I, E>(globs: I, excludes: E) -> Result<PathFilter>
where
    I: IntoIterator,
    I::Item: AsRef<str>,
    E: IntoIterator,
    E::Item: AsRef<str>,
{
    Filter::new(
        globs,
        excludes,
        PathGlob::new,
        |glob: &PathGlob, path: &RecordedPath| glob.is_match(path),
    )
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;
    use crate::paths::tests::{env, rec};

    fn read(path: &str, start: Option<i64>, end: Option<i64>, via: &str) -> Read {
        Read {
            path: rec(path),
            start,
            end,
            via: via.into(),
        }
    }

    #[test]
    fn reads_resolve_against_a_shell_tools_cwd() {
        let got = reads_of(
            "mcp__lean-ctx__ctx_shell",
            &json!({"command": "cat a.txt", "cwd": "/w/sub"}),
            Some(&rec("/w")),
            &env(&[]),
        );
        assert_eq!(got, [read("/w/sub/a.txt", None, None, "cat")]);
    }

    #[rstest]
    #[case::offset_limit(json!({"file_path": "a.py", "offset": 10, "limit": 5}), Some(10), Some(14), "Read")]
    #[case::limit_only(json!({"file_path": "a.py", "limit": "5"}), Some(1), Some(5), "Read")]
    #[case::whole(json!({"file_path": "/w/a.py", "offset": true}), None, None, "Read")]
    #[case::pages(json!({"file_path": "a.py", "pages": "1-3"}), None, None, "Read pages=1-3")]
    #[case::pages_list(json!({"file_path": "a.py", "pages": [1, "2"]}), None, None, "Read pages=[1, '2']")]
    fn read_tool(
        #[case] args: Value,
        #[case] start: Option<i64>,
        #[case] end: Option<i64>,
        #[case] via: &str,
    ) {
        let got = reads_of("Read", &args, Some(&rec("/w")), &env(&[]));
        assert_eq!(got, [read("/w/a.py", start, end, via)]);
    }

    #[rstest]
    #[case::lines(json!({"path": "a.py", "mode": "lines:10-14, 20"}), &[(Some(10), Some(14)), (Some(20), Some(20))], "ctx_read lines:10-14, 20")]
    #[case::start_end(json!({"path": "a.py", "end_line": 9}), &[(Some(1), Some(9))], "ctx_read")]
    #[case::head(json!({"path": "a.py", "head": 3}), &[(Some(1), Some(3))], "ctx_read")]
    #[case::tail(json!({"path": "a.py", "tail": 3}), &[(Some(-3), None)], "ctx_read")]
    #[case::whole(json!({"paths": ["a.py", 3], "mode": "full"}), &[(None, None)], "ctx_read full")]
    fn mcp_tool(#[case] args: Value, #[case] ranges: &[Range], #[case] via: &str) {
        let got = reads_of(
            "mcp__lean-ctx__ctx_read",
            &args,
            Some(&rec("/w")),
            &env(&[]),
        );
        let want: Vec<Read> = ranges
            .iter()
            .map(|&(s, e)| read("/w/a.py", s, e, via))
            .collect();
        assert_eq!(got, want);
    }

    #[rstest]
    #[case::range(json!({"Path": "/w/a.py", "StartLine": 10, "EndLine": 14}), Some(10), Some(14))]
    #[case::whole(json!({"Path": "/w/a.py"}), None, None)]
    fn antigravity_read_file(
        #[case] args: Value,
        #[case] start: Option<i64>,
        #[case] end: Option<i64>,
    ) {
        let got = reads_of("read_file", &args, None, &env(&[]));
        assert_eq!(got, [read("/w/a.py", start, end, "read_file")]);
    }

    #[test]
    fn not_a_read() {
        let e = env(&[]);
        assert_eq!(reads_of("Write", &json!({"file_path": "/a"}), None, &e), []);
        assert_eq!(reads_of("Read", &json!("x"), None, &e), []);
        assert_eq!(reads_of("Read", &json!({"file_path": "a"}), None, &e), []);
        assert_eq!(reads_of("Bash", &json!({"job_id": "j"}), None, &e), []);
    }

    #[rstest]
    #[case::included(&["**/*.md", "**/vendor/keep.md"], &["**/vendor/**"], "/w/docs/a.md", true)]
    #[case::exclude_wins(&["**/*.md", "**/vendor/keep.md"], &["**/vendor/**"], "/w/vendor/keep.md", false)]
    #[case::excluded(&["**/*.md", "**/vendor/keep.md"], &["**/vendor/**"], "/w/vendor/x.md", false)]
    #[case::not_included(&["**/*.md", "**/vendor/keep.md"], &["**/vendor/**"], "/w/a.py", false)]
    #[case::excludes_only_keep_the_rest(&[], &["node_modules"], "/w/a.py", true)]
    #[case::excludes_only_drop(&[], &["node_modules"], "/w/node_modules/x/index.js", false)]
    #[case::empty_exclude_drops_nothing(&[], &[""], "/w/a.py", true)]
    #[case::braces(&["*.{py,md}"], &[], "/deep/tree/x.pyc", false)]
    fn path_filter_rule(
        #[case] includes: &[&str],
        #[case] excludes: &[&str],
        #[case] path: &str,
        #[case] want: bool,
    ) {
        let f = path_filter(includes, excludes).unwrap();
        assert_eq!(f.matches(&rec(path)), want);
    }

    #[rstest]
    #[case("docs/", "/w/docs/a.md", true)]
    #[case::trailing_slash_is_beneath_only("docs/", "/w/docs", false)]
    #[case("docs", "/w/docs", true)]
    #[case("*.{md,{py,rs}}", "/w/a.rs", true)]
    #[case("*.{md,{py,rs}}", "/w/a.go", false)]
    #[case(r"{a\,b,c}.txt", "/w/a,b.txt", true)]
    #[case::nfc_glob_nfd_path("caf\u{e9}/**", "/w/cafe\u{301}/a", true)]
    #[case::nfd_glob_nfc_path("cafe\u{301}/**", "/w/caf\u{e9}/a", true)]
    #[case("[]a]x", "/w/]x", true)]
    #[case(r"a\*b", "/w/a*b", true)]
    #[case::empty_matches_nothing("", "/w/a.py", false)]
    #[case("**", "/w/a.py", true)]
    #[case::no_slash_any_component("*.py", "/w/deep/a.py", true)]
    #[case::slash_any_depth("deep/*.py", "/w/deep/a.py", true)]
    #[case::star_stops_at_slash("deep/*.py", "/w/deep/x/a.py", false)]
    #[case("/w/**", "/w/x/a.py", true)]
    #[case::leading_slash_anchors("/w/**", "/v/w/a.py", false)]
    #[case::dstar_slash_spans_zero("a/**/b", "/w/a/b", true)]
    #[case("a/**/b", "/w/a/x/y/b", true)]
    #[case::empty_alternative("{,x}y.txt", "/w/y.txt", true)]
    #[case::unbalanced_brace_literal("a{b", "/w/a{b", true)]
    #[case::unbalanced_bracket_literal("a[b", "/w/a[b", true)]
    #[case("[!a]x", "/w/bx", true)]
    #[case("[!a]x", "/w/ax", false)]
    #[case::question_stops_at_slash("a?c", "/w/a/c", false)]
    #[case("**/*.md", "/w/vendor/x.md", true)]
    #[case("**/*.md", "/w/a.py", false)]
    fn path_filter_globs(#[case] glob: &str, #[case] path: &str, #[case] want: bool) {
        let f = path_filter([glob], [""; 0]).unwrap();
        assert_eq!(f.matches(&rec(path)), want);
    }
}

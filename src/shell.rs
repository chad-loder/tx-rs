//! Shell-like tools: where each keeps its command, its directory and its exit status.
//!
//! Bash is built in. An MCP tool counts when its name ends in a known suffix,
//! so `mcp__<server>__ctx_shell` from any server is read the way lean-ctx's is.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

/// Bash reports a failed command as a result whose text starts this way.
static EXIT_LEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\AExit code (\d+)\b").unwrap_or_else(|e| unreachable!("constant pattern: {e}"))
});

/// The lean-ctx shell tools end their output with this, and do not set
/// `is_error` for a non-zero status.
static EXIT_TRAILER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\n?\[exit:(\d+)\]\s*\z").unwrap_or_else(|e| unreachable!("constant pattern: {e}"))
});

/// The status in a leading `Exit code N`, Bash's form.
#[must_use]
pub fn exit_lead(text: &str) -> Option<i64> {
    EXIT_LEAD.captures(text).and_then(|m| m[1].parse().ok())
}

/// The status in a trailing `[exit:N]`, lean-ctx's form.
#[must_use]
pub fn exit_trailer(text: &str) -> Option<i64> {
    EXIT_TRAILER.captures(text).and_then(|m| m[1].parse().ok())
}

/// Whether `line` starts with Bash's `Exit code N`.
#[must_use]
pub fn opens_with_exit(line: &str) -> bool {
    EXIT_LEAD.is_match(line)
}

/// `text` without a trailing `[exit:N]`.
#[must_use]
pub fn strip_exit_trailer(text: &str) -> std::borrow::Cow<'_, str> {
    EXIT_TRAILER.replace(text, "")
}

/// Reads a command's exit status from a tool result's text.
pub type ExitParser = fn(&str) -> Option<i64>;

/// How one shell-like tool lays out its input and its result.
#[derive(Debug)]
pub struct Shell {
    /// The input key holding the shell text.
    pub command: &'static str,
    /// The input key holding the directory; `None` for a tool that always
    /// runs in the session's directory.
    pub cwd: Option<&'static str>,
    /// Reads the status from result text.
    pub exit: ExitParser,
}

impl Shell {
    /// The shell text of a call's input, or `None` when it has none.
    #[must_use]
    pub fn command_of<'a>(&self, args: &'a Value) -> Option<&'a str> {
        args.get(self.command)?.as_str()
    }

    /// The directory a call's command runs in: its own when the tool takes
    /// one and the input names it, else `default`.
    #[must_use]
    pub fn cwd_of<'a>(&self, args: &'a Value, default: Option<&'a str>) -> Option<&'a str> {
        self.cwd
            .and_then(|key| args.get(key))
            .and_then(Value::as_str)
            .or(default)
    }
}

/// Claude Code's built-in Bash tool.
pub static BASH: Shell = Shell {
    command: "command",
    cwd: None,
    exit: exit_lead,
};

/// lean-ctx's shell tools, `ctx_shell` and `shell`.
pub static LEAN_CTX: Shell = Shell {
    command: "command",
    cwd: Some("cwd"),
    exit: exit_trailer,
};

/// The layout of tool `name`, or `None` when it is not shell-like.
///
/// MCP tools match on the last `__` segment of their name.
#[must_use]
pub fn shell(name: &str) -> Option<&'static Shell> {
    if name == "Bash" {
        return Some(&BASH);
    }
    if !name.starts_with("mcp__") {
        return None;
    }
    match name.rsplit("__").next() {
        Some("ctx_shell" | "shell") => Some(&LEAN_CTX),
        _ => None,
    }
}

/// The shell text of a call to tool `name`, or `None` when it is not a shell call.
#[must_use]
pub fn command<'a>(name: &str, args: &'a Value) -> Option<&'a str> {
    shell(name)?.command_of(args)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    #[rstest]
    #[case("Bash", Some(&BASH))]
    #[case("mcp__lean-ctx__ctx_shell", Some(&LEAN_CTX))]
    #[case("mcp__lean-ctx__shell", Some(&LEAN_CTX))]
    #[case::by_suffix_from_any_server("mcp__other__shell", Some(&LEAN_CTX))]
    #[case("bash", None)]
    #[case("Read", None)]
    #[case("mcp__lean-ctx__ctx_read", None)]
    #[case::the_suffix_rule_is_for_mcp_names_only("shell", None)]
    fn shell_by_name(#[case] name: &str, #[case] want: Option<&'static Shell>) {
        let got = shell(name);
        assert!(
            match (got, want) {
                (Some(a), Some(b)) => std::ptr::eq(a, b),
                (a, b) => a.is_none() && b.is_none(),
            },
            "{name}"
        );
    }

    #[rstest]
    #[case(json!({"command": "ls"}), Some("ls"))]
    #[case::a_poll_of_a_background_job(json!({"command": null, "job_id": "j1"}), None)]
    #[case(json!({"job_id": "j1"}), None)]
    #[case(json!({"command": ["ls"]}), None)]
    #[case(json!("ls"), None)]
    fn command_of(#[case] args: Value, #[case] want: Option<&str>) {
        assert_eq!(BASH.command_of(&args), want);
    }

    #[rstest]
    #[case(&LEAN_CTX, json!({"command": "ls", "cwd": "/w/sub"}), "/w/sub")]
    #[case(&LEAN_CTX, json!({"command": "ls"}), "/w")]
    #[case(&LEAN_CTX, json!({"command": "ls", "cwd": 3}), "/w")]
    #[case(&LEAN_CTX, Value::Null, "/w")]
    #[case::bash_has_no_cwd_input(&BASH, json!({"command": "ls", "cwd": "/w/sub"}), "/w")]
    fn cwd_of(#[case] spec: &Shell, #[case] args: Value, #[case] want: &str) {
        assert_eq!(spec.cwd_of(&args, Some("/w")), Some(want));
    }

    #[rstest]
    #[case(&BASH, "Exit code 2\nboom", Some(2))]
    #[case::lean_ctx_form_is_not_bashs(&BASH, "out\n[exit:2]", None)]
    #[case(&LEAN_CTX, "out\n[exit:3]\n", Some(3))]
    #[case(&LEAN_CTX, "Exit code 2\nboom", None)]
    #[case(&LEAN_CTX, "out", None)]
    fn exit_reads_each_tools_form(
        #[case] spec: &Shell,
        #[case] text: &str,
        #[case] want: Option<i64>,
    ) {
        assert_eq!((spec.exit)(text), want);
    }
}

//! Shell-like tools: where each keeps its command, its directory and its exit status.
//!
//! Each harness names the shell tools it has. An MCP tool counts
//! when its name ends in a known suffix, so `mcp__<server>__ctx_shell` from
//! any server is read the way lean-ctx's is.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::harness;
use crate::paths::{RecordedPath, Style};

/// Bash reports a failed command as a result whose text starts this way.
static EXIT_LEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\AExit code (\d+)\b").unwrap_or_else(|e| unreachable!("constant pattern: {e}"))
});
/// The lean-ctx shell tools end their output with this, and do not set
/// `is_error` for a non-zero status.
static EXIT_TRAILER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\n?\[exit:(\d+)\]\s*\z").unwrap_or_else(|e| unreachable!("constant pattern: {e}"))
});

/// The status `text` opens with after `lead`, and what follows it.
#[must_use]
pub fn status_after<'a>(text: &'a str, lead: &str) -> Option<(i64, &'a str)> {
    let rest = text.strip_prefix(lead)?;
    let (digits, after) = rest.split_at(rest.bytes().take_while(u8::is_ascii_digit).count());
    Some((digits.parse().ok()?, after))
}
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

/// Whether `line` is a status alone, in Bash's form or that of a shell
/// tool some harness has.
#[must_use]
pub fn opens_with_exit(line: &str) -> bool {
    EXIT_LEAD.is_match(line) || built_in().any(|(_, shell)| (shell.exit)(line).is_some())
}
/// `text` without a trailing `[exit:N]`.
#[must_use]
pub fn strip_exit_trailer(text: &str) -> Cow<'_, str> {
    EXIT_TRAILER.replace(text, "")
}

/// Reads a command's exit status from a tool result's text.
pub type ExitParser = fn(&str) -> Option<i64>;

/// Whose syntax a shell tool's commands are in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Syntax {
    /// A POSIX shell's, on every system.
    Posix,
    /// PowerShell's, on every system.
    PowerShell,
    /// The system's own shell's: PowerShell's on Windows, else POSIX.
    Native,
}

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
    /// Whose syntax its commands are in.
    pub syntax: Syntax,
}

impl Shell {
    /// The shell text of a call's input, or `None` when it has none.
    #[must_use]
    pub fn command_of<'a>(&self, args: &'a Value) -> Option<&'a str> {
        args.get(self.command)?.as_str()
    }

    /// The directory a call's command runs in: its own when the tool takes
    /// one and the input names it, else `default`. One named relatively is
    /// under `default`.
    #[must_use]
    pub fn cwd_of(&self, args: &Value, default: Option<&RecordedPath>) -> Option<RecordedPath> {
        let own = self
            .cwd
            .and_then(|key| args.get(key))
            .and_then(Value::as_str);
        match own {
            Some(own) => RecordedPath::read(own, default),
            None => default.cloned(),
        }
    }

    /// Whether a command run in `cwd` is PowerShell's.
    #[must_use]
    pub fn is_powershell(&self, cwd: Option<&RecordedPath>) -> bool {
        match self.syntax {
            Syntax::Posix => false,
            Syntax::PowerShell => true,
            Syntax::Native => cwd.is_some_and(|dir| dir.style() == Style::Windows),
        }
    }
}

/// lean-ctx's shell tools, `ctx_shell` and `shell`.
pub static LEAN_CTX: Shell = Shell {
    command: "command",
    cwd: Some("cwd"),
    exit: exit_trailer,
    syntax: Syntax::Posix,
};

/// The shell tools each harness has, by name.
fn built_in() -> impl Iterator<Item = &'static (&'static str, &'static Shell)> {
    harness::ALL.into_iter().flat_map(|h| h.tools.shells)
}

/// The layout of tool `name`, or `None` when it is not shell-like.
///
/// MCP tools match on the last `__` segment of their name.
#[must_use]
pub fn shell(name: &str) -> Option<&'static Shell> {
    if let Some((_, shell)) = built_in().find(|(built_in, _)| *built_in == name) {
        return Some(shell);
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
    use crate::harness::antigravity::RUN_COMMAND;
    use crate::harness::claude::{BASH, POWERSHELL};
    use crate::harness::codex::{EXEC_COMMAND, SHELL, SHELL_COMMAND};
    use crate::paths::tests::rec;

    #[rstest]
    #[case("Bash", Some(&BASH))]
    #[case("Monitor", Some(&BASH))]
    #[case("PowerShell", Some(&POWERSHELL))]
    #[case("run_command", Some(&RUN_COMMAND))]
    #[case("exec_command", Some(&EXEC_COMMAND))]
    #[case("mcp__lean-ctx__ctx_shell", Some(&LEAN_CTX))]
    #[case("mcp__lean-ctx__shell", Some(&LEAN_CTX))]
    #[case::by_suffix_from_any_server("mcp__other__shell", Some(&LEAN_CTX))]
    #[case("bash", None)]
    #[case("Read", None)]
    #[case("mcp__lean-ctx__ctx_read", None)]
    #[case::the_suffix_rule_is_for_mcp_names_only("ctx_shell", None)]
    #[case::codexs_older_shells("shell", Some(&SHELL))]
    #[case("shell_command", Some(&SHELL_COMMAND))]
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
    #[case::relative_is_under_the_default(&EXEC_COMMAND, json!({"cmd": "ls", "workdir": "sub"}), "/w/sub")]
    #[case::bash_has_no_cwd_input(&BASH, json!({"command": "ls", "cwd": "/w/sub"}), "/w")]
    fn cwd_of(#[case] spec: &Shell, #[case] args: Value, #[case] want: &str) {
        assert_eq!(spec.cwd_of(&args, Some(&rec("/w"))), Some(rec(want)));
    }

    #[rstest]
    #[case(&BASH, r"C:\w", false)]
    #[case(&POWERSHELL, "/w", true)]
    #[case(&EXEC_COMMAND, r"C:\w", true)]
    #[case(&EXEC_COMMAND, "/w", false)]
    fn powershell_by_tool_and_directory(
        #[case] spec: &Shell,
        #[case] cwd: &str,
        #[case] want: bool,
    ) {
        assert_eq!(spec.is_powershell(Some(&rec(cwd))), want);
    }

    #[rstest]
    #[case(&BASH, "Exit code 2\nboom", Some(2))]
    #[case::lean_ctx_form_is_not_bashs(&BASH, "out\n[exit:2]", None)]
    #[case(&LEAN_CTX, "out\n[exit:3]\n", Some(3))]
    #[case(&LEAN_CTX, "Exit code 2\nboom", None)]
    #[case(&LEAN_CTX, "out", None)]
    #[case(&RUN_COMMAND, "Command exited with code 1.\n\nCommand output:\nno", Some(1))]
    #[case(&RUN_COMMAND, "Command exited with code 0.", Some(0))]
    #[case::not_codexs_colon(&BASH, "Exit code: 1\nWall time: 0 seconds\nOutput:\nno", None)]
    #[case::not_bashs_form(&RUN_COMMAND, "Exit code 2\nboom", None)]
    #[case(&EXEC_COMMAND, "Chunk ID: b8daff\nWall time: 0.0000 seconds\nProcess exited with code 3\nOriginal token count: 2\nOutput:\noops\n", Some(3))]
    #[case::still_running(&EXEC_COMMAND, "Chunk ID: e0807e\nWall time: 0.4017 seconds\nProcess running with session ID 85108\nOutput:\n", None)]
    #[case::said_by_the_command(&EXEC_COMMAND, "Chunk ID: a\nWall time: 1 seconds\nProcess running with session ID 1\nOriginal token count: 9\nOutput:\nProcess exited with code 9\n", None)]
    #[case::no_dot(&RUN_COMMAND, "Command exited with code 1", None)]
    fn exit_reads_each_tools_form(
        #[case] spec: &Shell,
        #[case] text: &str,
        #[case] want: Option<i64>,
    ) {
        assert_eq!((spec.exit)(text), want);
    }
}

#[cfg(test)]
mod built_in {
    use super::*;

    #[test]
    fn no_two_harnesses_name_a_shell_tool_alike() {
        let mut names: Vec<&str> = built_in().map(|(name, _)| *name).collect();
        let all = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), all);
    }

    #[rstest::rstest]
    #[case("Exit code 2", true)]
    #[case("Command exited with code 0.", true)]
    #[case("Exit code: 2", false)]
    #[case("exit code 2", false)]
    fn a_status_line_is_known_in_every_tools_form(#[case] line: &str, #[case] want: bool) {
        assert_eq!(opens_with_exit(line), want);
    }
}

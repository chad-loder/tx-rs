//! Tool calls the harness refused before they ran, and who refused them.
//!
//! A refusal reaches the transcript only as the failed call's result text,
//! worded by the harness. Each kind is known by the opening of that text.
//! A tool's own failure (an exit status, an MCP server's error) has no such
//! opening and is no refusal.

/// The kinds of refusal, in the order `--by` lists them.
pub const KINDS: &[&str] = &["classifier", "no-verdict", "safety-check", "user", "hook"];

/// Who refused a call, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// One of [`KINDS`].
    pub by: &'static str,
    /// The hook that refused, as the harness names it: its command, or a
    /// label such as `command hook 1`; "" when the refusal names none.
    pub hook: String,
    /// The classifier's reason, what the user said, the hook's message, or
    /// the refusal's first line.
    pub reason: String,
}

/// Claude Code's auto mode classifier; the reason follows.
const CLASSIFIER: &str =
    "Permission for this action was denied by the Claude Code auto mode classifier. Reason: ";
/// What follows a classifier's reason.
const CLASSIFIER_END: &str = ". If you have other tasks";
/// Claude Code's auto mode, when its classifier returned no verdict.
const NO_VERDICT: &str = "The server-side auto mode classifier gave no verdict";
/// Claude Code's built-in check on removals.
const SAFETY_CHECK: &str =
    "Permission for this command was denied by a built-in Claude Code safety check";
/// Claude Code's two wordings of a user's refusal; what the user said, if
/// anything, follows [`USER_SAID`].
const USER: &[&str] = &[
    "The user doesn't want to proceed with this tool use.",
    "Permission for this tool use was denied. The tool use was rejected",
];
const USER_SAID: &str = " said:\n";
/// Claude Code's `PreToolUse` hook that blocked a call:
/// `PreToolUse:<Tool> hook error: [<hook command>]: <message>`.
const HOOK: &str = "PreToolUse:";
const HOOK_ERROR: &str = " hook error: ";

/// Codex's openings, read from its source (`rust-v0.177.4`), each with its
/// kind; the reason is what follows the opening, else its first line.
const CODEX: &[(&str, &str)] = &[
    (
        "This action was rejected due to unacceptable risk.\nReason: ",
        "classifier",
    ),
    ("automatic approval review denied the action", "classifier"),
    ("patch rejected by user", "user"),
    ("user rejected MCP tool call", "user"),
    ("Command blocked by PreToolUse hook: ", "hook"),
    ("Tool call blocked by PreToolUse hook: ", "hook"),
];

/// The first line of `text`, trimmed.
fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim()
}

/// What a Codex MCP call's output holds after its timing,
/// `Wall time: N seconds` then `Output:`; `text` itself when it has none.
fn untimed(text: &str) -> &str {
    text.strip_prefix("Wall time: ")
        .and_then(|rest| rest.split_once('\n'))
        .filter(|(time, _)| time.ends_with(" seconds"))
        .and_then(|(_, rest)| rest.strip_prefix("Output:\n"))
        .unwrap_or(text)
}

/// The hook, in brackets after the tool's name, and its message in a Claude
/// Code `PreToolUse` hook error; the hook is "" when the error names none.
fn hook_error(text: &str) -> Option<(&str, &str)> {
    let (tool, said) = text.strip_prefix(HOOK)?.split_once(HOOK_ERROR)?;
    if tool.is_empty() || tool.contains(char::is_whitespace) {
        return None;
    }
    Some(
        said.strip_prefix('[')
            .and_then(|rest| rest.split_once("]: "))
            .unwrap_or(("", said)),
    )
}

/// The refusal a failed call's result text records, if it records one.
#[must_use]
pub fn refusal(text: &str) -> Option<Refusal> {
    let found = |by, reason: &str| {
        Some(Refusal {
            by,
            hook: String::new(),
            reason: reason.trim().to_owned(),
        })
    };
    if let Some(rest) = text.strip_prefix(CLASSIFIER) {
        let reason = rest
            .split_once(CLASSIFIER_END)
            .map_or_else(|| first_line(rest), |(reason, _)| reason);
        return found("classifier", reason);
    }
    if text.starts_with(NO_VERDICT) {
        return found("no-verdict", first_line(text));
    }
    if text.starts_with(SAFETY_CHECK) {
        return found("safety-check", first_line(text));
    }
    if USER.iter().any(|o| text.starts_with(o)) {
        let said = text.split_once(USER_SAID).map(|(_, said)| said);
        return found("user", said.unwrap_or_else(|| first_line(text)));
    }
    if let Some((hook, message)) = hook_error(text) {
        return found("hook", message).map(|r| Refusal {
            hook: hook.to_owned(),
            ..r
        });
    }
    let text = untimed(text);
    CODEX.iter().find_map(|&(opening, by)| {
        let rest = text.strip_prefix(opening)?;
        let reason = if rest.trim().is_empty() {
            first_line(text)
        } else {
            first_line(rest)
        };
        found(by, reason)
    })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::classifier(
        "Permission for this action was denied by the Claude Code auto mode classifier. Reason: [Git Destructive]. If you have other tasks that don't depend on this action, continue.",
        "classifier",
        "[Git Destructive]"
    )]
    #[case::classifier_unexplained(
        "Permission for this action was denied by the Claude Code auto mode classifier. Reason: The server-side auto mode classifier judged this action dangerous (it gave no explanation). If you have other tasks, continue.",
        "classifier",
        "The server-side auto mode classifier judged this action dangerous (it gave no explanation)"
    )]
    #[case::no_verdict(
        "The server-side auto mode classifier gave no verdict (the server returned none for this action), so auto mode cannot decide.\nmore",
        "no-verdict",
        "The server-side auto mode classifier gave no verdict (the server returned none for this action), so auto mode cannot decide."
    )]
    #[case::no_verdict_rewritten(
        "The server-side auto mode classifier gave no verdict for Bash: a hook changed this call's input after auto mode reviewed it",
        "no-verdict",
        "The server-side auto mode classifier gave no verdict for Bash: a hook changed this call's input after auto mode reviewed it"
    )]
    #[case::safety_check(
        "Permission for this command was denied by a built-in Claude Code safety check, not by the user. The check stops removals.\nmore",
        "safety-check",
        "Permission for this command was denied by a built-in Claude Code safety check, not by the user. The check stops removals."
    )]
    #[case::user_said(
        "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file). To tell you how to proceed, the user said:\nnot that file\nthe other one",
        "user",
        "not that file\nthe other one"
    )]
    #[case::user_silent(
        "The user doesn't want to proceed with this tool use. The tool use was rejected. STOP what you are doing.",
        "user",
        "The user doesn't want to proceed with this tool use. The tool use was rejected. STOP what you are doing."
    )]
    #[case::user_denied(
        "Permission for this tool use was denied. The tool use was rejected (eg. if it was a file edit, the new_string was NOT written to the file). The user said:\nDenied by user",
        "user",
        "Denied by user"
    )]
    #[case::hook(
        "PreToolUse:Bash hook error: [command hook 1]: Blocked: `git add -A` stages other agents' work.\n",
        "hook",
        "Blocked: `git add -A` stages other agents' work."
    )]
    #[case::hook_mcp("PreToolUse:mcp__x__y hook error: [~/bin/guard]: no", "hook", "no")]
    #[case::codex_risk(
        "This action was rejected due to unacceptable risk.\nReason: deletes the home directory\nmore",
        "classifier",
        "deletes the home directory"
    )]
    #[case::codex_review(
        "automatic approval review denied the action",
        "classifier",
        "automatic approval review denied the action"
    )]
    #[case::codex_patch("patch rejected by user", "user", "patch rejected by user")]
    #[case::codex_mcp(
        "Wall time: 0.0100 seconds\nOutput:\nuser rejected MCP tool call",
        "user",
        "user rejected MCP tool call"
    )]
    #[case::codex_hook(
        "Command blocked by PreToolUse hook: rm is off limits",
        "hook",
        "rm is off limits"
    )]
    fn a_refusal_names_who_and_why(#[case] text: &str, #[case] by: &str, #[case] reason: &str) {
        let got = refusal(text).unwrap();
        assert_eq!((got.by, got.reason.as_str()), (by, reason));
    }

    #[rstest]
    #[case::command(
        "PreToolUse:Bash hook error: [~/bin/guard]: no\nnot here",
        "~/bin/guard",
        "no\nnot here"
    )]
    #[case::json("PreToolUse:Bash hook error: no\nnot here", "", "no\nnot here")]
    #[case::no_hook("patch rejected by user", "", "patch rejected by user")]
    fn a_refusal_names_the_hook_and_keeps_its_lines(
        #[case] text: &str,
        #[case] hook: &str,
        #[case] reason: &str,
    ) {
        let got = refusal(text).unwrap();
        assert_eq!((got.hook.as_str(), got.reason.as_str()), (hook, reason));
    }

    #[rstest]
    #[case::exit("Exit code 1\nPermission denied (publickey).")]
    #[case::mcp_server("[BLOCKED — DO NOT RETRY] the server refused")]
    #[case::quoted(
        "echo Permission for this action was denied by the Claude Code auto mode classifier. Reason: x"
    )]
    #[case::post_hook("PostToolUse:Edit hook blocking error from command: [x]: lint")]
    #[case::hook_schema(
        "PreToolUse hook for Bash returned updatedInput that failed schema validation"
    )]
    #[case::interrupted("[Request interrupted by user for tool use]")]
    fn a_tools_own_failure_is_no_refusal(#[case] text: &str) {
        assert_eq!(refusal(text), None);
    }
}

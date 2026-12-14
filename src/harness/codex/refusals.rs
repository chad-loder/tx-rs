//! How Codex words a tool call that failed.
//!
//! Codex knows whether each call succeeded and does not write it down: a
//! failure reaches the transcript only as the text sent back to the model.
//! These are the openings of every such text Codex 0.177.4 builds from a
//! literal of its own, read from its source (`rust-v0.177.4`): each place
//! that answers the model with a failure, less those whose text never opens
//! an output, those a successful call can open with too, and those under
//! twelve characters. A failure worded wholly by something else (a tool's
//! own error, an MCP server, a hook) has no opening to know it by.
//!
//! An output that opens with `Exit code: N` failed when N is not zero.
//!
//! A newer Codex words some of these differently; a miss there is a failed
//! call not counted, never a call miscounted as failed.

use crate::shell::status_after;

/// The openings of an output that is a failure, in byte order, none the
/// start of another: [`opens`] relies on both.
const OPENINGS: &[&str] = &[
    "Agent depth limit reached. Solve the task yourself.",
    "Authentication for ",
    "Authentication required",
    "Command blocked by PreToolUse hook: ",
    "Context resets are disabled for this thread.",
    "Empty message can't be sent to an agent",
    "Encrypted MCP call or schema changed before approval",
    "Environment `",
    "Error while requesting approval",
    "Full-history forked agents inherit the parent agent type; omit agent_type, or spawn without a full-history fork.",
    "GIF output is unavailable in this session.",
    "Goal tools require a persistent thread.",
    "Guardian V3 could not prepare the evidence for this action: ",
    "History backend returned invalid image content.",
    "Items can't be empty",
    "MCP authentication required. Reconnect to continue using this server.",
    "MCP server '",
    "Managed command policy requires a one-time human approval.",
    "Managed command policy requires human approval, but this session requires automatic review.",
    "Missing encrypted MCP declaration",
    "Multiple environments are attached. Add `*** Environment ID: <id>` on its own line immediately after `*** Begin Patch` with an ID from `<environment_context>`.",
    "Native review requires a function call",
    "No execution environment is selected for this turn.",
    "Output budget is too small to acknowledge a message-board mutation; no change was made.",
    "PostToolUse hook blocked the tool result",
    "PreToolUse hook cannot change the tool environment",
    "Provide either message or items, but not both",
    "Provide one of: message or items",
    "Result exceeds the output budget. Reduce limit or max_chars_per_post; use read_post with a smaller limit_chars for long posts.",
    "Script failed\nWall time ",
    "Selected environment `",
    "Service tier `",
    "Supply exactly one of channel_name or thread_id",
    "Supply exactly one of channel_name, new_channel_name or thread_id",
    "TTY execution is disabled by config; omit `tty` or set it to false.",
    "The output budget is too small for this result's metadata.",
    "The recommended plugins for this turn are no longer available.",
    "The selected recommended plugin could not be verified right now. Retry request_plugin_install with the same plugin_id.",
    "This action was rejected due to unacceptable risk.\nReason: ",
    "Tool call blocked by PreToolUse hook: ",
    "Unknown model `",
    "Use tools.codex_settings__list or tools.codex_settings__update inside exec.",
    "`additional_permissions` must include at least one requested permission in `network` or `file_system`",
    "`additional_permissions` requires `sandbox_permissions` set to `with_additional_permissions`",
    "`justification` requires an explicit `sandbox_permissions`; use `sandbox_permissions: \"require_escalated\"` for unsandboxed execution, or omit `justification`.",
    "`num_last_images_to_include` must be between 1 and 5",
    "`referenced_image_paths` must contain at most 5 paths",
    "aborted before MCP handoff: ",
    "aborted before dispatch",
    "aborted before handler start: ",
    "aborted by user after ",
    "ad-hoc note '",
    "ad-hoc note must not be empty",
    "additional permissions are disabled; enable `features.exec_permission_approvals` before using `with_additional_permissions`",
    "agent ids must be non-empty",
    "agent with id ",
    "all_within_lines.line_count must be a positive integer",
    "apply_patch environment does not match the tool environment",
    "apply_patch handler received unsupported payload",
    "apply_patch verification failed: ",
    "approval policy is ",
    "approval required by policy rule, but AskForApproval::Granular.rules is false",
    "approval required by policy, but AskForApproval is set to Never",
    "approval required by policy, but AskForApproval::Granular.sandbox_approval is false",
    "approval_policy is invalid: ",
    "audio content omitted because it could not be processed",
    "automatic approval review cannot access the request's environment",
    "automatic approval review could not complete",
    "automatic approval review could not prepare the action",
    "automatic approval review denied the action",
    "automatic approval review did not complete",
    "automatic approval review returned an unsupported decision",
    "automatic approval review was cancelled",
    "barrier participants must be greater than zero",
    "barrier timeout must be greater than zero",
    "cannot create a new goal because this thread has an unfinished goal; complete the existing goal first",
    "cannot update goal because this thread has no goal",
    "code mode session is shutting down",
    "collab handler received unsupported payload",
    "collab manager unavailable",
    "collab spawn failed: ",
    "collab tool failed: ",
    "command escalation with denied reads requires an available filesystem sandbox",
    "copy failed; target may be truncated or partially written: ",
    "could not open copy source: ",
    "could not prepare approval action: ",
    "could not verify exec-server support for escalation with denied reads: ",
    "curr_time handler received unsupported payload",
    "cursor can only be used when a server is specified",
    "duplicate field `environment_id`",
    "duration_ms must be between 1 and 43200000",
    "dynamic tool call was cancelled before receiving a response",
    "dynamic tool handler received unsupported payload",
    "environment `",
    "environment_id can only be used when a server is specified",
    "environment_id is required for MCP server '",
    "environment_id is required when multiple environments are selected.",
    "environment_ids is disabled",
    "exec expects raw JavaScript source text",
    "exec pragma must be a JSON object with supported fields `yield_time_ms` and `max_output_tokens`",
    "exec pragma must be followed by JavaScript source on subsequent lines",
    "exec pragma must be valid JSON with supported fields `yield_time_ms` and `max_output_tokens`: ",
    "exec pragma only supports `yield_time_ms` and `max_output_tokens`; got `",
    "exec_command failed: ",
    "exec_command handler received unsupported payload",
    "execution error: ",
    "expected an object for rewritten tool arguments",
    "failed to account goal progress: ",
    "failed to check patch permissions: ",
    "failed to create goal: ",
    "failed to parse apply_patch: ",
    "failed to parse function arguments: ",
    "failed to parse tool_search arguments: ",
    "failed to prepare patch permissions: ",
    "failed to read current time",
    "failed to read goal metrics status: ",
    "failed to read goal: ",
    "failed to read skill resource",
    "failed to serialize MCP resource response: ",
    "failed to serialize rewritten ",
    "failed to update goal: ",
    "fork_context is not supported in MultiAgentV2; use fork_turns instead",
    "fork_turns must be `none` or `all`",
    "get_context_remaining handler received unsupported payload",
    "glob file system permissions only support deny-read entries",
    "goal budgets must be positive when provided",
    "goal objective must be at most ",
    "goal objective must not be empty",
    "goal token budget ",
    "hook input rewrite cannot add environment selectors",
    "hook input rewrite received unsupported exec_command payload",
    "hook input rewrite received unsupported function tool payload",
    "hook returned updatedInput without string field `command`",
    "image generation failed: ",
    "image generation returned no image data",
    "image path `",
    "invalid agent id ",
    "invalid working directory path for environment ",
    "line_offset exceeds file length",
    "line_offset must be a 1-indexed line number",
    "literature_search_query is unavailable for this model",
    "login shell is disabled by config; omit `login` or set it to false.",
    "max_lines must be a positive integer",
    "mcp handler received unsupported payload",
    "message must not be empty",
    "message-board arguments exceed ",
    "missing `additional_permissions`; provide at least one of `network` or `file_system` when using `with_additional_permissions`",
    "new_context handler received unsupported payload",
    "options must contain at least one non-empty answer",
    "patch rejected by user",
    "patch rejected: ",
    "permission path `",
    "permission path cannot be represented losslessly",
    "permission_denied: output budget too small for the error",
    "permission_profile is invalid: ",
    "plugin install requests are not available in codex-tui yet",
    "plugin install requests currently support only action_type=\"install\"",
    "provide an absolute ",
    "provide only one of `referenced_image_paths` or `num_last_images_to_include`",
    "queries must not be empty or contain empty strings",
    "question titles must not be empty",
    "questions must not be empty",
    "referenced image paths are unavailable. Select a ready environment with compatible paths.",
    "rejected by configuration",
    "request_permissions cwd `",
    "request_permissions file_system.entries must be an array",
    "request_permissions handler received unsupported payload",
    "request_permissions requires at least one permission",
    "request_permissions was cancelled before receiving a response",
    "request_plugin_install can only be used by the root thread",
    "request_user_input can only be used by the root thread",
    "request_user_input handler received unsupported payload",
    "request_user_input is unavailable in ",
    "request_user_input requires non-empty options for every question",
    "request_user_input was cancelled before receiving a response",
    "request_user_input_async handler received unsupported payload",
    "requested the last ",
    "resources/list failed: ",
    "resources/read failed: ",
    "resources/templates/list failed: ",
    "send_message_to_user_async handler received unsupported payload",
    "skill environment is not available for this callback",
    "skill metadata is too large to list",
    "skill name is ambiguous; use skills.list and pass the package for the intended skill",
    "skill package is not available",
    "skills.installations cursor is invalid",
    "skills.installations response budget leaves no room for an installation",
    "skills.list cursor is invalid",
    "skills.list response budget leaves no room for discovery warnings",
    "skills.read cursor is invalid",
    "skills.read response budget leaves no room for contents",
    "sleep handler received unsupported payload",
    "source and target environment IDs must differ. To copy within one environment, use a shell command.",
    "spawn_agent could not resolve the child model for reasoning effort validation",
    "spawn_agent could not resolve the child model for service tier validation",
    "subscription arguments exceed ",
    "subscription response exceeds the tool-output budget",
    "suggest_reason must not be empty",
    "target agent is missing an agent_path",
    "test_sync_tool barrier wait timed out",
    "test_sync_tool git enrichment wait timed out after ",
    "test_sync_tool handler received unsupported payload",
    "this exec-server cannot safely escalate with denied reads; upgrade the exec-server and retry",
    "timeout_ms must be at most ",
    "timeout_ms must be greater than zero",
    "tool call ID ",
    "tool call cancelled",
    "unable to locate image at `",
    "unable to process image: invalid or unsupported image data",
    "unable to process referenced image at `",
    "unable to read image at `",
    "unable to read referenced image at `",
    "unable to resolve image path `",
    "unable to resolve permission path in `",
    "unknown MCP server '",
    "unknown turn environment id `",
    "unsupported call: ",
    "unsupported custom tool call: ",
    "update_goal can only mark the existing goal complete, blocked, or paused at the user's explicit request; resume, budget-limited, and usage-limited status changes are controlled by the user or system",
    "update_plan handler received unsupported payload",
    "update_plan is a TODO/checklist tool and is not allowed in Plan mode",
    "view_image handler received unsupported payload",
    "view_image is not allowed because you do not support image inputs",
    "view_image.detail only supports `high` or `original`; omit `detail` for default high resized behavior, got `",
    "wait expects JSON arguments",
    "write_stdin approval failed: ",
    "write_stdin failed: ",
    "write_stdin handler received unsupported payload",
    "write_stdin rejected: ",
];

/// The openings of what an MCP call's output holds after its timing, when
/// Codex itself failed or refused the call. Ordered as [`OPENINGS`] is.
const MCP_OPENINGS: &[&str] = &[
    "MCP tool approval via request_user_input requires the root thread. Ask the parent agent to handle this request. Do not retry the blocked action until the parent confirms the blocker is resolved.",
    "MCP tool call blocked by app configuration",
    "MCP tool call cancelled before approval",
    "MCP tool call cancelled: interactive approval is unavailable in exec mode",
    "MCP tool call requires approval, but approval policy is never",
    "tool call error: ",
    "user cancelled MCP tool call",
    "user rejected MCP tool call",
];

/// Whether `text` opens with one of `openings`.
fn opens(openings: &[&str], text: &str) -> bool {
    // No opening starts another, so the one `text` opens with, if any, is
    // the last that does not sort after it.
    let after = openings.partition_point(|o| *o <= text);
    after > 0 && text.starts_with(openings[after - 1])
}

/// Whether the text of an output says its call failed.
pub(super) fn failed(text: &str) -> bool {
    opens(OPENINGS, text)
        || text == "denied"
        || stopped(text)
        || exited(text)
        || reported(text).is_some_and(|status| status != 0)
        || timed(text).is_some_and(mcp_failed)
}

/// The status in an output that is JSON holding one, as a string:
/// `{"output": …, "metadata": {"exit_code": N, …}}`. `shell` and
/// `apply_patch` answered so until May 2026.
pub(super) fn reported(text: &str) -> Option<i64> {
    if !text.starts_with("{\"output\":") {
        return None;
    }
    let said: serde_json::Value = serde_json::from_str(text).ok()?;
    said.get("metadata")?.get("exit_code")?.as_i64()
}

/// What an MCP call returned, when its output is one text that opens with
/// its timing: `Wall time: N seconds`, `Output:`, then the rest.
fn timed(text: &str) -> Option<&str> {
    let (time, rest) = text.strip_prefix("Wall time: ")?.split_once('\n')?;
    time.ends_with(" seconds")
        .then(|| rest.strip_prefix("Output:\n"))
        .flatten()
}

/// Whether `text` opens with a status that is not zero. `apply_patch` and
/// the tools that answer as it does open with one whether or not they
/// failed.
fn exited(text: &str) -> bool {
    status_after(text, "Exit code: ")
        .is_some_and(|(status, after)| status != 0 && after.starts_with('\n'))
}

/// Whether what follows the timing in an MCP call's output says Codex
/// failed or refused the call.
pub(super) fn mcp_failed(text: &str) -> bool {
    opens(MCP_OPENINGS, text)
}

/// Whether `text` is all a command the user stopped leaves:
/// `Wall time: N seconds`, then `aborted by user`.
fn stopped(text: &str) -> bool {
    text.strip_prefix("Wall time: ")
        .and_then(|rest| rest.strip_suffix(" seconds\naborted by user"))
        .is_some_and(|time| !time.contains('\n'))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case(OPENINGS)]
    #[case(MCP_OPENINGS)]
    fn openings_are_sorted_and_none_starts_another(#[case] openings: &[&str]) {
        for pair in openings.windows(2) {
            assert!(pair[0] < pair[1], "{pair:?}");
            assert!(!pair[1].starts_with(pair[0]), "{pair:?}");
        }
    }

    #[rstest]
    #[case::unknown("unsupported call: update_plan", true)]
    #[case::unread("failed to parse function arguments: invalid type", true)]
    #[case::unapplied("apply_patch verification failed: Failed to read file", true)]
    #[case::refused("patch rejected by user", true)]
    #[case::first("Agent depth limit reached. Solve the task yourself.", true)]
    #[case::last("write_stdin rejected: no", true)]
    #[case::bare_denial("denied", true)]
    #[case::stopped("Wall time: 6.0 seconds\naborted by user", true)]
    #[case::a_command_that_says_so("Wall time: 6.0 seconds\nOutput:\naborted by user", false)]
    #[case::denied_and_more("denied access to the loft", false)]
    #[case::ran(
        "Exit code: 0\nWall time: 0 seconds\nOutput:\nunsupported call: x",
        false
    )]
    #[case::exited("Exit code: 1\nWall time: 0 seconds\nOutput:\nno", true)]
    #[case::said_later("ok\nunsupported call: x", false)]
    #[case::reported(
        r#"{"output":"no","metadata":{"exit_code":1,"duration_seconds":0.1}}"#,
        true
    )]
    #[case::reported_fine(
        r#"{"output":"ok","metadata":{"exit_code":0,"duration_seconds":0.1}}"#,
        false
    )]
    #[case::json_of_its_own(r#"{"output":"x","exit_code":1}"#, false)]
    #[case::mcp_as_text(
        "Wall time: 0.0100 seconds\nOutput:\nuser rejected MCP tool call",
        true
    )]
    #[case::mcp_as_text_fine("Wall time: 0.0100 seconds\nOutput:\n3 issues found", false)]
    #[case::before_every_opening("AAA", false)]
    #[case::empty("", false)]
    fn an_output_fails_in_codexs_own_words(#[case] text: &str, #[case] want: bool) {
        assert_eq!(failed(text), want);
    }

    #[test]
    fn an_mcp_call_fails_after_its_timing() {
        assert!(mcp_failed("user rejected MCP tool call"));
        assert!(mcp_failed("tool call error: Transport(closed)"));
        assert!(!mcp_failed("3 issues found"));
    }
}

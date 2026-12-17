//! The binary's exit-status contract: 0 on hits, 1 on no match, 2 on error.

#![allow(clippy::disallowed_methods, reason = "tests make the files they read")]

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::prelude::*;
use predicates::str::diff;

fn tx() -> Command {
    Command::cargo_bin("tx").unwrap()
}

/// `tx` run by the user whose home directory is `home`, with nothing else in
/// its environment.
fn tx_at(home: &Path) -> Command {
    let mut cmd = tx();
    cmd.env_clear().env("HOME", home).env("USERPROFILE", home);
    // Windows programs fail to start without it.
    cmd.envs(std::env::var_os("SystemRoot").map(|root| ("SystemRoot", root)));
    cmd
}

/// The absolute path `path` names here; on Windows `/x` is `C:/x`.
fn work(path: &str) -> String {
    format!("{}{path}", if cfg!(windows) { "C:" } else { "" })
}

/// `path` as tx prints it.
fn shown(path: &Path) -> String {
    let text = path.to_str().unwrap();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.to_owned()
    }
}

#[test]
fn json_and_toon_keep_a_commands_newlines_and_tsv_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("p");
    std::fs::create_dir(&proj).unwrap();
    std::fs::write(
        proj.join("s.jsonl"),
        concat!(
            r#"{"type":"assistant","timestamp":"2026-12-10T07:00:05.000Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"cat > f <<'EOF'\n  a  b\nEOF"}}]}}"#,
            "\n",
        ),
    )
    .unwrap();
    let run = |format: &str| {
        let out = tx()
            .args(["ran", "EOF", format])
            .arg("--root")
            .arg(dir.path())
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let json: serde_json::Value = serde_json::from_str(run("-oj").trim()).unwrap();
    assert_eq!(json["text"], "cat > f <<'EOF'\n  a  b\nEOF");
    assert!(run("-on").contains(r"cat > f <<'EOF'\n  a  b\nEOF"));
    assert!(run("--tsv").ends_with("\tcat > f <<'EOF' a b EOF\n"));
}

#[test]
fn an_untimed_record_takes_the_latest_time_above_it() {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("p");
    std::fs::create_dir(&proj).unwrap();
    std::fs::write(
        proj.join("s.jsonl"),
        concat!(
            r#"{"type":"user","timestamp":"2026-12-10T07:00:05.000Z","message":{"role":"user","content":"hi"}}"#,
            "\n",
            r#"{"type":"tools-used","tools":"[\"Read\"]"}"#,
            "\n",
        ),
    )
    .unwrap();
    tx().args([
        "records",
        "tools-used",
        "--tsv",
        "--since",
        "2026-12-10T07:00:00Z",
    ])
    .arg("--root")
    .arg(dir.path())
    .assert()
    .code(0)
    .stdout(predicates::str::contains(
        "2026-12-10T07:00:05.000Z\ttools-used",
    ));
    tx().args(["records", "tools-used", "--until", "2026-12-10T07:00:00Z"])
        .arg("--root")
        .arg(dir.path())
        .assert()
        .code(1);
}

#[test]
fn denied_pairs_each_refused_call_with_who_refused_it() {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("p");
    std::fs::create_dir(&proj).unwrap();
    let call = |id: &str, cmd: &str| {
        format!(
            r#"{{"type":"assistant","timestamp":"2026-12-10T07:00:00.000Z","message":{{"content":[{{"type":"tool_use","id":"{id}","name":"Bash","input":{{"command":"{cmd}"}}}}]}}}}"#
        )
    };
    let result = |id: &str, text: &str| {
        let content = serde_json::to_string(text).unwrap();
        format!(
            r#"{{"type":"user","timestamp":"2026-12-10T07:00:01.000Z","message":{{"content":[{{"type":"tool_result","tool_use_id":"{id}","content":{content},"is_error":true}}]}}}}"#
        )
    };
    let lines = [
        call("t1", "git push --force"),
        result(
            "t1",
            "Permission for this action was denied by the Claude Code auto mode classifier. Reason: [Git Destructive]. If you have other tasks, continue.",
        ),
        call("t2", "git add -A"),
        result(
            "t2",
            "PreToolUse:Bash hook error: [command hook 1]: Blocked:\n  stage explicit paths.\n",
        ),
        call("t3", "ssh host"),
        result("t3", "Exit code 255\nPermission denied (publickey)."),
    ];
    std::fs::write(proj.join("s.jsonl"), lines.join("\n") + "\n").unwrap();
    let run = |args: &[&str]| {
        let mut cmd = tx();
        cmd.arg("--root").arg(dir.path()).args(args);
        cmd.assert()
    };
    run(&["denied", "--tsv"]).code(0).stdout(diff(concat!(
        "s.jsonl\t1\t2026-12-10T07:00:00.000Z\tBash\tclassifier\t\t[Git Destructive]\t{\"command\": \"git push --force\"}\n",
        "s.jsonl\t3\t2026-12-10T07:00:00.000Z\tBash\thook\tcommand hook 1\tBlocked: stage explicit paths.\t{\"command\": \"git add -A\"}\n",
    )));
    run(&["denied", "add", "--by", "hook", "--by", "user", "-oj"])
        .code(0)
        .stdout(predicates::str::contains(
            r#""by":"hook","hook":"command hook 1","reason":"Blocked:\n  stage explicit paths.","input":{"command":"git add -A"}"#,
        ))
        .stdout(predicates::str::contains("git push").not());
    run(&["denied", "--by", "hook", "-on"])
        .code(0)
        .stdout(predicates::str::contains(
            r"Blocked:\n  stage explicit paths.",
        ));
    run(&["denied", "--by", "user"]).code(1).stdout("");
    run(&["denied", "ssh"]).code(1);
    run(&["denied", "--by", "users"]).code(2).stderr(diff(
        "tx: argument --by: invalid choice: 'users', maybe you meant 'user'? (choose from 'classifier', 'no-verdict', 'safety-check', 'user', 'hook')\n",
    ));
    run(&["denied", "a", "b"]).code(2).stderr(diff(
        "tx: denied takes one argument; quote a pattern that has spaces\n",
    ));
    run(&["heard", "x", "--by", "tool"])
        .code(2)
        .stderr(diff("tx: --by applies to stats and denied\n"));
}

#[test]
fn version_is_one_line_of_two_fields() {
    let version = env!("CARGO_PKG_VERSION").replace('.', r"\.");
    let line = format!(r"\A{version} ([0-9a-f]{{40}}(-dirty)?|unknown)\n\z");
    tx().arg("--version")
        .assert()
        .success()
        .stdout(predicates::str::is_match(line).unwrap())
        .stderr("");
}

#[test]
fn argument_errors_exit_two_in_tx_format() {
    tx().args(["heard", "x", "--no-such-flag"])
        .assert()
        .code(2)
        .stderr(diff("tx: unrecognized arguments: --no-such-flag\n"));
}

/// One Antigravity conversation under `home`: its whole log, the compact
/// one beside it and a chunk of the same bytes, neither of which is read.
fn antigravity_conversation(home: &Path) -> PathBuf {
    let brain = home.join(".gemini/antigravity/brain");
    let logs = brain.join("c0ffee/.system_generated/logs");
    std::fs::create_dir_all(logs.join("chunks/transcript")).unwrap();
    let full = concat!(
        r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-12-10T07:00:00Z","content":"<USER_REQUEST>\nlist the attic\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nnoise\n</ADDITIONAL_METADATA>","media":[{"mime_type":"text/markdown","uri":"/moved/from/.user_uploaded/media_1_aa.md"},{"mime_type":"image/png","uri":"/moved/from/.user_uploaded/media_2_bb.png"}]}"#,
        "\n",
        r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-10T07:00:01Z","model":"m","content":"Looking.","tool_calls":[{"name":"run_command","args":{"CommandLine":"ls /attic"}},{"name":"read_file","args":{"Path":"/attic/map.txt"}}]}"#,
        "\n",
        r#"{"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-12-10T07:00:02Z","content":"Command exited with code 2.\n\nCommand output:\nls: /attic: No such file"}"#,
        "\n",
        r#"{"step_index":3,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-12-10T07:00:03Z","content":"Showing lines 1-1 of 1\n1: x marks the spot"}"#,
        "\n",
    );
    std::fs::write(logs.join("transcript_full.jsonl"), full).unwrap();
    std::fs::write(logs.join("transcript.jsonl"), full).unwrap();
    std::fs::write(logs.join("chunks/transcript/0.jsonl"), full).unwrap();
    // Two files attached to the prompt; only the text one is searched.
    let uploads = brain.join("c0ffee/.user_uploaded");
    std::fs::create_dir_all(&uploads).unwrap();
    std::fs::write(
        uploads.join("media_1_aa.md"),
        "# Notes\nthe rafters creak\n",
    )
    .unwrap();
    std::fs::write(uploads.join("media_2_bb.png"), "rafters in a picture").unwrap();
    // The app's list of its conversations: c0ffee started in /w/attic.
    let field = |number: u8, body: &[u8]| {
        let mut out = vec![number << 3 | 2, u8::try_from(body.len()).unwrap()];
        out.extend_from_slice(body);
        out
    };
    let uri = format!("file:///{}", work("/w/attic").trim_start_matches('/'));
    let summary = field(9, &field(1, uri.as_bytes()));
    let listed = [field(1, b"c0ffee"), field(2, &summary)].concat();
    std::fs::write(
        home.join(".gemini/antigravity/agyhub_summaries_proto.pb"),
        field(1, &listed),
    )
    .unwrap();
    brain
}

#[test]
fn an_antigravity_conversation_reads_as_one_transcript() {
    let home = tempfile::tempdir().unwrap();
    let brain = antigravity_conversation(home.path());
    let run = |args: &[&str]| {
        let mut cmd = tx_at(home.path());
        cmd.args(["--harness", "antigravity", "--tsv"]).args(args);
        cmd.assert().code(0)
    };
    let log = brain.join("c0ffee/.system_generated/logs/transcript_full.jsonl");
    run(&["files"]).stdout(diff(format!("{}\n", shown(&log))));
    run(&["heard", "attic"])
        .stdout(predicates::str::contains("c0ffee.jsonl\t1\t"))
        .stdout(predicates::str::contains("list the attic"))
        .stdout(predicates::str::contains("noise").not());
    run(&["said", "Looking"]).stdout(predicates::str::contains("c0ffee.jsonl\t2\t"));
    run(&["ran", "attic"]).stdout(predicates::str::contains("ls /attic"));
    run(&["reads"]).stdout(predicates::str::contains("/attic/map.txt"));
    run(&["errors"])
        .stdout(predicates::str::contains("ls: /attic: No such file"))
        .stdout(predicates::str::contains("read_file").not());
    // A text file attached to a prompt is heard, under the copy's name.
    run(&["heard", "rafters"]).stdout(diff(
        "c0ffee.jsonl\t1\t2026-12-10T07:00:00.000Z\tfile\t[media_1_aa.md] # Notes the rafters creak\n",
    ));
    let mut none = tx_at(home.path());
    none.args(["heard", "rafters", "--no-attachments"]);
    none.assert().code(1);
    run(&["cite", "c0ffee.jsonl:1"])
        .stdout(predicates::str::contains("media_1_aa.md"))
        .stdout(predicates::str::contains("image/png"))
        .stdout(predicates::str::contains("rafters").not());
    // One line alone still names the call it answers.
    run(&["cite", "c0ffee.jsonl:3"]).stdout(predicates::str::contains("[tool_result step2]"));
    run(&["cite", "c0ffee.jsonl:2"]).stdout(predicates::str::contains("run_command step2"));
}

#[test]
fn every_harness_is_searched_unless_some_are_named() {
    let home = tempfile::tempdir().unwrap();
    antigravity_conversation(home.path());
    let proj = home.path().join(".claude/projects/p");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        proj.join("s.jsonl"),
        concat!(
            r#"{"type":"user","timestamp":"2026-12-10T07:00:05.000Z","message":{"role":"user","content":"sweep the attic"}}"#,
            "\n",
        ),
    )
    .unwrap();
    let heard = |args: &[&str], claude: bool, antigravity: bool| {
        let mut cmd = tx_at(home.path());
        cmd.args(["heard", "attic", "--tsv"]).args(args);
        let out = cmd.assert().code(0).get_output().stdout.clone();
        let out = String::from_utf8(out).unwrap();
        assert_eq!(out.contains("sweep the attic"), claude, "{args:?}");
        assert_eq!(out.contains("list the attic"), antigravity, "{args:?}");
    };
    let home_dir = home.path().to_string_lossy();
    heard(&[], true, true);
    heard(&["--harness", "claude"], true, false);
    heard(&["--harness", "antigravity"], false, true);
    heard(
        &["--harness", "claude", "--harness", "antigravity"],
        true,
        true,
    );
    // Each harness says where its conversations started.
    heard(&["--cwd", &work("/w")], false, true);
    heard(&["--cwd", &work("/w/attic")], false, true);
    heard(&["--exclude-cwd", &work("/w/attic")], true, false);
    // With a root, a harness still keeps only its own transcripts.
    heard(&["--root", &home_dir], true, true);
    heard(
        &["--root", &home_dir, "--harness", "antigravity"],
        false,
        true,
    );
}

#[test]
fn this_session_is_the_harness_tx_runs_under() {
    let home = tempfile::tempdir().unwrap();
    antigravity_conversation(home.path());
    let mut cmd = tx_at(home.path());
    cmd.env("ANTIGRAVITY_CONVERSATION_ID", "c0ffee")
        .args(["heard", "attic", "--this-session"]);
    cmd.assert()
        .code(0)
        .stdout(predicates::str::contains("list the attic"));
    // Started from a Claude Code session, the agent's commands hold both
    // sessions' ids, and nothing says which is the nearer.
    cmd.env("CLAUDE_CODE_SESSION_ID", "5e55");
    cmd.assert().code(2).stderr(diff(
        "tx: --this-session: tx runs inside a session of each of claude, antigravity; say which with --harness\n",
    ));
    cmd.args(["--harness", "antigravity"]);
    cmd.assert()
        .code(0)
        .stdout(predicates::str::contains("list the attic"));
    tx().args(["--harness", "pi", "files"])
        .assert()
        .code(2)
        .stderr(diff(
            "tx: harness 'pi': not one of claude, antigravity, codex\n",
        ));
}

/// A Codex thread `7ead` under `home`, started in `/w/loft`, and the agent
/// it spawned, `5ub`. Returns the thread's file.
fn codex_thread(home: &Path) -> PathBuf {
    let day = home.join(".codex/sessions/2026/12/12");
    std::fs::create_dir_all(&day).unwrap();
    let thread = concat!(
        r#"{"timestamp":"2026-12-13T05:29:43.682Z","type":"session_meta","payload":{"session_id":"7ead","id":"7ead","timestamp":"2026-12-13T05:29:43.682Z","cwd":"/w/loft","originator":"codex_exec","history_mode":"paginated"}}"#,
        "\n",
        r#"{"timestamp":"2026-12-13T05:29:43.700Z","ordinal":1,"type":"response_item","payload":{"type":"message","id":"msg_1","role":"user","content":[{"type":"input_text","text":"<environment_context>\n  <cwd>/w/loft</cwd>\n</environment_context>"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1","content_item_kinds":["environments.environment_context"]}}}"#,
        "\n",
        r#"{"timestamp":"2026-12-13T05:29:43.710Z","ordinal":2,"type":"response_item","payload":{"type":"message","id":"msg_2","role":"user","content":[{"type":"input_text","text":"sweep the loft"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1","content_item_kinds":["user.text"]}}}"#,
        "\n",
        r#"{"timestamp":"2026-12-13T05:29:43.711Z","ordinal":3,"type":"event_msg","payload":{"type":"item_completed","thread_id":"7ead","turn_id":"t1","item":{"type":"UserMessage","id":"u1","content":[{"type":"text","text":"sweep the loft","text_elements":[]}]}}}"#,
        "\n",
        r#"{"timestamp":"2026-12-13T05:29:43.720Z","ordinal":4,"type":"event_msg","payload":{"type":"item_completed","thread_id":"7ead","turn_id":"t1","item":{"type":"AgentMessage","id":"msg_3","content":[{"type":"Text","text":"Sweeping."}]}}}"#,
        "\n",
        r#"{"timestamp":"2026-12-13T05:29:43.721Z","ordinal":5,"type":"response_item","payload":{"type":"message","id":"msg_3","role":"assistant","content":[{"type":"output_text","text":"Sweeping."}],"phase":"commentary"}}"#,
        "\n",
        r#"{"timestamp":"2026-12-13T05:29:43.730Z","ordinal":6,"type":"response_item","payload":{"type":"function_call","id":"fc_1","name":"exec_command","arguments":"{\"cmd\": \"ls /loft\"}","call_id":"call_ls"}}"#,
        "\n",
        r#"{"timestamp":"2026-12-13T05:29:43.740Z","ordinal":7,"type":"event_msg","payload":{"type":"item_completed","thread_id":"7ead","turn_id":"t1","item":{"type":"CommandExecution","id":"call_ls","command":["/bin/zsh","-lc","ls /loft"],"status":"failed","aggregated_output":"ls: /loft: No such file\n","exit_code":1}}}"#,
        "\n",
        r#"{"timestamp":"2026-12-13T05:29:43.741Z","ordinal":8,"type":"response_item","payload":{"type":"function_call_output","id":"fco_1","call_id":"call_ls","output":"Chunk ID: b8daff\nWall time: 0.0000 seconds\nProcess exited with code 1\nOriginal token count: 6\nOutput:\nls: /loft: No such file\n"}}"#,
        "\n",
        r#"{"timestamp":"2026-12-13T05:29:43.750Z","ordinal":9,"type":"response_item","payload":{"type":"custom_tool_call","id":"ctc_1","call_id":"call_patch","name":"apply_patch","input":"*** Begin Patch\n*** Add File: broom.txt\n+bristles\n*** End Patch\n"}}"#,
        "\n",
        r#"{"timestamp":"2026-12-13T05:29:43.760Z","ordinal":10,"type":"response_item","payload":{"type":"custom_tool_call_output","id":"ctco_1","call_id":"call_patch","output":"Exit code: 0\nWall time: 0 seconds\nOutput:\nSuccess. Updated the following files:\nA broom.txt\n"}}"#,
        "\n",
    );
    let file = day.join("rollout-2026-12-12T21-29-43-7ead.jsonl");
    let here = format!(r#""{}""#, work("/w/loft"));
    std::fs::write(&file, thread.replace(r#""/w/loft""#, &here)).unwrap();
    let agent = concat!(
        r#"{"timestamp":"2026-12-13T05:29:44.000Z","type":"session_meta","payload":{"session_id":"7ead","id":"5ub","parent_thread_id":"7ead","cwd":"/w/loft"}}"#,
        "\n",
        r#"{"timestamp":"2026-12-13T05:29:44.010Z","ordinal":1,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"dust the loft beams"}],"internal_chat_message_metadata_passthrough":{"content_item_kinds":["user.text"]}}}"#,
        "\n",
    );
    let agent = agent.replace(r#""/w/loft""#, &here);
    std::fs::write(day.join("rollout-2026-12-12T21-29-44-5ub.jsonl"), agent).unwrap();
    file
}

#[test]
fn a_codex_thread_reads_as_one_transcript() {
    let home = tempfile::tempdir().unwrap();
    let file = codex_thread(home.path());
    let run = |args: &[&str]| {
        let mut cmd = tx_at(home.path());
        cmd.args(["--harness", "codex", "--tsv", "-s", "7ead"])
            .args(args);
        cmd.assert().code(0)
    };
    run(&["files"]).stdout(diff(format!("{}\n", shown(&file))));
    // Each message is written twice; it is heard and said once, and what
    // the harness put before the model is not heard at all.
    run(&["heard", "loft"]).stdout(diff(
        "rollout-2026-12-12T21-29-43-7ead.jsonl\t3\t2026-12-13T05:29:43.710Z\tuser\tsweep the loft\n",
    ));
    run(&["said", "Sweeping"]).stdout(diff(
        "rollout-2026-12-12T21-29-43-7ead.jsonl\t6\t2026-12-13T05:29:43.721Z\tasst\tSweeping.\n",
    ));
    run(&["ran", "loft"]).stdout(predicates::str::contains("ls /loft"));
    run(&["called", "broom"]).stdout(predicates::str::contains("apply_patch"));
    run(&["errors"])
        .stdout(predicates::str::contains("ls: /loft: No such file"))
        .stdout(predicates::str::contains("apply_patch").not());
    // One line alone still names the call it answers.
    run(&["cite", "rollout-2026-12-12T21-29-43-7ead.jsonl:9"])
        .stdout(predicates::str::contains("[tool_result call_ls]"));
    run(&["files", "--cwd", &work("/w/loft")]).stdout(diff(format!("{}\n", shown(&file))));
    // Naming a harness keeps only its transcripts, however often it is
    // named.
    for times in [1, 3] {
        let mut others = tx_at(home.path());
        others.args(["--root", home.path().to_str().unwrap(), "files"]);
        others.args(["--harness", "claude"].repeat(times));
        others.assert().code(1).stdout("");
    }
    let mut elsewhere = tx_at(home.path());
    elsewhere.args(["files", "--cwd", &work("/w/cellar")]);
    elsewhere.assert().code(1);
    // The thread tx runs in is the one Codex names to its commands.
    let mut here = tx_at(home.path());
    here.env("CODEX_THREAD_ID", "7ead")
        .args(["heard", "loft", "--this-session", "--tsv"]);
    here.assert()
        .code(0)
        .stdout(predicates::str::contains("sweep the loft"))
        .stdout(predicates::str::contains("dust").not());
    // The agent the thread spawned is a file beside it, named for itself:
    // it is left out like any agent, and comes with its thread when asked.
    let heard = |args: &[&str]| {
        let mut cmd = tx_at(home.path());
        cmd.args(["heard", "loft", "--tsv"]).args(args);
        String::from_utf8(cmd.assert().code(0).get_output().stdout.clone()).unwrap()
    };
    assert!(!heard(&[]).contains("dust the loft beams"));
    assert!(heard(&["--subagents"]).contains("dust the loft beams"));
    let both = heard(&["--subagents", "-s", "7ead"]);
    assert!(both.contains("dust the loft beams") && both.contains("sweep the loft"));
    // Leaving the thread out leaves its agent out too.
    let mut neither = tx_at(home.path());
    neither.args(["heard", "loft", "--subagents", "--exclude-session", "7ead"]);
    neither.assert().code(1);
}

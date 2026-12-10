//! The binary's exit-status contract: 0 on hits, 1 on no match, 2 on error.

use assert_cmd::Command;
use predicates::str::diff;

fn tx() -> Command {
    Command::cargo_bin("tx").unwrap()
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
fn argument_errors_exit_two_in_tx_format() {
    tx().args(["heard", "x", "--no-such-flag"])
        .assert()
        .code(2)
        .stderr(diff("tx: unrecognized arguments: --no-such-flag\n"));
}

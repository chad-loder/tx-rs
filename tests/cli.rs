//! The binary's exit-status contract: 0 on hits, 1 on no match, 2 on error.

use assert_cmd::Command;
use predicates::str::diff;

fn tx() -> Command {
    Command::cargo_bin("tx").unwrap()
}

#[test]
fn argument_errors_exit_two_in_tx_format() {
    tx().args(["heard", "x", "--no-such-flag"])
        .assert()
        .code(2)
        .stderr(diff("tx: unrecognized arguments: --no-such-flag\n"));
}

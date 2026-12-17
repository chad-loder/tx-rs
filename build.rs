//! Sets `TX_COMMIT`, the second field of `tx --version`: the commit the
//! sources are from, with `-dirty` where they differ from it, or `unknown`.

#![allow(clippy::disallowed_methods, reason = "it reads its own package")]

use std::path::Path;
use std::process::Command;

/// What the binary is built from. A change elsewhere does not make it dirty.
const SOURCES: [&str; 4] = ["src", "build.rs", "Cargo.toml", "Cargo.lock"];

/// Cargo writes it into a published crate, which has no repository.
const PUBLISHED: &str = ".cargo_vcs_info.json";

fn main() {
    for path in SOURCES {
        println!("cargo::rerun-if-changed={path}");
    }
    let commit = if Path::new(PUBLISHED).exists() {
        published()
    } else {
        checked_out()
    };
    let commit = commit.unwrap_or_else(|| "unknown".to_owned());
    println!("cargo::rustc-env=TX_COMMIT={commit}");
}

fn published() -> Option<String> {
    let text = std::fs::read_to_string(PUBLISHED).ok()?;
    let (_, after) = text.split_once("\"sha1\"")?;
    let id = full_id(after.split('"').nth(1)?)?;
    // `cargo package --allow-dirty` adds it.
    let dirty = text.contains("\"dirty\": true");
    Some(marked(id, dirty))
}

fn checked_out() -> Option<String> {
    // Another project's repository may hold this directory.
    if !git(&["rev-parse", "--show-prefix"])?.is_empty() {
        return None;
    }
    // Written by each commit, checkout and reset.
    let moves = git(&["rev-parse", "--git-path", "logs/HEAD"])?;
    println!("cargo::rerun-if-changed={moves}");
    let head = git(&["rev-parse", "HEAD"])?;
    let mut status = vec!["status", "--porcelain", "--"];
    status.extend(SOURCES);
    Some(marked(full_id(&head)?, !git(&status)?.is_empty()))
}

fn marked(id: &str, dirty: bool) -> String {
    format!("{id}{}", if dirty { "-dirty" } else { "" })
}

fn full_id(id: &str) -> Option<&str> {
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    (id.len() == 40 && id.bytes().all(hex)).then_some(id)
}

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("--no-optional-locks")
        .args(args)
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    out.status.success().then(|| text.trim().to_owned())
}

//! Ad-hoc search over coding agents' session transcripts: Claude Code's,
//! and those of each other agent in [`harness`].
//!
//! [`run`] is the whole program; `main` only calls it. The modules are public
//! so tests and benches reach the same code the binary runs.

#![cfg_attr(
    test,
    allow(clippy::disallowed_methods, reason = "tests make the files they read")
)]

use std::ffi::OsString;
use std::io::Write as _;
use std::process::ExitCode;

use paths::Env as _;

pub mod abbrev;
pub mod app;
pub mod bounds;
pub mod cite;
pub mod cli;
pub mod clock;
pub mod context;
pub mod cwd;
pub mod encode;
pub mod error;
pub mod filter;
pub mod fnmatch;
pub mod glob;
pub mod harness;
pub mod kinds;
pub mod paths;
pub mod pattern;
pub mod pending;
pub mod reads;
pub mod record;
pub mod render;
pub mod scan;
pub mod search;
pub mod shell;
pub mod tools;
pub mod toon;
pub mod verbs;

/// Runs tx on `args`, the program name first, and returns its exit status:
/// 0 on hits, 1 on no match, 2 on error.
pub fn run<I, T>(args: I) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let words: Vec<String> = args
        .into_iter()
        .skip(1)
        .map(|a| a.into().to_string_lossy().into_owned())
        .collect();
    let env = paths::ProcessEnv;
    let fail = |msg: &dyn std::fmt::Display| {
        let _ = writeln!(std::io::stderr(), "tx: {msg}");
        ExitCode::from(2)
    };
    let format = match env.var("TX_FORMAT").filter(|s| !s.is_empty()) {
        None => cli::args::Format::Plain,
        Some(name) => match cli::args::Format::named(&name) {
            Some(f) => f,
            None => {
                return fail(&format!(
                    "TX_FORMAT {}: not one of plain, tsv, json, toon",
                    encode::quote(&name)
                ));
            }
        },
    };
    let defaults = cli::args::Defaults {
        format,
        width: env_int(&env, "TX_WIDTH", 130),
        jobs: env_int(&env, "TX_JOBS", 0),
        limit: env_int(&env, "TX_LIMIT", 40),
    };
    let a = match cli::args::parse(&words, defaults) {
        Ok(a) if a.help => {
            let _ = std::io::stdout().write_all(cli::HELP.as_bytes());
            return ExitCode::SUCCESS;
        }
        Ok(a) if a.version => {
            let line = concat!(env!("CARGO_PKG_VERSION"), " ", env!("TX_COMMIT"), "\n");
            let _ = std::io::stdout().write_all(line.as_bytes());
            return ExitCode::SUCCESS;
        }
        Ok(a) => a,
        Err(msg) => return fail(&msg),
    };
    let now = match env.var("TX_NOW").filter(|s| !s.is_empty()) {
        None => jiff::Timestamp::now(),
        Some(text) => match clock::utc(&text) {
            Some(t) => t,
            None => {
                return fail(&format!(
                    "TX_NOW {}: not an ISO 8601 instant such as 2026-12-09T12:00:00Z",
                    encode::quote(&text)
                ));
            }
        },
    };
    let world = app::World {
        env: &env,
        now,
        local: jiff::tz::TimeZone::system(),
        jobs: default_jobs(),
    };
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    let mut input = std::io::stdin().lock();
    let result = app::main(a, &world, &mut input, &mut out, &mut std::io::stderr());
    let flushed = out.flush();
    let closed = |e: &std::io::Error| e.kind() == std::io::ErrorKind::BrokenPipe;
    match (result, flushed) {
        // The reader of the output has what it wanted, as under `| head`.
        (Err(error::Error::Io { source, .. }), _) if closed(&source) => ExitCode::SUCCESS,
        (Ok(_), Err(e)) if closed(&e) => ExitCode::SUCCESS,
        (Err(e), _) => fail(&e),
        (Ok(_), Err(e)) => fail(&e),
        (Ok(code), Ok(())) => ExitCode::from(code),
    }
}

/// An integer environment variable, or `default` when unset or empty.
fn env_int(env: &impl paths::Env, key: &str, default: i64) -> i64 {
    env.var(key)
        .and_then(|v| v.trim().parse().ok())
        .filter(|&n: &i64| n != 0 || key != "TX_JOBS")
        .unwrap_or(default)
}

/// Performance cores, not every logical core: the scan is compute-bound,
/// and a thread on an efficiency core makes the whole run wait for it.
fn default_jobs() -> usize {
    let fallback = || std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    if !cfg!(target_os = "macos") {
        return fallback();
    }
    std::process::Command::new("sysctl")
        .args(["-n", "hw.perflevel0.logicalcpu"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(fallback)
}

/// Restores the default SIGPIPE disposition, so `tx … | head` ends quietly
/// instead of failing on a write to a closed pipe. Does nothing on Windows,
/// which has no such signal.
#[allow(unsafe_code, reason = "libc::signal has no safe wrapper in std")]
pub fn restore_sigpipe() {
    #[cfg(unix)]
    // SAFETY: called once at startup, before any thread exists.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

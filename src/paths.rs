//! Where Claude Code keeps its files, resolved the way Claude Code resolves
//! them.
//!
//! Each function mirrors one function in the Claude Code CLI (traced from
//! 2.1.299) and must keep its edge cases, including the ones that look like
//! mistakes:
//!
//! - The config directory treats an empty `CLAUDE_CONFIG_DIR` as set (JS
//!   `??`), while the global config file treats it as unset (JS `||`).
//! - Folder names are computed over UTF-16 code units, because the JS regex
//!   that builds them has no `u` flag: a character outside the BMP becomes
//!   `--`.
//!
//! Every function reads the process through an [`Env`]: pass [`ProcessEnv`]
//! for the real one, or a map to resolve for another environment.

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::error::{Error, Result};

/// Folder names longer than this are cut and given a hash suffix.
pub const NAME_MAX: usize = 200;

const BMP_MAX: u32 = 0xFFFF;
const BASE36: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// The process state path resolution reads: environment variables, the
/// password database and the working directory.
pub trait Env {
    /// The value of environment variable `key`, or `None` when it is unset.
    fn var(&self, key: &str) -> Option<String>;

    /// The home directory the password database gives `user`, or the current
    /// user when `user` is `None`; `None` when there is no such entry.
    fn passwd_home(&self, user: Option<&str>) -> Option<String> {
        passwd_home(user)
    }

    /// The working directory.
    ///
    /// # Errors
    ///
    /// When the OS cannot report it, or it is not UTF-8.
    fn cwd(&self) -> io::Result<String> {
        path_string(std::env::current_dir()?)
    }
}

/// The running process: its environment, password database and working
/// directory.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessEnv;

impl Env for ProcessEnv {
    fn var(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }
}

/// A map of environment variables, with the process's password database and
/// working directory.
impl<S: BuildHasher> Env for HashMap<String, String, S> {
    fn var(&self, key: &str) -> Option<String> {
        self.get(key).cloned()
    }
}

fn passwd_home(user: Option<&str>) -> Option<String> {
    use nix::unistd::{Uid, User};
    let entry = match user {
        None => User::from_uid(Uid::current()),
        Some(name) => User::from_name(name),
    };
    path_string(entry.ok()??.dir).ok()
}

fn path_string(p: PathBuf) -> io::Result<String> {
    p.into_os_string()
        .into_string()
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
}

fn nfc(s: &str) -> String {
    s.nfc().collect()
}

/// `b` joined onto `a` with one `/`; an absolute `b` replaces `a`.
pub(crate) fn join(a: &str, b: &str) -> String {
    if b.starts_with('/') {
        b.to_owned()
    } else if a.is_empty() || a.ends_with('/') {
        format!("{a}{b}")
    } else {
        format!("{a}/{b}")
    }
}

/// `p` split at its last `/` into head and tail; the head keeps its
/// trailing slashes only when it is all slashes.
fn split(p: &str) -> (&str, &str) {
    let (head, tail) = p.split_at(p.rfind('/').map_or(0, |k| k + 1));
    let trimmed = head.trim_end_matches('/');
    (if trimmed.is_empty() { head } else { trimmed }, tail)
}

/// `path` with `.`, `..` and repeated slashes resolved lexically; exactly
/// two leading slashes survive, and an empty path is `.`.
pub(crate) fn normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    let slashes = if path.starts_with("//") && !path.starts_with("///") {
        2
    } else {
        usize::from(path.starts_with('/'))
    };
    let mut parts: Vec<&str> = Vec::new();
    for comp in path.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp != ".." || (slashes == 0 && parts.is_empty()) || parts.last() == Some(&"..") {
            parts.push(comp);
        } else {
            parts.pop();
        }
    }
    let out = "/".repeat(slashes) + &parts.join("/");
    if out.is_empty() { ".".to_owned() } else { out }
}

/// `path` with a leading `~` expanded: `~` from `$HOME`, else the password
/// database; `~user` from the password database. Unknown users leave `path` as is.
pub(crate) fn expand_user(path: &str, env: &impl Env) -> String {
    if !path.starts_with('~') {
        return path.to_owned();
    }
    let i = path[1..].find('/').map_or(path.len(), |k| k + 1);
    let home = if i == 1 {
        env.var("HOME").or_else(|| env.passwd_home(None))
    } else {
        env.passwd_home(Some(&path[1..i]))
    };
    let Some(home) = home else {
        return path.to_owned();
    };
    let out = format!("{}{}", home.trim_end_matches('/'), &path[i..]);
    if out.is_empty() { "/".to_owned() } else { out }
}

fn cwd(env: &impl Env) -> Result<String> {
    env.cwd().map_err(|source| Error::Io {
        path: PathBuf::from("."),
        source,
    })
}

/// A file or directory named on the command line, ready to open.
///
/// `~` is expanded and a relative path made absolute against the working
/// directory. Unicode form is left alone: a normalization-sensitive
/// filesystem may hold a name only in the form `arg` spells it.
///
/// # Errors
///
/// When `arg` is relative and the working directory cannot be read.
pub fn arg_path(arg: &str, env: &impl Env) -> Result<String> {
    let p = expand_user(arg, env);
    if p.starts_with('/') {
        Ok(normpath(&p))
    } else {
        Ok(normpath(&join(&cwd(env)?, &p)))
    }
}

/// The canonical form of an absolute `path`, never failing: symlinks
/// resolved where they exist, missing components kept as given, and a
/// symlink loop left unresolved.
fn realpath(path: &str) -> String {
    enum Part {
        Name(String),
        Resolved(String),
    }
    let mut rest: Vec<Part> = path.rsplit('/').map(|s| Part::Name(s.to_owned())).collect();
    let mut seen: HashMap<String, Option<String>> = HashMap::new();
    let mut out = "/".to_owned();
    while let Some(part) = rest.pop() {
        let name = match part {
            Part::Resolved(link) => {
                seen.insert(link, Some(out.clone()));
                continue;
            }
            Part::Name(name) => name,
        };
        if name.is_empty() || name == "." {
            continue;
        }
        if name == ".." {
            out.truncate(out.rfind('/').unwrap_or(0));
            if out.is_empty() {
                out.push('/');
            }
            continue;
        }
        let newpath = if out == "/" {
            format!("/{name}")
        } else {
            format!("{out}/{name}")
        };
        let is_link = std::fs::symlink_metadata(&newpath).is_ok_and(|m| m.file_type().is_symlink());
        if !is_link {
            out = newpath;
            continue;
        }
        if let Some(cached) = seen.get(&newpath) {
            // A link seen but not yet resolved is a loop: keep it unresolved.
            out = cached.clone().unwrap_or(newpath);
            continue;
        }
        let Some(target) = std::fs::read_link(&newpath)
            .ok()
            .and_then(|t| path_string(t).ok())
        else {
            out = newpath;
            continue;
        };
        if target.starts_with('/') {
            "/".clone_into(&mut out);
        }
        seen.insert(newpath.clone(), None);
        rest.push(Part::Resolved(newpath));
        rest.extend(target.rsplit('/').map(|s| Part::Name(s.to_owned())));
    }
    out
}

/// `path` with each existing component in the case the filesystem stores,
/// as `getcwd` reports it. On macOS a case-insensitive volume accepts any
/// case, but Claude Code records the stored one. Elsewhere `path` is
/// returned as is.
#[must_use]
pub fn true_case(path: &str) -> String {
    #[cfg(target_vendor = "apple")]
    return true_case_with(path, stored_path);
    #[cfg(not(target_vendor = "apple"))]
    path.to_owned()
}

/// [`true_case`] with `stored` as the lookup of an existing directory's
/// stored path. `path` comes back unchanged when the lookup fails.
pub fn true_case_with(path: &str, stored: impl Fn(&str) -> io::Result<String>) -> String {
    let mut head = path;
    let mut tail = String::new();
    while !head.is_empty() && !Path::new(head).exists() {
        let (h, part) = split(head);
        if part.is_empty() {
            return path.to_owned();
        }
        tail = if tail.is_empty() {
            part.to_owned()
        } else {
            format!("{part}/{tail}")
        };
        head = h;
    }
    match stored(head) {
        Ok(s) if tail.is_empty() => s,
        Ok(s) => join(&s, &tail),
        Err(_) => path.to_owned(),
    }
}

#[cfg(target_vendor = "apple")]
fn stored_path(dir: &str) -> io::Result<String> {
    use nix::fcntl::{FcntlArg, fcntl};
    let file = std::fs::File::open(dir)?;
    let mut out = PathBuf::new();
    fcntl(&file, FcntlArg::F_GETPATH(&mut out))?;
    path_string(out)
}

/// A directory named on the command line in the form Claude Code records a
/// working directory: absolute, symlinks resolved, stored case, NFC. A
/// directory that no longer exists keeps the case `arg` gives it.
///
/// # Errors
///
/// As [`arg_path`].
pub fn canonical_path(arg: &str, env: &impl Env) -> Result<String> {
    Ok(nfc(&true_case(&realpath(&arg_path(arg, env)?))))
}

/// A path glob from the command line, made absolute the way [`arg_path`]
/// makes a path absolute, since globs are matched against absolute paths: a
/// leading `~` is expanded, and one starting `./` or `../` is taken from the
/// working directory. A trailing `/` is kept.
///
/// # Errors
///
/// When `glob` is relative to the working directory and that cannot be read.
pub fn arg_glob(glob: &str, env: &impl Env) -> Result<String> {
    if glob == "~" || glob.starts_with("~/") {
        return Ok(expand_user("~", env) + &glob[1..]);
    }
    if glob == "." || glob == ".." || glob.starts_with("./") || glob.starts_with("../") {
        let absolute = normpath(&join(&cwd(env)?, glob));
        return Ok(if glob.ends_with('/') {
            absolute + "/"
        } else {
            absolute
        });
    }
    Ok(glob.to_owned())
}

/// The home directory as Node's `os.homedir()` finds it: `$HOME` whenever it
/// is set, else the password database, else the process's own `~`.
fn home(env: &impl Env) -> String {
    env.var("HOME")
        .or_else(|| env.passwd_home(None))
        .unwrap_or_else(|| expand_user("~", &ProcessEnv))
}

/// `$CLAUDE_CONFIG_DIR` when set, even to "", else `~/.claude`; NFC.
pub fn config_dir(env: &impl Env) -> String {
    let d = env
        .var("CLAUDE_CONFIG_DIR")
        .unwrap_or_else(|| join(&home(env), ".claude"));
    nfc(&d)
}

/// The directory holding one folder of transcripts per project.
pub fn projects_dir(env: &impl Env) -> String {
    join(&config_dir(env), "projects")
}

/// The global config file (`~/.claude.json` by default).
///
/// A legacy `<config dir>/.config.json` wins when it is a regular file that
/// is non-empty, or writable while the current file does not exist. Claude
/// Code skips that check for diskless host launches, which tx cannot see.
pub fn global_config_file(env: &impl Env) -> String {
    let base = env
        .var("CLAUDE_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| home(env));
    let oauth = env
        .var("CLAUDE_CODE_CUSTOM_OAUTH_URL")
        .is_some_and(|v| !v.is_empty());
    let current = join(
        &base,
        if oauth {
            ".claude-custom-oauth.json"
        } else {
            ".claude.json"
        },
    );
    let legacy = join(&config_dir(env), ".config.json");
    let Ok(st) = std::fs::metadata(&legacy) else {
        return current;
    };
    let writable_unused = st.mode() & 0o222 != 0 && !Path::new(&current).exists();
    if st.is_file() && (st.len() > 0 || writable_unused) {
        legacy
    } else {
        current
    }
}

/// `(h << 5) - h + code unit`, over UTF-16 code units, as a signed int32.
#[must_use]
pub fn js_string_hash(s: &str) -> i32 {
    let h = s.encode_utf16().fold(0u32, |h, unit| {
        h.wrapping_mul(31).wrapping_add(u32::from(unit))
    });
    h.cast_signed()
}

fn base36(mut n: u32) -> String {
    let mut out = Vec::new();
    loop {
        out.push(BASE36[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.iter().rev().map(|&b| char::from(b)).collect()
}

/// Claude Code's folder name for a directory, ignoring any override.
///
/// Every UTF-16 code unit that is not an ASCII letter or digit becomes "-";
/// a result over [`NAME_MAX`] is cut to that length and suffixed with
/// `-<base-36 hash of the original path>`.
#[must_use]
pub fn sanitize_path(path: &str) -> String {
    let mut name = String::with_capacity(path.len());
    for c in path.chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c);
        } else if u32::from(c) > BMP_MAX {
            name.push_str("--");
        } else {
            name.push('-');
        }
    }
    if name.len() <= NAME_MAX {
        return name;
    }
    name.truncate(NAME_MAX);
    format!("{name}-{}", base36(js_string_hash(path).unsigned_abs()))
}

/// `$CLAUDE_CODE_PROJECT_DIR_NAME`, honored only with `$CLAUDE_CONFIG_DIR`
/// set and non-empty, and only when it is a safe single path component.
pub fn dir_name_override(env: &impl Env) -> Option<String> {
    env.var("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty())?;
    let name = env.var("CLAUDE_CODE_PROJECT_DIR_NAME")?;
    let safe = (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    (safe && !is_reserved(&name)).then_some(name)
}

/// A Windows device name: `con`, `prn`, `aux`, `nul`, `com0`-`com9` or
/// `lpt0`-`lpt9`, in any case.
fn is_reserved(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(lower.as_str(), "con" | "prn" | "aux" | "nul")
        || (lower.len() == 4
            && (lower.starts_with("com") || lower.starts_with("lpt"))
            && lower.as_bytes()[3].is_ascii_digit())
}

/// The folder name Claude Code files a session started in `cwd` under.
///
/// `cwd` is the absolute, symlink-resolved directory, as transcripts record
/// it; it is NFC-normalized here, as Claude Code normalizes its original cwd.
pub fn project_dir_name(cwd: &str, env: &impl Env) -> String {
    dir_name_override(env).unwrap_or_else(|| sanitize_path(&nfc(cwd)))
}

/// The folder of transcripts for sessions started in `cwd`.
pub fn project_dir(cwd: &str, env: &impl Env) -> String {
    join(&projects_dir(env), &project_dir_name(cwd, env))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use rstest::rstest;

    use super::*;

    /// An environment with a fixed working directory and, optionally, no
    /// password entry.
    pub(crate) struct FakeEnv {
        pub(crate) vars: HashMap<String, String>,
        pub(crate) cwd: String,
        pub(crate) passwd: bool,
    }

    impl FakeEnv {
        pub(crate) fn new(vars: &[(&str, &str)], cwd: &str) -> Self {
            let vars = vars
                .iter()
                .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                .collect();
            Self {
                vars,
                cwd: cwd.to_owned(),
                passwd: true,
            }
        }
    }

    impl Env for FakeEnv {
        fn var(&self, key: &str) -> Option<String> {
            self.vars.get(key).cloned()
        }
        fn passwd_home(&self, user: Option<&str>) -> Option<String> {
            if self.passwd { passwd_home(user) } else { None }
        }
        fn cwd(&self) -> io::Result<String> {
            Ok(self.cwd.clone())
        }
    }

    pub(crate) fn env(vars: &[(&str, &str)]) -> HashMap<String, String> {
        vars.iter()
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    }

    fn s(path: &Path) -> String {
        path.to_str().unwrap().to_owned()
    }

    // Each expected name is p0() from the Claude Code CLI, run under Node.
    #[rstest]
    #[case::plain("/home/user/dev/app", "-home-user-dev-app")]
    #[case::dot("/home/user/dev/a.b", "-home-user-dev-a-b")]
    #[case::nfc("/srv/caf\u{e9}", "-srv-caf-")]
    #[case::nfd("/srv/cafe\u{301}", "-srv-cafe-")]
    #[case::astral("/srv/\u{1f600}x", "-srv---x")]
    #[case::long(&format!("/{}", "d".repeat(250)), &format!("-{}-bagbv5", "d".repeat(199)))]
    #[case::long_wide(
        &format!("/{}{}", "\u{e9}".repeat(120), "/\u{1f600}".repeat(30)),
        &format!("{}-6nyypb", "-".repeat(200)),
    )]
    #[case::empty("", "")]
    #[case::root("/", "-")]
    #[case::name_max(&format!("/{}", "a".repeat(199)), &format!("-{}", "a".repeat(199)))]
    #[case::one_over(&format!("/{}", "a".repeat(200)), &format!("-{}-b6ymvl", "a".repeat(199)))]
    #[case::cut_splits_dashes(
        &format!("/{}\u{1f600}", "a".repeat(198)),
        &format!("-{}--b5wpam", "a".repeat(198)),
    )]
    #[case::windows("C:\\Users\\dev\\app", "C--Users-dev-app")]
    #[case::long_tail(&format!("/srv/x{}", "y".repeat(400)), &format!("-srv-x{}-c4vgj3", "y".repeat(194)))]
    fn sanitize_path_matches_claude_code(#[case] path: &str, #[case] name: &str) {
        assert_eq!(sanitize_path(path), name);
    }

    #[rstest]
    #[case("a", 97)]
    #[case("/home/user/dev/app", 278_550_980)]
    #[case("\u{1f600}", 1_772_899)]
    #[case("", 0)]
    #[case("/", 47)]
    #[case::wraps(&format!("/{}", "a".repeat(200)), -676_821_585)]
    fn js_string_hash_matches_claude_code(#[case] s: &str, #[case] h: i32) {
        assert_eq!(js_string_hash(s), h);
    }

    #[test]
    fn project_dir_name_normalizes_to_nfc() {
        assert_eq!(project_dir_name("/srv/cafe\u{301}", &env(&[])), "-srv-caf-");
    }

    #[test]
    fn config_dir_defaults_and_empty_value() {
        assert_eq!(config_dir(&env(&[("HOME", "/h")])), "/h/.claude");
        assert_eq!(
            config_dir(&env(&[("HOME", "/h"), ("CLAUDE_CONFIG_DIR", "/c")])),
            "/c"
        );
        // `??` in Claude Code: an empty value is used as is.
        assert_eq!(
            config_dir(&env(&[("HOME", "/h"), ("CLAUDE_CONFIG_DIR", "")])),
            ""
        );
        assert_eq!(projects_dir(&env(&[("HOME", "/h")])), "/h/.claude/projects");
    }

    #[test]
    fn config_dir_is_nfc_and_home_falls_back_to_passwd() {
        assert_eq!(
            config_dir(&env(&[("CLAUDE_CONFIG_DIR", "/c/cafe\u{301}")])),
            "/c/caf\u{e9}"
        );
        assert!(config_dir(&env(&[])).ends_with("/.claude"));
        assert_eq!(config_dir(&env(&[("HOME", "")])), ".claude");
    }

    #[rstest]
    #[case(&"x".repeat(64), true)]
    #[case("a_b-c", true)]
    #[case("lpt9", false)]
    #[case("Con", false)]
    #[case("a.b", false)]
    #[case(&"x".repeat(65), false)]
    fn override_name_rules(#[case] name: &str, #[case] ok: bool) {
        let e = env(&[
            ("CLAUDE_CONFIG_DIR", "/c"),
            ("CLAUDE_CODE_PROJECT_DIR_NAME", name),
        ]);
        assert_eq!(dir_name_override(&e).as_deref() == Some(name), ok);
    }

    #[test]
    fn override_ignored_with_empty_config_dir() {
        let e = env(&[
            ("CLAUDE_CONFIG_DIR", ""),
            ("CLAUDE_CODE_PROJECT_DIR_NAME", "shared"),
        ]);
        assert_eq!(dir_name_override(&e), None);
    }

    #[test]
    fn override_needs_config_dir_and_a_safe_name() {
        let base = [("HOME", "/h"), ("CLAUDE_CODE_PROJECT_DIR_NAME", "shared")];
        assert_eq!(project_dir_name("/x/y", &env(&base)), "-x-y");
        let mut with_dir = env(&base);
        with_dir.insert("CLAUDE_CONFIG_DIR".into(), "/c".into());
        assert_eq!(project_dir_name("/x/y", &with_dir), "shared");
        assert_eq!(project_dir("/x/y", &with_dir), "/c/projects/shared");
        for bad in ["nul", "COM1", "a/b", "", &"x".repeat(65)] {
            let mut e = with_dir.clone();
            e.insert("CLAUDE_CODE_PROJECT_DIR_NAME".into(), bad.into());
            assert_eq!(project_dir_name("/x/y", &e), "-x-y");
        }
    }

    #[test]
    fn global_config_file_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir(&home).unwrap();
        let e = env(&[("HOME", &s(&home))]);
        assert_eq!(global_config_file(&e), s(&home.join(".claude.json")));
        let mut oauth = e.clone();
        oauth.insert("CLAUDE_CODE_CUSTOM_OAUTH_URL".into(), "https://x".into());
        assert_eq!(
            global_config_file(&oauth),
            s(&home.join(".claude-custom-oauth.json"))
        );
        // `||` in Claude Code: an empty CLAUDE_CONFIG_DIR falls back to home here.
        let mut empty = e.clone();
        empty.insert("CLAUDE_CONFIG_DIR".into(), String::new());
        assert_eq!(global_config_file(&empty), s(&home.join(".claude.json")));

        let cfg = tmp.path().join("cfg");
        fs::create_dir(&cfg).unwrap();
        let mut e_cfg = e.clone();
        e_cfg.insert("CLAUDE_CONFIG_DIR".into(), s(&cfg));
        assert_eq!(global_config_file(&e_cfg), s(&cfg.join(".claude.json")));

        let legacy = cfg.join(".config.json");
        fs::write(&legacy, "{}").unwrap();
        assert_eq!(global_config_file(&e_cfg), s(&legacy));

        fs::write(&legacy, "").unwrap();
        assert_eq!(global_config_file(&e_cfg), s(&legacy)); // writable, no current file
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o444)).unwrap();
        assert_eq!(global_config_file(&e_cfg), s(&cfg.join(".claude.json"))); // empty, read-only
        fs::set_permissions(&legacy, fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(cfg.join(".claude.json"), "{}").unwrap();
        assert_eq!(global_config_file(&e_cfg), s(&cfg.join(".claude.json")));
        fs::write(&legacy, "{}").unwrap();
        assert_eq!(global_config_file(&e_cfg), s(&legacy)); // non-empty legacy wins anyway
    }

    #[test]
    fn legacy_config_that_is_a_directory_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join(".config.json")).unwrap();
        let e = env(&[("HOME", "/h"), ("CLAUDE_CONFIG_DIR", &s(tmp.path()))]);
        assert_eq!(global_config_file(&e), s(&tmp.path().join(".claude.json")));
    }

    #[test]
    fn arg_path_expands_and_absolutizes() {
        let e = FakeEnv::new(&[("HOME", "/home/user")], "/t/w");
        assert_eq!(arg_path("~/x", &e).unwrap(), "/home/user/x");
        assert_eq!(arg_path("sub/t.jsonl", &e).unwrap(), "/t/w/sub/t.jsonl");
        assert_eq!(arg_path("/abs/../abs/t.jsonl", &e).unwrap(), "/abs/t.jsonl");
    }

    #[test]
    fn arg_glob_expands_leading_tilde() {
        let e = FakeEnv::new(&[("HOME", "/home/user")], "/t");
        assert_eq!(arg_glob("~/dev/**", &e).unwrap(), "/home/user/dev/**");
        assert_eq!(arg_glob("**/*.py", &e).unwrap(), "**/*.py");
        assert_eq!(arg_glob("a~b", &e).unwrap(), "a~b");
    }

    #[test]
    fn arg_glob_resolves_relative_globs() {
        let e = FakeEnv::new(&[], "/t/w/sub");
        assert_eq!(arg_glob("./src/**", &e).unwrap(), "/t/w/sub/src/**");
        assert_eq!(arg_glob("../src/", &e).unwrap(), "/t/w/src/");
        assert_eq!(arg_glob(".", &e).unwrap(), "/t/w/sub");
    }

    #[test]
    fn canonical_path_restores_stored_case() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("MixedCase")).unwrap();
        let probe = tmp.path().join("mixedcase");
        if !probe.exists() {
            return; // case-sensitive filesystem
        }
        let got = canonical_path(&format!("{}/new", s(&probe)), &ProcessEnv).unwrap();
        assert!(got.ends_with("/MixedCase/new"), "{got}");
    }

    #[test]
    fn canonical_path_resolves_symlinks_and_keeps_missing_parts() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, tmp.path().join("link")).unwrap();
        std::os::unix::fs::symlink("loop", tmp.path().join("loop")).unwrap();
        let base = canonical_path(&s(&real), &ProcessEnv).unwrap();
        let link = format!("{}/link/new/x", s(tmp.path()));
        assert_eq!(canonical_path(&link, &ProcessEnv).unwrap(), base + "/new/x");
        let looped = canonical_path(&format!("{}/loop", s(tmp.path())), &ProcessEnv).unwrap();
        assert!(looped.ends_with("/loop"), "{looped}");
    }

    #[test]
    fn true_case_falls_back_to_the_path_it_was_given() {
        let tmp = tempfile::tempdir().unwrap();
        let p = s(tmp.path());
        let fail = |_: &str| Err(io::Error::other("denied"));
        // The directory cannot be opened, or the lookup itself fails.
        assert_eq!(true_case_with(&p, fail), p);
        assert_eq!(
            true_case_with("/no-such-dir-zz/", |_| Ok("/x".into())),
            "/no-such-dir-zz/"
        );
        let deeper = format!("{p}/new/deeper");
        assert_eq!(true_case(&deeper), true_case(&p) + "/new/deeper");
    }

    #[cfg(not(target_vendor = "apple"))]
    #[test]
    fn true_case_is_the_identity_without_f_getpath() {
        assert_eq!(true_case("/TMP"), "/TMP");
    }

    #[test]
    fn home_falls_back_without_a_password_entry() {
        let mut e = FakeEnv::new(&[], "/");
        e.passwd = false;
        assert_eq!(
            config_dir(&e),
            join(&expand_user("~", &ProcessEnv), ".claude")
        );
    }

    #[rstest]
    #[case("", ".")]
    #[case("//a//b/", "//a/b")]
    #[case("///a", "/a")]
    #[case("/..", "/")]
    #[case("../a/./b/..", "../a")]
    fn normpath_resolves_lexically(#[case] path: &str, #[case] want: &str) {
        assert_eq!(normpath(path), want);
    }
}

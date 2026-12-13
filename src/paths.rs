//! Paths as the user types them and as transcripts record them: `~`,
//! relative and symlinked paths resolved, and case restored.
//!
//! Every function reads the process through an [`Env`]: pass [`ProcessEnv`]
//! for the real one, or a map to resolve for another environment.

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::io;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

use crate::error::{Error, Result};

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

/// A reference reads what it refers to, so a `&dyn Env` is an [`Env`].
impl<E: Env + ?Sized> Env for &E {
    fn var(&self, key: &str) -> Option<String> {
        (**self).var(key)
    }

    fn passwd_home(&self, user: Option<&str>) -> Option<String> {
        (**self).passwd_home(user)
    }

    fn cwd(&self) -> io::Result<String> {
        (**self).cwd()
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

pub(crate) fn nfc(s: &str) -> String {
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
/// The user's home directory: `$HOME`, else the password database's.
pub(crate) fn home(env: &impl Env) -> String {
    env.var("HOME")
        .or_else(|| env.passwd_home(None))
        .unwrap_or_else(|| expand_user("~", &ProcessEnv))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;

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

    pub(crate) fn s(path: &Path) -> String {
        path.to_str().unwrap().to_owned()
    }

    // Each expected name is p0() from the Claude Code CLI, run under Node.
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
        assert_eq!(home(&e), expand_user("~", &ProcessEnv));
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

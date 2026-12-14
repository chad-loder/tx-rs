//! Paths as the user types them and as transcripts record them: `~`,
//! relative and symlinked paths resolved, and case restored.
//!
//! Two kinds of path are kept apart by type. A [`LocalPath`] names something
//! on this machine, follows its rules and can be opened. A [`RecordedPath`]
//! is one an agent wrote down, follows the rules of the machine the agent ran
//! on, and can only be compared, matched and printed. Both are an
//! [`AbsPath`]: absolute, normalized and separated by `/`, whichever system
//! they come from.
//!
//! Every function reads the process through an [`Env`]: pass [`ProcessEnv`]
//! for the real one, or a map to resolve for another environment.

#![allow(
    clippy::disallowed_methods,
    reason = "the types here are what the rest of the crate opens files with"
)]

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File, Metadata, ReadDir};
use std::hash::{BuildHasher, Hash, Hasher};
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;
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

#[cfg(unix)]
fn passwd_home(user: Option<&str>) -> Option<String> {
    use nix::unistd::{Uid, User};
    let entry = match user {
        None => User::from_uid(Uid::current()),
        Some(name) => User::from_name(name),
    };
    path_string(entry.ok()??.dir).ok()
}

#[cfg(not(unix))]
fn passwd_home(user: Option<&str>) -> Option<String> {
    match user {
        None => path_string(std::env::home_dir()?).ok(),
        Some(_) => None,
    }
}

fn path_string(p: PathBuf) -> io::Result<String> {
    p.into_os_string()
        .into_string()
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
}

pub(crate) fn nfc(s: &str) -> String {
    s.nfc().collect()
}

/// Whose rules a path follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Style {
    /// `/` separates and is the one root; any other character is part of a
    /// name, and case counts.
    Posix,
    /// `\` and `/` separate, a drive or a network share is the root, and
    /// case does not count.
    Windows,
}

impl Style {
    /// The style of the machine tx runs on.
    pub const HOST: Self = if cfg!(windows) {
        Self::Windows
    } else {
        Self::Posix
    };

    /// `text` with `/` as its only separator.
    fn slashed(self, text: &str) -> Cow<'_, str> {
        match self {
            Self::Windows if text.contains('\\') => Cow::Owned(text.replace('\\', "/")),
            _ => Cow::Borrowed(text),
        }
    }
}

/// `text`, naming something on this machine, with `/` as its only separator.
pub(crate) fn slashed(text: &str) -> Cow<'_, str> {
    Style::HOST.slashed(text)
}

/// The drive letter `text` opens with, as in `C:`, and what follows it.
fn drive(text: &str) -> Option<(char, &str)> {
    let letter = text.chars().next().filter(char::is_ascii_alphabetic)?;
    let rest = text[1..].strip_prefix(':')?;
    Some((letter.to_ascii_uppercase(), rest))
}

/// Whether `text` is absolute on a Windows drive: `C:\x` or `C:/x`.
pub(crate) fn on_drive(text: &str) -> bool {
    drive(text).is_some_and(|(_, rest)| rest.starts_with(['/', '\\']))
}

/// An absolute path, normalized: `.`, `..` and repeated separators are
/// resolved without going above its root, and `/` separates whichever
/// [`Style`] it has. Its Unicode form is the one it was given in.
///
/// Its text is `/a/b`, `C:/a/b` with the drive in uppercase, or
/// `//server/share/a`. Two Windows paths that differ only in case are equal.
#[derive(Debug, Clone)]
pub struct AbsPath {
    text: String,
    /// The length of the root: `/`, `//`, `C:/` or `//server/share`.
    root: usize,
    style: Style,
}

impl AbsPath {
    /// `names` resolved beneath `root`.
    fn build<'a>(style: Style, root: &str, names: impl Iterator<Item = &'a str>) -> Self {
        let mut kept: Vec<&str> = Vec::new();
        for name in names {
            match name {
                "" | "." => {}
                ".." => {
                    kept.pop();
                }
                _ => kept.push(name),
            }
        }
        let gap = if kept.is_empty() || root.ends_with('/') {
            ""
        } else {
            "/"
        };
        Self {
            text: format!("{root}{gap}{}", kept.join("/")),
            root: root.len(),
            style,
        }
    }

    /// `text` by the rules of `style`, taken from `base` when it is not
    /// absolute; `None` when it then has no known place, or is a Windows
    /// device and not a file.
    fn read(text: &str, style: Style, base: Option<&Self>) -> Option<Self> {
        match style {
            Style::Posix => {
                if !text.starts_with('/') {
                    return Some(base?.join(text));
                }
                // Exactly two leading slashes are a root of their own.
                let two = text.starts_with("//") && !text.starts_with("///");
                Some(Self::build(
                    style,
                    if two { "//" } else { "/" },
                    text.split('/'),
                ))
            }
            Style::Windows => Self::read_windows(&style.slashed(text), base),
        }
    }

    fn read_windows(text: &str, base: Option<&Self>) -> Option<Self> {
        let style = Style::Windows;
        let text = match text.strip_prefix("//?/") {
            None => Cow::Borrowed(text),
            Some(rest) if on_drive(rest) => Cow::Borrowed(rest),
            Some(rest) => {
                let share = rest
                    .get(..4)
                    .filter(|unc| unc.eq_ignore_ascii_case("UNC/"))?;
                Cow::Owned(format!("//{}", &rest[share.len()..]))
            }
        };
        if let Some(rest) = text.strip_prefix("//") {
            let mut parts = rest.splitn(3, '/');
            let server = parts.next().filter(|s| !matches!(*s, "" | "." | "?"))?;
            let share = parts.next().filter(|s| !s.is_empty())?;
            let names = parts.next().unwrap_or("").split('/');
            return Some(Self::build(style, &format!("//{server}/{share}"), names));
        }
        let base = base.filter(|b| b.style == style);
        if let Some((letter, rest)) = drive(&text) {
            let root = format!("{letter}:/");
            if rest.starts_with('/') {
                return Some(Self::build(style, &root, rest.split('/')));
            }
            // `C:x` is under drive C's own current directory.
            return Some(base.filter(|b| b.root() == root)?.join(rest));
        }
        let base = base?;
        if text.starts_with('/') {
            return Some(Self::build(style, base.root(), text.split('/')));
        }
        Some(base.join(&text))
    }

    /// The path's text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whose rules the path follows.
    #[must_use]
    pub fn style(&self) -> Style {
        self.style
    }

    fn root(&self) -> &str {
        &self.text[..self.root]
    }

    /// The names beneath the root, outermost first.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.text[self.root..].split('/').filter(|n| !n.is_empty())
    }

    /// The last name; "" for a root.
    #[must_use]
    pub fn name(&self) -> &str {
        self.names().last().unwrap_or("")
    }

    /// The directory holding the path; `None` for a root.
    #[must_use]
    pub fn parent(&self) -> Option<Self> {
        let name = self.name();
        if name.is_empty() {
            return None;
        }
        let end = self.text.len() - name.len() - 1;
        Some(Self {
            text: self.text[..end.max(self.root)].to_owned(),
            ..*self
        })
    }

    /// `rest`, a relative path of the same style, resolved beneath this one.
    fn join(&self, rest: &str) -> Self {
        let rest = self.style.slashed(rest);
        Self::build(self.style, self.root(), self.names().chain(rest.split('/')))
    }

    /// The text two equal paths share.
    fn key(&self) -> Cow<'_, str> {
        match self.style {
            Style::Posix => Cow::Borrowed(&self.text),
            Style::Windows => Cow::Owned(self.text.to_lowercase()),
        }
    }
}

impl PartialEq for AbsPath {
    fn eq(&self, other: &Self) -> bool {
        self.style == other.style && self.key() == other.key()
    }
}

impl Eq for AbsPath {}

impl Hash for AbsPath {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl fmt::Display for AbsPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// A path on this machine. It alone converts to a [`Path`], so it alone can
/// be opened.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LocalPath(AbsPath);

impl LocalPath {
    /// `text` by this machine's rules, taken from `base` when relative.
    #[must_use]
    pub fn read(text: &str, base: Option<&Self>) -> Option<Self> {
        AbsPath::read(text, Style::HOST, base.map(|b| &b.0)).map(Self)
    }

    /// The directory holding the path; `None` for a root.
    #[must_use]
    pub fn parent(&self) -> Option<Self> {
        self.0.parent().map(Self)
    }

    /// The entry `name` of this directory, as the filesystem lists it.
    #[must_use]
    pub fn child(&self, name: &str) -> Self {
        let gap = if self.0.text.ends_with('/') { "" } else { "/" };
        Self(AbsPath {
            text: format!("{}{gap}{name}", self.0.text),
            ..self.0
        })
    }

    /// What the filesystem calls the file, however many ways lead to it;
    /// the path itself when there is no such file.
    #[must_use]
    pub fn identity(&self) -> PathBuf {
        fs::canonicalize(self).unwrap_or_else(|_| self.as_ref().to_owned())
    }

    /// The file, open for reading.
    ///
    /// # Errors
    ///
    /// When the OS cannot open it, as for each method here that returns an
    /// `io::Result`.
    pub fn open(&self) -> io::Result<File> {
        File::open(self)
    }

    /// Everything the file holds.
    ///
    /// # Errors
    ///
    /// As [`Self::open`].
    pub fn bytes(&self) -> io::Result<Vec<u8>> {
        fs::read(self)
    }

    /// What the filesystem says of the path, links followed.
    ///
    /// # Errors
    ///
    /// As [`Self::open`].
    pub fn metadata(&self) -> io::Result<Metadata> {
        fs::metadata(self)
    }

    /// The entries of the directory.
    ///
    /// # Errors
    ///
    /// As [`Self::open`].
    pub fn entries(&self) -> io::Result<ReadDir> {
        fs::read_dir(self)
    }

    /// Whether anything is at the path.
    #[must_use]
    pub fn exists(&self) -> bool {
        self.as_ref().exists()
    }

    /// Whether the path is an existing file.
    #[must_use]
    pub fn is_file(&self) -> bool {
        self.as_ref().is_file()
    }

    /// Whether the path is an existing directory.
    #[must_use]
    pub fn is_dir(&self) -> bool {
        self.as_ref().is_dir()
    }
}

impl AsRef<Path> for LocalPath {
    fn as_ref(&self) -> &Path {
        Path::new(&self.0.text)
    }
}

impl Deref for LocalPath {
    type Target = AbsPath;
    fn deref(&self) -> &AbsPath {
        &self.0
    }
}

impl fmt::Display for LocalPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A path an agent recorded, on whatever machine it ran. It is not a
/// [`Path`]; [`Self::local`] is the way to one that can be opened.
///
/// ```compile_fail,E0277
/// let recorded = tx::paths::RecordedPath::read("/etc/hosts", None).unwrap();
/// std::fs::read(recorded);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RecordedPath(AbsPath);

impl RecordedPath {
    /// `text` as an agent working in `base` means it; `None` when its place
    /// cannot be known.
    ///
    /// Its form and `base` say whose rules it follows, never this machine. A
    /// drive is always Windows. Two leading backslashes are, unless `base`
    /// is POSIX. Anything else follows `base`. Under a Windows `base` the
    /// Git Bash and Cygwin spellings `/c/x` and `/cygdrive/c/x` are `C:/x`.
    #[must_use]
    pub fn read(text: &str, base: Option<&Self>) -> Option<Self> {
        let under = base.map(|b| b.0.style);
        let windows = on_drive(text)
            || under == Some(Style::Windows)
            || (under.is_none() && (text.starts_with(r"\\") || text.starts_with("//?/")));
        if !windows {
            return AbsPath::read(text, Style::Posix, base.map(|b| &b.0)).map(Self);
        }
        let mounted = (under == Some(Style::Windows))
            .then(|| drive_mount(text))
            .flatten();
        let text = mounted.as_deref().unwrap_or(text);
        AbsPath::read(text, Style::Windows, base.map(|b| &b.0)).map(Self)
    }

    /// [`Self::read`] for a word of a POSIX shell's command. Under a Windows
    /// `base`, such a shell finds `/tmp/x` through its own mounts, so it is
    /// kept as it is and not put on the drive.
    #[must_use]
    pub fn read_in_shell(text: &str, base: Option<&Self>) -> Option<Self> {
        let windows = base.is_some_and(|b| b.0.style == Style::Windows);
        let mounted = text.starts_with('/') && !text.starts_with("//");
        if windows && mounted && drive_mount(text).is_none() {
            return AbsPath::read(text, Style::Posix, None).map(Self);
        }
        // The shell took the backslash out of an unquoted `C:\x`.
        if windows && drive(text).is_some() && !on_drive(text) {
            return None;
        }
        Self::read(text, base)
    }

    /// The path a `file:` URI names.
    ///
    /// A Windows path is `file:///C:/x`, or for a share `file://server/share`
    /// or `file:////server/share`. Antigravity writes some URIs without
    /// escaping, so a `%` that starts no escape is itself, and `#` and `?`
    /// are part of the path.
    #[must_use]
    pub fn from_uri(uri: &str) -> Option<Self> {
        let path = percent_decode_str(uri.strip_prefix("file://")?);
        let path = path.decode_utf8().ok()?;
        let path = match path.strip_prefix("localhost/") {
            Some(rest) => Cow::Owned(format!("/{rest}")),
            None => path,
        };
        let read = |text: &str, style| AbsPath::read(text, style, None).map(Self);
        if let Some(rest) = path.strip_prefix('/') {
            return if on_drive(rest) || rest.starts_with('/') {
                read(rest, Style::Windows).or_else(|| read(&path, Style::Posix))
            } else {
                read(&path, Style::Posix)
            };
        }
        if on_drive(&path) {
            return read(&path, Style::Windows);
        }
        read(&format!("//{path}"), Style::Windows)
    }

    /// The path as one to look at on this machine, when that is safe.
    ///
    /// On Windows only a file on a drive is: a transcript holds whatever an
    /// agent came across, and looking at `\\server\share` sends the user's
    /// credentials to `server`.
    #[must_use]
    pub fn local(&self) -> Option<LocalPath> {
        let safe = self.0.style == Style::HOST
            && (self.0.style == Style::Posix
                || (on_drive(&self.0.text) && !self.names().any(is_device)));
        safe.then(|| LocalPath(self.0.clone()))
    }
}

impl Deref for RecordedPath {
    type Target = AbsPath;
    fn deref(&self) -> &AbsPath {
        &self.0
    }
}

impl From<LocalPath> for RecordedPath {
    fn from(path: LocalPath) -> Self {
        Self(path.0)
    }
}

impl fmt::Display for RecordedPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// `/c/x` or `/cygdrive/c/x` as `c:/x`; `None` for any other path.
fn drive_mount(text: &str) -> Option<String> {
    let rest = text.strip_prefix("/cygdrive").unwrap_or(text);
    let rest = rest.strip_prefix('/')?;
    let (letter, under) = rest.split_once('/').unwrap_or((rest, ""));
    let one = letter.len() == 1 && letter.as_bytes()[0].is_ascii_alphabetic();
    one.then(|| format!("{letter}:/{under}"))
}

/// Whether Windows takes a file of this name for a device: `nul`, `con`,
/// `com1` and the like, in any case and with any extension.
#[must_use]
pub fn is_device(name: &str) -> bool {
    let stem = name.split(['.', ':']).next().unwrap_or(name).trim_end();
    let lower = stem.to_ascii_lowercase();
    matches!(lower.as_str(), "con" | "prn" | "aux" | "nul")
        || (lower.len() == 4
            && (lower.starts_with("com") || lower.starts_with("lpt"))
            && lower.as_bytes()[3].is_ascii_digit())
}

/// The last name in a path as some machine wrote it, "" when it ends in a
/// separator. `\` separates in one this machine's rules or its own form make
/// a Windows path.
#[must_use]
pub fn file_name(path: &str) -> &str {
    let windows = Style::HOST == Style::Windows || on_drive(path) || path.starts_with(r"\\");
    let separators: &[char] = if windows { &['/', '\\'] } else { &['/'] };
    path.rsplit(separators).next().unwrap_or("")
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

/// The variable that names the user's home directory.
const HOME: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

/// `path` with a leading `~` expanded: `~` from [`HOME`], else the password
/// database; `~user` from the password database. Unknown users leave `path` as is.
pub(crate) fn expand_user(path: &str, env: &impl Env) -> String {
    if !path.starts_with('~') {
        return path.to_owned();
    }
    let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    let i = path[1..].find(separators).map_or(path.len(), |k| k + 1);
    let home = if i == 1 {
        env.var(HOME).or_else(|| env.passwd_home(None))
    } else {
        env.passwd_home(Some(&path[1..i]))
    };
    let Some(home) = home else {
        return path.to_owned();
    };
    let out = format!("{}{}", home.trim_end_matches(separators), &path[i..]);
    if out.is_empty() { "/".to_owned() } else { out }
}

fn cwd(env: &impl Env) -> Result<LocalPath> {
    let read = env.cwd().and_then(|dir| {
        LocalPath::read(&dir, None).ok_or_else(|| io::ErrorKind::InvalidFilename.into())
    });
    read.map_err(|source| Error::Io {
        path: PathBuf::from("."),
        source,
    })
}

/// `arg` with Git Bash's `/c/x` as `c:/x` on a Windows `host`. Git Bash
/// itself rewrites such an argument, but not one that holds a wildcard.
fn unmounted(arg: &str, host: Style) -> Cow<'_, str> {
    let drive = (host == Style::Windows).then(|| drive_mount(arg)).flatten();
    drive.map_or(Cow::Borrowed(arg), Cow::Owned)
}

/// A file or directory named on the command line, ready to open.
///
/// `~` is expanded and a relative path made absolute against the working
/// directory. Unicode form is left alone: a normalization-sensitive
/// filesystem may hold a name only in the form `arg` spells it.
///
/// # Errors
///
/// When `arg` is relative and the working directory cannot be read, or it
/// names a Windows device or a place on another drive's current directory.
pub fn arg_path(arg: &str, env: &impl Env) -> Result<LocalPath> {
    let p = expand_user(&unmounted(arg, Style::HOST), env);
    if let Some(path) = LocalPath::read(&p, None) {
        return Ok(path);
    }
    LocalPath::read(&p, Some(&cwd(env)?)).ok_or_else(|| {
        Error::usage(format!(
            "{arg}: not a path to a file; give one like C:\\dir"
        ))
    })
}

/// The canonical form of an absolute `path`, never failing: symlinks
/// resolved where they exist, missing components kept as given, and a
/// symlink loop left unresolved.
#[cfg(unix)]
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
        let is_link = fs::symlink_metadata(&newpath).is_ok_and(|m| m.file_type().is_symlink());
        if !is_link {
            out = newpath;
            continue;
        }
        if let Some(cached) = seen.get(&newpath) {
            // A link seen but not yet resolved is a loop: keep it unresolved.
            out = cached.clone().unwrap_or(newpath);
            continue;
        }
        let Some(target) = fs::read_link(&newpath)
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

/// `path` with its existing part as `stored` gives it and the rest as it is;
/// unchanged when no part of it exists.
#[cfg(any(test, target_vendor = "apple", windows))]
fn with_stored(
    path: &LocalPath,
    stored: impl Fn(&LocalPath) -> io::Result<LocalPath>,
) -> LocalPath {
    let mut head = path.clone();
    let mut missing: Vec<String> = Vec::new();
    while !head.as_ref().exists() {
        let Some(parent) = head.parent() else {
            return path.clone();
        };
        missing.push(head.name().to_owned());
        head = parent;
    }
    stored(&head).map_or_else(
        |_| path.clone(),
        |found| missing.iter().rev().fold(found, |dir, n| dir.child(n)),
    )
}

/// A [`LocalPath`] the OS gave.
#[cfg(any(target_vendor = "apple", windows))]
fn local(path: PathBuf) -> io::Result<LocalPath> {
    LocalPath::read(&path_string(path)?, None).ok_or_else(|| io::ErrorKind::InvalidFilename.into())
}

/// `path` with symlinks resolved and each existing component in the case the
/// filesystem stores, as `getcwd` reports it. On macOS a case-insensitive
/// volume accepts any case, but Claude Code records the stored one.
#[cfg(target_vendor = "apple")]
fn resolved(path: &LocalPath) -> LocalPath {
    use nix::fcntl::{FcntlArg, fcntl};
    let real = LocalPath::read(&realpath(path.as_str()), None);
    with_stored(real.as_ref().unwrap_or(path), |dir| {
        let file = File::open(dir)?;
        let mut out = PathBuf::new();
        fcntl(&file, FcntlArg::F_GETPATH(&mut out))?;
        local(out)
    })
}

/// `path` with symlinks resolved.
#[cfg(all(unix, not(target_vendor = "apple")))]
fn resolved(path: &LocalPath) -> LocalPath {
    LocalPath::read(&realpath(path.as_str()), None).unwrap_or_else(|| path.clone())
}

/// `path` with symlinks, mapped drives and short names resolved and each
/// existing component in the case the filesystem stores.
#[cfg(windows)]
fn resolved(path: &LocalPath) -> LocalPath {
    with_stored(path, |dir| local(fs::canonicalize(dir)?))
}

/// A directory named on the command line in the form Claude Code records a
/// working directory: absolute, symlinks resolved, stored case, NFC. A
/// directory that no longer exists keeps the case `arg` gives it.
///
/// # Errors
///
/// As [`arg_path`].
pub fn canonical_path(arg: &str, env: &impl Env) -> Result<RecordedPath> {
    Ok(in_nfc(resolved(&arg_path(arg, env)?)))
}

fn in_nfc(path: LocalPath) -> RecordedPath {
    let AbsPath { text, root, style } = path.0;
    RecordedPath(AbsPath {
        root: nfc(&text[..root]).len(),
        text: nfc(&text),
        style,
    })
}

/// Every form an agent started in the directory `arg` may have recorded:
/// [`canonical_path`], and on Windows also the one typed. Resolving a
/// directory on a mapped or `subst` drive leaves that drive, and the agent
/// may have recorded either.
///
/// # Errors
///
/// As [`arg_path`].
pub fn recorded_forms(arg: &str, env: &impl Env) -> Result<Vec<RecordedPath>> {
    let typed = arg_path(arg, env)?;
    let mut forms = vec![in_nfc(resolved(&typed))];
    if cfg!(windows) {
        forms.push(in_nfc(typed));
        forms.dedup();
    }
    Ok(forms)
}

/// Whether `\` separates in `glob` and escapes nothing: on Windows, and in a
/// glob that starts on a drive.
fn glob_style(glob: &str, host: Style) -> Style {
    if on_drive(glob) { Style::Windows } else { host }
}

/// A path glob from the command line, made absolute the way [`arg_path`]
/// makes a path absolute, since globs are matched against absolute paths: a
/// leading `~` is expanded, and one starting `./` or `../` is taken from the
/// working directory. A trailing `/` is kept.
///
/// On Windows, and in a glob that starts on a drive, `\` is a separator and
/// comes back as `/`; one starting with a single separator is taken from the
/// working directory's drive.
///
/// # Errors
///
/// When `glob` is relative to the working directory and that cannot be read,
/// or on Windows names a place on another drive's current directory.
pub fn arg_glob(glob: &str, env: &impl Env) -> Result<String> {
    let glob = &*unmounted(glob, Style::HOST);
    let style = glob_style(glob, Style::HOST);
    if style == Style::Windows && drive(glob).is_some() && !on_drive(glob) {
        return Err(Error::usage(format!(
            "{glob}: not a whole path; start it like C:\\dir"
        )));
    }
    let glob = style.slashed(glob);
    if glob == "~" || glob.starts_with("~/") {
        return Ok(slashed(&expand_user("~", env)).into_owned() + &glob[1..]);
    }
    let here = glob == "." || glob == ".." || glob.starts_with("./") || glob.starts_with("../");
    let rooted = style == Style::Windows && glob.starts_with('/') && !glob.starts_with("//");
    if here || rooted {
        let base = cwd(env)?;
        return Ok(absolute_glob(&glob, style, &base));
    }
    Ok(match glob.strip_prefix("//?/") {
        Some(rest) if style == Style::Windows => rest.to_owned(),
        _ => glob.into_owned(),
    })
}

/// `glob`, relative or rooted, as it stands in `base`. A trailing `/` is kept.
fn absolute_glob(glob: &str, style: Style, base: &AbsPath) -> String {
    let absolute = AbsPath::read(glob, style, Some(base));
    let mut out = absolute.map_or_else(|| glob.to_owned(), |p| p.text);
    if glob.ends_with('/') && !out.ends_with('/') {
        out.push('/');
    }
    out
}

/// The home directory as Node's `os.homedir()` finds it: [`HOME`] whenever
/// it is set, else the password database, else the process's own `~`.
pub(crate) fn home(env: &impl Env) -> String {
    let home = env
        .var(HOME)
        .or_else(|| env.passwd_home(None))
        .unwrap_or_else(|| expand_user("~", &ProcessEnv));
    slashed(&home).into_owned()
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
            Self {
                vars: env(vars),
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

    /// An environment of `vars`; `HOME` stands for this system's [`HOME`].
    pub(crate) fn env(vars: &[(&str, &str)]) -> HashMap<String, String> {
        vars.iter()
            .map(|&(k, v)| (if k == "HOME" { HOME } else { k }.to_owned(), v.to_owned()))
            .collect()
    }

    pub(crate) fn s(path: &Path) -> String {
        slashed(path.to_str().unwrap()).into_owned()
    }

    /// The absolute `text` on this machine; on Windows `/x` is `C:/x`.
    pub(crate) fn at(text: impl AsRef<Path>) -> LocalPath {
        let drive = LocalPath(AbsPath::build(Style::HOST, root(), std::iter::empty()));
        LocalPath::read(text.as_ref().to_str().unwrap(), Some(&drive)).unwrap()
    }

    /// The root [`at`] puts a path under.
    pub(crate) fn root() -> &'static str {
        if cfg!(windows) { "C:/" } else { "/" }
    }

    /// The absolute `text` as an agent recorded it.
    pub(crate) fn rec(text: &str) -> RecordedPath {
        RecordedPath::read(text, None).unwrap()
    }

    fn windows(text: &str, base: Option<&str>) -> Option<String> {
        let base = base.map(|b| AbsPath::read(b, Style::Windows, None).unwrap());
        AbsPath::read(text, Style::Windows, base.as_ref()).map(|p| p.text)
    }

    // --- AbsPath ---

    #[rstest]
    #[case::drive(r"C:\work\app", "C:/work/app")]
    #[case::drive_is_uppercased("c:/work", "C:/work")]
    #[case::drives_differ(r"D:\work\app", "D:/work/app")]
    #[case::drive_root(r"C:\", "C:/")]
    #[case::stops_at_the_drive(r"C:\a\..\..\b", "C:/b")]
    #[case::mixed_and_repeated(r"C:\a//b\.\c\", "C:/a/b/c")]
    #[case::share(r"\\srv\share\x", "//srv/share/x")]
    #[case::share_root(r"\\srv\share\", "//srv/share")]
    #[case::stops_at_the_share(r"\\srv\share\..\..\x", "//srv/share/x")]
    #[case::verbatim(r"\\?\C:\x", "C:/x")]
    #[case::verbatim_share(r"\\?\UNC\srv\share\x", "//srv/share/x")]
    #[case::verbatim_share_any_case(r"\\?\unc\srv\share", "//srv/share")]
    fn windows_absolute(#[case] text: &str, #[case] want: &str) {
        assert_eq!(windows(text, None).as_deref(), Some(want));
    }

    #[rstest]
    #[case::device(r"\\.\COM1")]
    #[case::volume(r"\\?\Volume{26a21bda}\x")]
    #[case::server_alone(r"\\srv")]
    #[case::no_server(r"\\\x")]
    #[case::relative("x")]
    #[case::rooted(r"\x")]
    #[case::drive_relative("C:x")]
    fn windows_not_absolute(#[case] text: &str) {
        assert_eq!(windows(text, None), None);
    }

    #[rstest]
    #[case::relative(r"src\a.rs", r"C:\w", Some("C:/w/src/a.rs"))]
    #[case::parent("../x", r"C:\w\v", Some("C:/w/x"))]
    #[case::rooted_keeps_the_drive(r"\x", r"D:\w", Some("D:/x"))]
    #[case::rooted_keeps_the_share(r"\x", r"\\s\h\w", Some("//s/h/x"))]
    #[case::same_drive("c:x", r"C:\w", Some("C:/w/x"))]
    #[case::other_drive("D:x", r"C:\w", None)]
    #[case::empty("", r"C:\w", Some("C:/w"))]
    fn windows_relative(#[case] text: &str, #[case] base: &str, #[case] want: Option<&str>) {
        assert_eq!(windows(text, Some(base)).as_deref(), want);
    }

    #[rstest]
    #[case("//a//b/", "//a/b")]
    #[case("///a", "/a")]
    #[case("/..", "/")]
    #[case("//..", "//")]
    #[case("/a/./b/../c", "/a/c")]
    #[case::backslash_is_a_character(r"/a\b", r"/a\b")]
    fn posix_absolute(#[case] text: &str, #[case] want: &str) {
        let path = AbsPath::read(text, Style::Posix, None).unwrap();
        assert_eq!(path.as_str(), want);
        assert_eq!(normpath(text), want);
    }

    #[rstest]
    #[case("/a/b", Some("/a"), "b")]
    #[case("/a", Some("/"), "a")]
    #[case("/", None, "")]
    #[case(r"C:\a", Some("C:/"), "a")]
    #[case(r"C:\", None, "")]
    #[case(r"\\s\h\a", Some("//s/h"), "a")]
    #[case(r"\\s\h", None, "")]
    fn parent_and_name(#[case] text: &str, #[case] parent: Option<&str>, #[case] name: &str) {
        let path = rec(text);
        assert_eq!(path.parent().map(|p| p.text).as_deref(), parent);
        assert_eq!(path.name(), name);
    }

    #[test]
    fn only_windows_paths_ignore_case() {
        assert_eq!(rec(r"C:\Work\App"), rec("c:/work/app"));
        assert_ne!(rec("/Work"), rec("/work"));
        let one: std::collections::HashSet<_> =
            [rec(r"C:\Work"), rec(r"c:\work")].into_iter().collect();
        assert_eq!(one.len(), 1);
    }

    // --- RecordedPath ---

    #[rstest]
    #[case::drive_under_posix(r"C:\x", Some("/w"), Some("C:/x"))]
    #[case::backslashes_under_posix(r"\\a\b", Some("/w"), Some(r"/w/\\a\b"))]
    #[case::share_alone(r"\\a\b\c", None, Some("//a/b/c"))]
    #[case::posix_under_windows_is_rooted("/tmp/x", Some(r"D:\w"), Some("D:/tmp/x"))]
    #[case::git_bash("/c/x", Some(r"D:\w"), Some("C:/x"))]
    #[case::git_bash_drive("/c", Some(r"D:\w"), Some("C:/"))]
    #[case::cygwin("/cygdrive/e/x", Some(r"D:\w"), Some("E:/x"))]
    #[case::one_letter_under_posix("/c/x", Some("/w"), Some("/c/x"))]
    #[case::one_letter_alone("/c/x", None, Some("/c/x"))]
    #[case::relative_alone("x", None, None)]
    fn recorded(#[case] text: &str, #[case] base: Option<&str>, #[case] want: Option<&str>) {
        let base = base.map(rec);
        let got = RecordedPath::read(text, base.as_ref());
        assert_eq!(got.as_ref().map(|p| p.as_str()), want);
    }

    #[rstest]
    #[case::own_mounts("/tmp/x", Some("/tmp/x"))]
    #[case::drive_mount("/c/x", Some("C:/x"))]
    #[case::relative("a/b", Some("D:/w/a/b"))]
    #[case::drive("C:/x", Some("C:/x"))]
    #[case::backslash_lost("C:workx", None)]
    fn recorded_in_a_posix_shell_on_windows(#[case] text: &str, #[case] want: Option<&str>) {
        let got = RecordedPath::read_in_shell(text, Some(&rec(r"D:\w")));
        assert_eq!(got.as_ref().map(|p| p.as_str()), want);
    }

    #[rstest]
    #[case("file:///srv/my%20app", Some("/srv/my app"))]
    #[case("file://localhost/srv", Some("/srv"))]
    #[case("file:///C:/work", Some("C:/work"))]
    #[case("file:///c%3A/work", Some("C:/work"))]
    #[case::unescaped_backslashes(r"file:///C:\work", Some("C:/work"))]
    #[case("file://C:/work", Some("C:/work"))]
    #[case("file://srv/share/x", Some("//srv/share/x"))]
    #[case("file:////srv/share/x", Some("//srv/share/x"))]
    #[case("file://wsl%24/Ubuntu/home", Some("//wsl$/Ubuntu/home"))]
    #[case::stray_percent("file:///srv/100%/a%zz", Some("/srv/100%/a%zz"))]
    #[case::unescaped_delimiters("file:///srv/c#/a?b", Some("/srv/c#/a?b"))]
    #[case::server_case_kept("file://My_Srv/share", Some("//My_Srv/share"))]
    #[case::not_utf8("file:///srv/%ff", None)]
    #[case::another_scheme("https://srv/share", None)]
    fn uris(#[case] uri: &str, #[case] want: Option<&str>) {
        let got = RecordedPath::from_uri(uri);
        assert_eq!(got.as_ref().map(|p| p.as_str()), want);
    }

    #[rstest]
    #[case("/srv/x", !cfg!(windows))]
    #[case(r"C:\x\a.txt", cfg!(windows))]
    #[case::network(r"\\srv\share\a.txt", false)]
    #[case::device(r"C:\x\nul.txt", false)]
    fn only_a_safe_path_is_looked_at(#[case] text: &str, #[case] want: bool) {
        assert_eq!(rec(text).local().is_some(), want);
    }

    #[rstest]
    #[case("/a/b.txt", "b.txt")]
    #[case("b.txt", "b.txt")]
    #[case("/a/", "")]
    #[case(r"C:\a\b.txt", "b.txt")]
    #[case(r"\\s\h\b.txt", "b.txt")]
    fn file_names(#[case] path: &str, #[case] want: &str) {
        assert_eq!(file_name(path), want);
    }

    // --- command line ---

    #[test]
    fn arg_path_expands_and_absolutizes() {
        let r = root();
        let e = FakeEnv::new(&[("HOME", &format!("{r}home/user"))], &format!("{r}t/w"));
        let got = |arg: &str| arg_path(arg, &e).unwrap().to_string();
        assert_eq!(got("~/x"), format!("{r}home/user/x"));
        if cfg!(windows) {
            assert_eq!(got(r"~\x"), "C:/home/user/x");
            assert_eq!(got("/d/x"), "D:/x");
        }
        assert_eq!(got("sub/t.jsonl"), format!("{r}t/w/sub/t.jsonl"));
        assert_eq!(got("/abs/../abs/t.jsonl"), format!("{r}abs/t.jsonl"));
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
        let r = root();
        let e = FakeEnv::new(&[], &format!("{r}t/w/sub"));
        let got = |glob: &str| arg_glob(glob, &e).unwrap();
        assert_eq!(got("./src/**"), format!("{r}t/w/sub/src/**"));
        assert_eq!(got("../src/"), format!("{r}t/w/src/"));
        assert_eq!(got("."), format!("{r}t/w/sub"));
    }

    #[test]
    fn backslash_separates_in_a_glob_on_a_drive() {
        let e = FakeEnv::new(&[], "/t");
        assert_eq!(arg_glob(r"C:\work\*", &e).unwrap(), "C:/work/*");
        let escaped = if cfg!(windows) { "a/*" } else { r"a\*" };
        assert_eq!(arg_glob(r"a\*", &e).unwrap(), escaped);
        assert_eq!(arg_glob("C:a*", &e).is_err(), cfg!(windows));
    }

    #[rstest]
    #[case("/c/work/*", Style::Windows, "c:/work/*")]
    #[case("/work/*", Style::Windows, "/work/*")]
    #[case::rooted(r"\c\work", Style::Windows, r"\c\work")]
    #[case::a_directory_elsewhere("/c/work/*", Style::Posix, "/c/work/*")]
    fn git_bash_spelling(#[case] arg: &str, #[case] host: Style, #[case] want: &str) {
        assert_eq!(unmounted(arg, host), want);
    }

    #[rstest]
    #[case("/x/*", "D:/x/*")]
    #[case("./x/", "D:/w/x/")]
    #[case("/", "D:/")]
    fn windows_globs_stand_on_the_current_drive(#[case] glob: &str, #[case] want: &str) {
        let base = AbsPath::read(r"D:\w", Style::Windows, None).unwrap();
        assert_eq!(absolute_glob(glob, Style::Windows, &base), want);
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
        assert!(got.as_str().ends_with("/MixedCase/new"), "{got}");
    }

    #[cfg(unix)]
    #[test]
    fn canonical_path_resolves_symlinks_and_keeps_missing_parts() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, tmp.path().join("link")).unwrap();
        std::os::unix::fs::symlink("loop", tmp.path().join("loop")).unwrap();
        let base = canonical_path(&s(&real), &ProcessEnv).unwrap();
        let link = format!("{}/link/new/x", s(tmp.path()));
        let got = canonical_path(&link, &ProcessEnv).unwrap();
        assert_eq!(got.as_str(), format!("{base}/new/x"));
        let looped = canonical_path(&format!("{}/loop", s(tmp.path())), &ProcessEnv).unwrap();
        assert!(looped.as_str().ends_with("/loop"), "{looped}");
    }

    #[test]
    fn a_path_not_found_stays_as_given() {
        let tmp = tempfile::tempdir().unwrap();
        let p = at(s(tmp.path()));
        // The directory cannot be opened, or the lookup itself fails.
        let denied = with_stored(&p, |_| Err(io::Error::other("denied")));
        assert_eq!(denied.as_str(), p.as_str());
        let deeper = p.child("new").child("deeper");
        let found = with_stored(&deeper, |_| Ok(at("/found")));
        assert_eq!(found.as_str(), format!("{}found/new/deeper", root()));
        let resolved_deeper = format!("{}/new/deeper", resolved(&p));
        assert_eq!(resolved(&deeper).as_str(), resolved_deeper);
    }

    #[cfg(all(unix, not(target_vendor = "apple")))]
    #[test]
    fn case_is_kept_without_f_getpath() {
        assert_eq!(resolved(&at("/TMP")).as_str(), "/TMP");
    }

    #[test]
    fn home_falls_back_without_a_password_entry() {
        let mut e = FakeEnv::new(&[], "/");
        e.passwd = false;
        assert_eq!(home(&e), slashed(&expand_user("~", &ProcessEnv)));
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

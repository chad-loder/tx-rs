//! Path globs: one tokenizer, two translations.
//!
//! The syntax is the common one: `*` within a component, `**` across them,
//! `?`, `[...]` with ranges and `!`/`^` negation, `{a,b}`, and `\` escapes. A
//! glob with no `/` matches any one path component; one with a `/` that does
//! not start with one matches at any depth; a match on a directory covers
//! everything beneath it, and a trailing `/` matches only beneath. An empty
//! glob matches nothing.
//!
//! A [`PathGlob`] matches absolute paths, a Windows one without regard to
//! case. Its separator is `/`; [`paths::arg_glob`] turns the `\` of a Windows
//! glob into one. [`folder_regex`] matches Claude
//! Code project folder names: it pushes the glob through the same mapping
//! Claude Code applies to a directory (an ASCII letter or digit stays, any
//! other character becomes `-`, one outside the BMP `--`), so a folder it
//! rejects cannot hold a session started where the path regex would match. It
//! is sound but loose: `-` stands for `/` and every other non-alphanumeric at
//! once.
//!
//! Both regexes are anchored at the start, so `is_match` matches from the
//! first character.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::sync::OnceLock;

use regex::{Regex, RegexBuilder};
use unicode_normalization::{UnicodeNormalization, is_nfc};

use crate::error::{Error, Result};
use crate::paths::{self, AbsPath, Env, Style, on_drive};

/// One character of a folder name, any number of times.
const NAME_CHARS: &str = "[A-Za-z0-9-]*";
/// What one path character can become in a folder name.
const ONE_CHAR: &str = "(?:[A-Za-z0-9-]|--)";
/// What one NFC character can become in a folder name made on Windows, where
/// Claude Code does not compose the directory's text first: a letter and its
/// accents are one character here and several there.
const DECOMPOSED: &str = "[A-Za-z0-9-]{1,8}";
// The end also matches before a final newline.
const END: &str = r"\n?\z";
const BMP_MAX: u32 = 0xFFFF;
const META: &[char] = &['*', '?', '[', '{', '\\'];

/// One piece of a glob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    /// One literal character.
    Lit(char),
    /// `*`: any run of characters within one component.
    Star,
    /// `**`: any run of characters, `/` included.
    DStar,
    /// `**/`: zero or more whole components.
    DStarSlash,
    /// `?`: one character other than `/`.
    Any,
    /// `[...]`: the class body in regex syntax, negation already `^`
    /// and each backslash doubled.
    Class(String),
    /// `{a,b}`: alternatives, each a token list.
    Brace(Vec<Vec<Token>>),
}

/// A parsed class body: inclusive ranges, a single character being a range
/// of one.
struct CharClass {
    negated: bool,
    ranges: Vec<(char, char)>,
}

impl CharClass {
    /// `body` read as the regex class `[body]`, or `None` where that class
    /// is invalid. Every backslash in `body` is doubled, so `\\` is the only
    /// escape.
    fn parse(body: &str) -> Option<Self> {
        let chars: Vec<char> = body.chars().chain(Some(']')).collect();
        let negated = chars[0] == '^';
        let mut k = usize::from(negated);
        let mut ranges = Vec::new();
        let next = |k: &mut usize| {
            let c = *chars.get(*k)?;
            *k += if c == '\\' { 2 } else { 1 };
            Some(c)
        };
        loop {
            let lo = next(&mut k)?;
            if lo == ']' && !ranges.is_empty() {
                break;
            }
            if chars.get(k) != Some(&'-') {
                ranges.push((lo, lo));
                continue;
            }
            k += 1;
            let hi = next(&mut k)?;
            if hi == ']' {
                ranges.extend([(lo, lo), ('-', '-')]);
                break;
            }
            if hi < lo {
                return None;
            }
            ranges.push((lo, hi));
        }
        // The class closes only on the `]` appended above.
        (k == chars.len()).then_some(Self { negated, ranges })
    }

    fn contains(&self, c: char) -> bool {
        self.negated != self.ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&c))
    }

    fn to_regex(&self) -> String {
        let mut out = String::from(if self.negated { "[^" } else { "[" });
        for &(lo, hi) in &self.ranges {
            push_class_char(&mut out, lo);
            if hi != lo {
                out.push('-');
                push_class_char(&mut out, hi);
            }
        }
        out.push(']');
        out
    }
}

fn push_class_char(out: &mut String, c: char) {
    if c.is_ascii_alphanumeric() || !c.is_ascii() {
        out.push(c);
    } else {
        let _ = write!(out, "\\x{{{:x}}}", u32::from(c));
    }
}

/// The comma-separated alternatives of the brace group opening at `i`,
/// nested groups and escapes kept whole, and the index past its `}`.
fn brace_parts(glob: &[char], i: usize) -> Option<(Vec<String>, usize)> {
    let (mut depth, mut start, mut parts, mut j) = (0, i + 1, Vec::new(), i);
    while j < glob.len() {
        match glob[j] {
            '\\' => {
                j += 2;
                continue;
            }
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    parts.push(glob[start..j].iter().collect());
                    return Some((parts, j + 1));
                }
            }
            ',' if depth == 1 => {
                parts.push(glob[start..j].iter().collect());
                start = j + 1;
            }
            _ => {}
        }
        j += 1;
    }
    None
}

/// `glob` as tokens. An unbalanced `[` or `{`, a `[` opening an invalid
/// class, and a trailing `\` are literal characters.
#[must_use]
pub fn tokenize(glob: &str) -> Vec<Token> {
    let g: Vec<char> = glob.chars().collect();
    let at = |i: usize, s: &str| s.chars().enumerate().all(|(k, c)| g.get(i + k) == Some(&c));
    let mut out = Vec::new();
    let mut i = 0;
    while i < g.len() {
        let c = g[i];
        if at(i, "**/") {
            out.push(Token::DStarSlash);
            i += 3;
        } else if at(i, "**") {
            out.push(Token::DStar);
            i += 2;
        } else if c == '*' {
            out.push(Token::Star);
            i += 1;
        } else if c == '?' {
            out.push(Token::Any);
            i += 1;
        } else if c == '[' {
            // A `]` right after `[` (or `[!`) is a member, not the close.
            let close = g
                .get(i + 2..)
                .and_then(|rest| rest.iter().position(|&c| c == ']'));
            let Some(j) = close.map(|k| k + i + 2) else {
                out.push(Token::Lit(c));
                i += 1;
                continue;
            };
            let mut body: String = g[i + 1..j].iter().collect();
            if let Some(rest) = body.strip_prefix('!') {
                body = format!("^{rest}");
            }
            let body = body.replace('\\', "\\\\");
            if CharClass::parse(&body).is_none() {
                // A reversed range such as `[z-a]`: the `[` is literal.
                out.push(Token::Lit(c));
                i += 1;
                continue;
            }
            out.push(Token::Class(body));
            i = j + 1;
        } else if c == '{' {
            let Some((alts, next)) = brace_parts(&g, i) else {
                out.push(Token::Lit(c));
                i += 1;
                continue;
            };
            out.push(Token::Brace(alts.iter().map(|a| tokenize(a)).collect()));
            i = next;
        } else if c == '\\' && i + 1 < g.len() {
            out.push(Token::Lit(g[i + 1]));
            i += 2;
        } else {
            out.push(Token::Lit(c));
            i += 1;
        }
    }
    out
}

/// The class a [`Token::Class`] body stands for. Bodies come from
/// [`tokenize`], which keeps only valid ones; any other matches nothing.
fn class_of(body: &str) -> CharClass {
    CharClass::parse(body).unwrap_or(CharClass {
        negated: false,
        ranges: Vec::new(),
    })
}

fn escape_char(c: char) -> String {
    regex::escape(c.encode_utf8(&mut [0; 4]))
}

fn path_body(tokens: &[Token]) -> String {
    let mut out = String::new();
    for t in tokens {
        match t {
            Token::Lit(ch) => out.push_str(&escape_char(*ch)),
            Token::Star => out.push_str("[^/]*"),
            Token::DStar => out.push_str(".*"),
            Token::DStarSlash => out.push_str("(?:.*/)?"),
            Token::Any => out.push_str("[^/]"),
            Token::Class(body) => out.push_str(&class_of(body).to_regex()),
            Token::Brace(alts) => {
                let alts: Vec<String> = alts.iter().map(|a| path_body(a)).collect();
                let _ = write!(out, "(?:{})", alts.join("|"));
            }
        }
    }
    out
}

#[derive(Clone, Copy)]
enum Head {
    Root,
    Start,
    Any,
}

/// (head, body glob, whether only paths beneath match) for the shared
/// anchoring and directory rules.
fn frame(glob: &str) -> (Head, &str, bool) {
    let beneath = glob.ends_with('/');
    let rooted = glob.starts_with('/') || on_drive(glob);
    let glob = glob.trim_end_matches('/');
    let head = if rooted && !glob.is_empty() {
        Head::Root
    } else if glob.starts_with("**") {
        Head::Start
    } else {
        Head::Any
    };
    (head, glob, beneath)
}

fn compile(glob: &str, pattern: &str) -> Result<Regex> {
    Regex::new(pattern).map_err(|e| Error::usage(format!("glob too complex: {glob}: {e}")))
}

fn nothing() -> Result<Regex> {
    compile("", r"[^\s\S]")
}

/// A regex over absolute NFC paths that `glob` selects.
///
/// # Errors
///
/// When the translated regex exceeds the `regex` crate's size limit.
pub fn path_regex(glob: &str) -> Result<Regex> {
    let glob: String = glob.nfc().collect();
    if glob.is_empty() {
        return nothing();
    }
    let (head, body, beneath) = frame(&glob);
    let pre = match head {
        Head::Root | Head::Start => "^",
        Head::Any => "^(?:.*/)?",
    };
    let post = if beneath { "/.*" } else { "(?:/.*)?" };
    compile(
        &glob,
        &format!("{pre}{}{post}{END}", path_body(&tokenize(body))),
    )
}

/// Path globs compiled once and tested against typed paths.
#[derive(Debug)]
pub struct PathGlob {
    exact: Regex,
    /// `exact` without regard to case, for Windows paths.
    folded: OnceLock<Regex>,
}

impl PathGlob {
    /// `glob`, with `/` as its separator, over absolute paths.
    ///
    /// # Errors
    ///
    /// As [`path_regex`].
    pub fn new(glob: &str) -> Result<Self> {
        Ok(Self {
            exact: path_regex(glob)?,
            folded: OnceLock::new(),
        })
    }

    /// Whether the glob selects `path`, compared in NFC.
    #[must_use]
    pub fn is_match(&self, path: &AbsPath) -> bool {
        let text: Cow<'_, str> = if is_nfc(path.as_str()) {
            Cow::Borrowed(path.as_str())
        } else {
            Cow::Owned(paths::nfc(path.as_str()))
        };
        match path.style() {
            Style::Posix => self.exact.is_match(&text),
            Style::Windows => self.folded().is_match(&text),
        }
    }

    fn folded(&self) -> &Regex {
        self.folded.get_or_init(|| {
            // No limit of its own: the exact regex is already within one.
            RegexBuilder::new(self.exact.as_str())
                .case_insensitive(true)
                .size_limit(usize::MAX)
                .build()
                .unwrap_or_else(|_| self.exact.clone())
        })
    }
}

/// Whether directories `glob` selects are named as Claude Code names them on
/// Windows: it stands on a drive, or tx runs there.
fn names_windows(glob: &str) -> bool {
    on_drive(glob) || Style::HOST == Style::Windows
}

/// What one path character becomes in a folder name, as a regex.
fn name_of(ch: char, windows: bool) -> String {
    if ch.is_ascii_alphanumeric() {
        ch.to_string()
    } else if windows && !ch.is_ascii() {
        DECOMPOSED.to_owned()
    } else if u32::from(ch) > BMP_MAX {
        r"\-\-".to_owned()
    } else {
        r"\-".to_owned()
    }
}

/// Every folder-name piece one character of class `body` can become.
///
/// Decided by testing the class itself, so it agrees with how the path regex
/// reads ranges and negation: each ASCII letter or digit it accepts stays,
/// any other ASCII character it accepts gives `-`, and a negated class or
/// one naming a non-ASCII character may give `-` or `--`, or on Windows a
/// [`DECOMPOSED`] one.
fn class_names(body: &str, windows: bool) -> String {
    let class = class_of(body);
    let ascii = (0u8..128).map(char::from);
    let mut pieces: Vec<String> = ascii
        .clone()
        .filter(|&c| c.is_ascii_alphanumeric() && class.contains(c))
        .map(String::from)
        .collect();
    let wide = body.starts_with('^') || !body.is_ascii();
    if wide
        || ascii
            .filter(|c| !c.is_ascii_alphanumeric())
            .any(|c| class.contains(c))
    {
        pieces.push(r"\-".to_owned());
    }
    if wide {
        pieces.push(if windows { DECOMPOSED } else { r"\-\-" }.to_owned());
    }
    // Never empty: a valid ASCII class accepts at least one ASCII character.
    format!("(?:{})", pieces.join("|"))
}

fn name_body(tokens: &[Token], windows: bool) -> String {
    let mut out = String::new();
    for t in tokens {
        match t {
            Token::Lit(ch) => out.push_str(&name_of(*ch, windows)),
            Token::Star | Token::DStar => out.push_str(NAME_CHARS),
            Token::DStarSlash => {
                let _ = write!(out, "(?:{NAME_CHARS}-)?");
            }
            Token::Any => out.push_str(if windows { DECOMPOSED } else { ONE_CHAR }),
            Token::Class(body) => out.push_str(&class_names(body, windows)),
            Token::Brace(alts) => {
                let alts: Vec<String> = alts.iter().map(|a| name_body(a, windows)).collect();
                let _ = write!(out, "(?:{})", alts.join("|"));
            }
        }
    }
    out
}

/// A regex over Claude Code's folder names that every session `glob` selects
/// lands in. On Windows, and for a glob on a drive, case does not count:
/// Claude Code finds its folders there without regard to it.
///
/// Valid only for names of at most [`crate::harness::claude::layout::NAME_MAX`] characters; a longer
/// one carries a hash and needs its transcript read.
///
/// # Errors
///
/// When the translated regex exceeds the `regex` crate's size limit.
pub fn folder_regex(glob: &str) -> Result<Regex> {
    folder_regex_for(glob, names_windows(glob))
}

fn folder_regex_for(glob: &str, windows: bool) -> Result<Regex> {
    let glob: String = glob.nfc().collect();
    if glob.is_empty() {
        return nothing();
    }
    let (head, body, beneath) = frame(&glob);
    let pre = match head {
        Head::Root | Head::Start => "^".to_owned(),
        Head::Any => format!("^(?:{NAME_CHARS}-)?"),
    };
    let post = if beneath {
        format!("-{NAME_CHARS}")
    } else {
        format!("(?:-{NAME_CHARS})?")
    };
    let case = if windows { "(?i)" } else { "" };
    compile(
        &glob,
        &format!(
            "{case}{pre}{}{post}{END}",
            name_body(&tokenize(body), windows)
        ),
    )
}

fn exact(tokens: &[Token]) -> bool {
    tokens.iter().all(|t| match t {
        Token::Lit(_) => true,
        Token::Brace(alts) => alts.iter().all(|a| exact(a)),
        _ => false,
    })
}

/// Whether `glob` names one path, or a brace list of them, with no wildcard
/// or class: its folder names then stand for exactly those directories,
/// provided no two directories share a folder name. Not so for a name a
/// [`folder_regex`] is loose about, so a Windows glob holding a non-ASCII
/// character is not one.
#[must_use]
pub fn is_literal(glob: &str) -> bool {
    !glob.is_empty()
        && (glob.is_ascii() || !names_windows(glob))
        && exact(&tokenize(&paths::nfc(glob)))
}

/// A `--cwd` glob in each form Claude Code may have recorded the directories
/// it names (see [`paths::recorded_forms`]).
///
/// `~` and `./` are resolved as for any path argument. The components before
/// the first one holding a glob character are a real directory, so they get
/// symlinks resolved and the stored case, as a literal `--cwd` directory
/// does; the rest is kept as typed, in NFC. A trailing `/` is kept.
///
/// # Errors
///
/// When the glob is relative to the working directory and that cannot be
/// read.
pub fn canonical_globs(arg: &str, env: &impl Env) -> Result<Vec<String>> {
    let glob = paths::arg_glob(arg, env)?;
    let here = glob.starts_with('/') || (Style::HOST == Style::Windows && on_drive(&glob));
    let trailing = glob.ends_with('/');
    let body = glob.trim_end_matches('/');
    if !here {
        let body = paths::nfc(body);
        return Ok(vec![if trailing { body + "/" } else { body }]);
    }
    let parts: Vec<&str> = body.split('/').collect();
    let cut = parts
        .iter()
        .position(|p| p.contains(META))
        .unwrap_or(parts.len());
    // The root keeps its separator: `C:` alone is not a directory.
    let forms = match paths::recorded_forms(&(parts[..cut].join("/") + "/"), env) {
        Ok(forms) => forms,
        // A wildcard in the server or share leaves no directory to resolve.
        Err(_) if cut < parts.len() => return Ok(vec![paths::nfc(&glob)]),
        Err(e) => return Err(e),
    };
    let rest = paths::nfc(&parts[cut..].join("/"));
    let globs = forms.iter().map(|base| {
        let mut out = base.as_str().to_owned();
        if !rest.is_empty() {
            out = paths::join(&out, &rest);
        }
        if trailing && !out.ends_with('/') {
            out.push('/');
        }
        out
    });
    Ok(globs.collect())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rstest::rstest;
    use unicode_normalization::UnicodeNormalization;

    use super::Token::{Any, Brace, Class, DStar, DStarSlash, Lit, Star};
    use super::*;
    use crate::harness::claude::layout as claude;
    use crate::paths::ProcessEnv;
    use crate::paths::tests::{rec, s};

    fn canonical_glob(arg: &str, env: &impl Env) -> String {
        canonical_globs(arg, env).unwrap().remove(0)
    }

    fn chars_of(s: &str) -> Vec<Token> {
        s.chars().map(Lit).collect()
    }

    fn class(body: &str) -> Token {
        Class(body.to_owned())
    }

    // --- tokenize ---

    #[rstest]
    #[case("a", chars_of("a"))]
    #[case("*", vec![Star])]
    #[case("**", vec![DStar])]
    #[case("**/", vec![DStarSlash])]
    #[case("?", vec![Any])]
    #[case("[ab]", vec![class("ab")])]
    #[case("[!ab]", vec![class("^ab")])]
    #[case("[^ab]", vec![class("^ab")])]
    #[case::close_first("[]a]", vec![class("]a")])]
    #[case::backslash_in_class("[a\\b]", vec![class("a\\\\b")])]
    #[case::unbalanced_bracket("[ab", chars_of("[ab"))]
    #[case::invalid_range("[z-a]", chars_of("[z-a]"))]
    #[case("{a,b}", vec![Brace(vec![chars_of("a"), chars_of("b")])])]
    #[case("{,a}", vec![Brace(vec![vec![], chars_of("a")])])]
    #[case("{a,{b,c}}", vec![Brace(vec![chars_of("a"), vec![Brace(vec![chars_of("b"), chars_of("c")])]])])]
    #[case::escaped_comma("{a\\,b}", vec![Brace(vec![chars_of("a,b")])])]
    #[case::unbalanced_brace("{a", chars_of("{a"))]
    #[case("\\*", chars_of("*"))]
    #[case::trailing_backslash("a\\", chars_of("a\\"))]
    fn tokenizes(#[case] glob: &str, #[case] tokens: Vec<Token>) {
        assert_eq!(tokenize(glob), tokens);
    }

    #[rstest]
    #[case::nested_bracket_is_literal("[a[b]", "[", true)]
    #[case::set_ops_are_literal("[a&&b]", "&", true)]
    #[case::trailing_dash("[a-]", "-", true)]
    #[case::posix_name_is_literal("[[:alpha:]]x", ":]x", true)]
    #[case::negated_alone_invalid("[!]", "[!]", true)]
    #[case::range_from_dash("[--a]", ".", true)]
    fn classes_read_as_regex_classes(#[case] glob: &str, #[case] name: &str, #[case] want: bool) {
        assert_eq!(
            path_regex(glob).unwrap().is_match(&format!("/w/{name}")),
            want
        );
    }

    #[test]
    fn brace_with_escaped_comma_keeps_it_literal() {
        let rx = path_regex("{a\\,b,c}.txt").unwrap();
        assert!(rx.is_match("/w/a,b.txt"));
        assert!(rx.is_match("/w/c.txt"));
        assert!(!rx.is_match("/w/a.txt"));
    }

    // --- path regex ---

    #[rstest]
    #[case("/w", "/w", true)]
    #[case::covers_beneath("/w", "/w/x/y", true)]
    #[case::trailing_slash_beneath_only("/w/", "/w", false)]
    #[case("/w/", "/w/x", true)]
    #[case("**/x", "/a/b/x", true)]
    #[case::no_slash_any_component("x", "/a/x/b", true)]
    #[case::slash_any_depth("a/x", "/q/a/x", true)]
    #[case("[a-c]x", "/w/bx", true)]
    #[case("[a-c]x", "/w/dx", false)]
    #[case::expects_nfc_paths("caf\u{e9}", "/w/cafe\u{301}", false)]
    #[case::glob_normalized("cafe\u{301}", "/w/caf\u{e9}", true)]
    #[case("", "/w", false)]
    #[case::end_before_final_newline("/w", "/w/x\n", true)]
    fn path_regex_matches(#[case] glob: &str, #[case] path: &str, #[case] want: bool) {
        assert_eq!(path_regex(glob).unwrap().is_match(path), want);
    }

    // The rclone filtering cases, with rclone's relative paths made
    // absolute under /r. Where tx follows
    // gitignore and ripgrep instead of rclone, the row says so.
    #[rstest]
    #[case("file.jpg", "/r/directory/afile.jpg", false)]
    #[case("/r/file.jpg", "/r/file.jpg", true)]
    #[case("/r/file.jpg", "/r/afile.jpg", false)]
    #[case("/r/file.jpg", "/r/directory/file.jpg", false)]
    #[case("*.jpg", "/r/directory/file.jpg", true)]
    #[case::rclone_false_tx_covers_beneath("*.jpg", "/r/file.jpg/anotherfile.png", true)]
    #[case("/r/*.jpg", "/r/dir/file.jpg", false)]
    #[case("dir/**", "/r/dir/dir1/dir2/file.jpg", true)]
    #[case("dir/**", "/r/directory/file.jpg", false)]
    #[case("dir/**", "/r/adir/file.jpg", false)]
    #[case("l?ss", "/r/floss", false)]
    #[case("h[ae]llo", "/r/hullo", false)]
    #[case("/r/sausage2*", "/r/sausage2potato", true)]
    #[case("/r/sausage3**", "/r/sausage3/potato", true)]
    #[case("/r/a/*.jpg", "/r/a/b/one.jpg", false)]
    #[case::dot_is_literal("*.jpg", "/r/photoxjpg", false)]
    #[case("dir/*.txt", "/r/parent/dir/file.txt", true)]
    #[case("dir/*.txt", "/r/parent/dir/sub/f.txt", false)]
    #[case::dstar_slash_spans_zero("**/file.txt", "/r/file.txt", true)]
    #[case::gitignore_a_dstar_b("dir/**/file.txt", "/r/dir/file.txt", true)]
    #[case::star_stops_at_slash("**/dir/*.jpg", "/r/dir/sub/photo.jpg", false)]
    #[case("*.t?t", "/r/file.qxt", false)]
    #[case::question_not_slash("photo?.jpg", "/r/photo/.jpg", false)]
    #[case("photo?.jpg", "/r/photo.jpg", false)]
    #[case("photo?.jpg", "/r/photo12.jpg", false)]
    #[case("*.[a-z]", "/r/dir/file.1", false)]
    #[case::component_boundary("ir/file.txt", "/r/dir/file.txt", false)]
    #[case("dir/file.txt", "/r/a/b/dir/file.txt", true)]
    #[case::escaped_backslash("a\\\\b", "/r/a\\b", true)]
    fn path_regex_rclone_cases(#[case] glob: &str, #[case] path: &str, #[case] want: bool) {
        assert_eq!(path_regex(glob).unwrap().is_match(path), want);
    }

    #[rstest]
    #[case("C:/work/*", r"C:\Work\app", true)]
    #[case("c:/work", r"C:\WORK\app", true)]
    #[case("C:/work", r"D:\work", false)]
    #[case::drive_root("C:/", r"C:\x", true)]
    #[case::drive_root_itself("C:/", r"C:\", true)]
    #[case("D:/", r"C:\x", false)]
    #[case("//srv/share/**", r"\\SRV\share\a", true)]
    #[case("**/*.rs", r"C:\w\a.RS", true)]
    #[case("caf\u{e9}", "C:\\w\\cafe\u{301}", true)]
    #[case::posix_case_counts("/Work", "/work", false)]
    #[case::posix_glob_is_on_no_drive("/work", r"C:\work", false)]
    fn typed_paths_match_by_their_style(
        #[case] glob: &str,
        #[case] path: &str,
        #[case] want: bool,
    ) {
        assert_eq!(PathGlob::new(glob).unwrap().is_match(&rec(path)), want);
    }

    // --- folder-name regex ---

    #[rstest]
    #[case("/srv/app", "-srv-app", true)]
    #[case::beneath("/srv/app", "-srv-app-web", true)]
    #[case("/srv/app", "-srv-apple", false)]
    #[case("/srv/app/", "-srv-app", false)]
    #[case("/srv/app/", "-srv-app-x", true)]
    #[case::dot_becomes_dash("/srv/a.b", "-srv-a-b", true)]
    #[case::astral_becomes_two("/srv/\u{1f600}", "-srv---", true)]
    #[case::star_loose("/srv/*/web", "-srv-x-y-web", true)]
    #[case("/srv/*/web", "-srv-api", false)]
    #[case("/srv/**", "-srv-a-b", true)]
    #[case::zero_components("/srv/**/web", "-srv-web", true)]
    #[case("/srv/**/web", "-srv-a-web", true)]
    #[case("/srv/a?c", "-srv-abc", true)]
    #[case::question_may_be_wide("/srv/a?c", "-srv-a--c", true)]
    #[case("/srv/a?c", "-srv-ac", false)]
    #[case("/srv/[ab]x", "-srv-bx", true)]
    #[case("/srv/[ab]x", "-srv-cx", false)]
    #[case::ascii_other_member("/srv/[.]x", "-srv--x", true)]
    #[case("/srv/[.]x", "-srv-ax", false)]
    #[case("/srv/[!a]x", "-srv-ax", false)]
    #[case("/srv/[!a]x", "-srv-bx", true)]
    #[case::negated_may_be_wide("/srv/[!a]x", "-srv---x", true)]
    #[case::non_ascii_member("/srv/[\u{e9}a]x", "-srv--x", true)]
    #[case("/srv/[\u{e9}a]x", "-srv-ax", true)]
    #[case("/srv/{a,b.c}", "-srv-b-c", true)]
    #[case("/srv/{a,b.c}", "-srv-c", false)]
    #[case::no_slash_any_component("web", "-srv-web", true)]
    #[case("web", "web", true)]
    #[case("web", "-srv-webx", false)]
    #[case("**/web", "-srv-web", true)]
    #[case::root_covers_everything("/", "-srv-app", true)]
    #[case("/", "-", true)]
    #[case("", "-srv", false)]
    fn folder_regex_matches(#[case] glob: &str, #[case] name: &str, #[case] want: bool) {
        let rx = folder_regex_for(glob, false).unwrap();
        assert_eq!(rx.is_match(name), want);
    }

    #[rstest]
    #[case("C:/work/app", "C--work-app", true)]
    #[case::any_case("C:/work/app", "c--Work-App", true)]
    #[case("C:/work/app", "D--work-app", false)]
    #[case::drive_root("C:/", "C--", true)]
    #[case("C:/", "C--work", true)]
    #[case::share("//srv/share/*", "--srv-share-x", true)]
    #[case("web", "C--work-web", true)]
    #[case::accents_apart("C:/caf\u{e9}", "C--cafe-", true)]
    #[case::accents_together("C:/caf\u{e9}", "C--caf-", true)]
    fn windows_folder_regex_matches(#[case] glob: &str, #[case] name: &str, #[case] want: bool) {
        let rx = folder_regex_for(glob, true).unwrap();
        assert_eq!(rx.is_match(name), want);
    }

    #[rstest]
    #[case("C:/srv/app", true)]
    #[case::loose_about_accents("C:/caf\u{e9}", false)]
    #[case("/srv/app", true)]
    #[case("/srv/{a,b}", true)]
    #[case::escaped_star("/srv/a\\*b", true)]
    #[case("/srv/*", false)]
    #[case("/srv/?", false)]
    #[case("/srv/[ab]", false)]
    #[case("/srv/**", false)]
    #[case("/srv/{a,*}", false)]
    #[case("", false)]
    fn literal(#[case] glob: &str, #[case] want: bool) {
        assert_eq!(is_literal(glob), want);
    }

    // --- canonical_glob ---

    #[cfg(unix)]
    #[test]
    fn canonical_glob_resolves_the_literal_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let t = s(tmp.path());
        let real = tmp.path().join("real");
        fs::create_dir_all(real.join("a")).unwrap();
        std::os::unix::fs::symlink(&real, tmp.path().join("link")).unwrap();
        let base = paths::canonical_path(&s(&real), &ProcessEnv)
            .unwrap()
            .to_string();
        let e = paths::tests::FakeEnv::new(&[("HOME", &t)], &s(&real));
        let cg = |g: &str| canonical_glob(g, &e);
        assert_eq!(cg(&format!("{t}/link/a")), base.clone() + "/a"); // literal
        assert_eq!(cg(&format!("{t}/link/*/x")), base.clone() + "/*/x");
        assert_eq!(cg("~/link/*"), base.clone() + "/*");
        assert_eq!(cg(&format!("{t}/link/")), base.clone() + "/"); // trailing kept
        assert_eq!(cg("/*/x"), "/*/x"); // the first component is a glob
        assert_eq!(cg("web"), "web"); // relative: any depth, untouched
        assert_eq!(cg("*/web/"), "*/web/");
        assert_eq!(cg("/"), "/");
        assert_eq!(cg("./a"), base + "/a");
        assert_eq!(cg("cafe\u{301}*"), "caf\u{e9}*"); // NFC
    }

    #[test]
    fn canonical_glob_restores_stored_case_before_the_wildcard() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("MixedCase")).unwrap();
        if !tmp.path().join("mixedcase").exists() {
            return; // case-sensitive filesystem
        }
        let got = canonical_glob(&format!("{}/mixedcase/*", s(tmp.path())), &ProcessEnv);
        assert!(got.ends_with("/MixedCase/*"), "{got}");
    }

    #[test]
    fn cwd_for_a_deleted_dir_matches_by_its_typed_path() {
        let tmp = tempfile::tempdir().unwrap();
        let gone = format!("{}/gone/App", s(tmp.path()));
        let path = paths::canonical_path(&gone, &ProcessEnv).unwrap();
        let name = claude::sanitize_path(path.as_str());
        let rx = folder_regex(&canonical_glob(&gone, &ProcessEnv)).unwrap();
        assert!(rx.is_match(&name));
        assert!(path.as_str().ends_with("/gone/App"));
    }

    // --- soundness fuzz ---

    const PIECES: &[&str] = &[
        "a",
        "B",
        "z9",
        "app",
        "web",
        "a.b",
        "a-b",
        "x y",
        "_u",
        "caf\u{e9}",
        "cafe\u{301}",
        "\u{1f600}",
        "q",
    ];

    /// A seeded xorshift generator for repeatable fuzz draws.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        #[allow(
            clippy::cast_precision_loss,
            reason = "53 random bits make a float in [0, 1)"
        )]
        fn random(&mut self) -> f64 {
            (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }
        #[allow(
            clippy::cast_possible_truncation,
            reason = "the bound is a small length"
        )]
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
        fn choice<'a>(&mut self, items: &[&'a str]) -> &'a str {
            items[self.below(items.len())]
        }
    }

    fn nfc(s: &str) -> String {
        s.nfc().collect()
    }

    fn random_path(rnd: &mut Rng) -> String {
        let n = 1 + rnd.below(5);
        let parts: Vec<&str> = (0..n).map(|_| rnd.choice(PIECES)).collect();
        format!("/{}", parts.join("/"))
    }

    fn class_for(ch: char, rnd: &mut Rng) -> String {
        let other = rnd.choice(&["x", "y", "z", ".", "-"]);
        let negated = if other.starts_with(ch) {
            format!("[{ch}]")
        } else {
            format!("[!{other}]")
        };
        let options = [
            format!("[{ch}{other}]"),
            negated,
            "[a-z]".to_owned(),
            "[!q]".to_owned(),
        ];
        options[rnd.below(options.len())].clone()
    }

    /// A glob built from `path` by random edits, so a good share of the
    /// globs match it and the rest come close.
    fn random_glob(path: &str, rnd: &mut Rng) -> String {
        let mut out = Vec::new();
        for p in path.trim_start_matches('/').split('/') {
            let chars: Vec<char> = p.chars().collect();
            let r = rnd.random();
            out.push(if r < 0.15 {
                "*".to_owned()
            } else if r < 0.22 {
                "**".to_owned()
            } else if r < 0.32 && !chars.is_empty() {
                let i = rnd.below(chars.len());
                format!(
                    "{}?{}",
                    chars[..i].iter().collect::<String>(),
                    chars[i + 1..].iter().collect::<String>()
                )
            } else if r < 0.42 && !chars.is_empty() {
                let i = rnd.below(chars.len());
                let cls = class_for(chars[i], rnd);
                format!(
                    "{}{cls}{}",
                    chars[..i].iter().collect::<String>(),
                    chars[i + 1..].iter().collect::<String>()
                )
            } else if r < 0.5 {
                format!("{{{p},{}}}", rnd.choice(PIECES))
            } else if r < 0.55 {
                rnd.choice(PIECES).to_owned()
            } else {
                p.to_owned()
            });
        }
        let mut glob = out.join("/");
        let r = rnd.random();
        if r < 0.6 {
            glob = format!("/{glob}");
        } else if r < 0.8 {
            glob = format!("**/{glob}");
        }
        if rnd.random() < 0.3 {
            let chars: Vec<char> = glob.chars().collect();
            glob = chars[..(chars.len() / 2).max(1)].iter().collect();
        }
        if rnd.random() < 0.2 {
            glob.push('/');
        }
        glob
    }

    #[rstest]
    #[case::posix(false)]
    #[case::windows(true)]
    fn folder_regex_never_rejects_a_matching_directory(#[case] windows: bool) {
        let mut rnd = Rng(20_261_014);
        let (mut matched, mut rejected) = (0, 0);
        for _ in 0..30_000 {
            let mut raw = random_path(&mut rnd);
            if rnd.random() < 0.3 {
                raw = format!("{raw}/{}", rnd.choice(PIECES)); // a directory beneath
            }
            let mut path = nfc(&raw);
            let mut glob = random_glob(&path, &mut rnd);
            if windows {
                path = format!("C:{path}");
                if glob.starts_with('/') {
                    glob = format!("C:{glob}");
                }
            }
            // Only elsewhere does Claude Code compose the text first.
            let name = if windows {
                claude::sanitize_path(&format!("C:{raw}")).to_uppercase()
            } else {
                claude::sanitize_path(&path)
            };
            if name.len() > claude::NAME_MAX {
                continue;
            }
            let hit = path_regex(&glob).unwrap().is_match(&path);
            let folder = folder_regex_for(&glob, windows).unwrap().is_match(&name);
            if hit {
                matched += 1;
                assert!(folder, "{glob:?} {path:?} {name:?}");
            } else if !folder {
                rejected += 1;
            }
        }
        // The fuzz must exercise both outcomes to mean anything.
        assert!(matched > 3000, "{matched}");
        assert!(rejected > 3000, "{rejected}");
    }

    /// For a literal absolute glob, the folder regex accepts exactly the
    /// folder named for it and those named for directories beneath it.
    #[test]
    fn literal_folder_regex_is_the_plain_name_test() {
        let mut rnd = Rng(7);
        for _ in 0..3000 {
            let d = nfc(&random_path(&mut rnd));
            let s = claude::sanitize_path(&d);
            let name = claude::sanitize_path(&nfc(&random_path(&mut rnd)));
            let rx = folder_regex_for(&d, false).unwrap();
            for candidate in [name, s.clone(), format!("{s}-x"), format!("{s}x")] {
                let want = candidate == s || candidate.starts_with(&format!("{s}-"));
                assert_eq!(rx.is_match(&candidate), want, "{d:?} {candidate:?}");
            }
        }
    }
}

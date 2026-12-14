//! The files a shell command reads, as far as its text shows.
//!
//! Only these forms count:
//!
//! ```text
//! cat FILE...                      whole file
//! head [-n N | -N] FILE...         1-N
//! tail [-n N | -N] FILE...         start -N (the last N); `-n +N` is N-
//! sed -n 'A,Bp;C,Dp' FILE          A-B and C-D; another script reads it whole;
//!                                  `sed -i` is an edit and is skipped
//! awk 'NR>=A && NR<=B' FILE        from the NR test; another program reads
//!                                  it whole
//! grep/rg PATTERN PATH...          whole file, only for paths that are files
//! CMD < FILE                       FILE, when CMD is one of the above
//! ```
//!
//! Commands split on unquoted `;`, `&`, `&&`, `||`, `|`, newlines, `(`, `)`,
//! `$(` and backticks. `cd DIR` moves the directory later relative paths
//! resolve against, and only inside its own subshell. Words come from
//! `shlex`.
//!
//! Skipped rather than guessed: paths holding `$`, globs or backticks, xargs,
//! `find -exec`, heredoc bodies, substitutions inside double quotes, aliases,
//! functions, and any segment `shlex` cannot split.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

use super::{Range, Read, known};
use crate::paths::{Env, RecordedPath};
use crate::record::is_space;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("constant pattern: {e}"))
}

/// Whether `c` is a Unicode decimal digit.
fn is_digit(c: char) -> bool {
    c.general_category() == GeneralCategory::DecimalNumber
}

/// Whether `c` is a word character: alphanumeric or `_`.
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `s` without leading and trailing whitespace, as [`is_space`] defines it.
fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// ASCII digits as a number, `None` past `i64`.
fn number(s: &str) -> Option<i64> {
    super::digits(s)
}

/// The delimiter of the first heredoc `line` opens, if any: the word after
/// a `<<` or `<<-` that is not part of `<<<`, quoted alike on both sides or
/// not at all.
fn heredoc_end(line: &str) -> Option<&str> {
    let b = line.as_bytes();
    for i in 0..b.len().saturating_sub(1) {
        if b[i] != b'<'
            || b[i + 1] != b'<'
            || (i > 0 && b[i - 1] == b'<')
            || b.get(i + 2) == Some(&b'<')
        {
            continue;
        }
        let rest = &line[i + 2..];
        let rest = rest.strip_prefix('-').unwrap_or(rest);
        let rest = rest.trim_start_matches(is_space);
        let quote = rest.chars().next().filter(|c| matches!(c, '\'' | '"'));
        let rest = &rest[quote.map_or(0, char::len_utf8)..];
        if !rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            continue;
        }
        let len = rest
            .find(|c: char| !(is_word(c) || c == '.' || c == '-'))
            .unwrap_or(rest.len());
        let (name, after) = rest.split_at(len);
        if quote.is_none_or(|q| after.starts_with(q)) {
            return Some(name);
        }
    }
    None
}

/// The command with every heredoc body removed; its lines are data.
fn strip_heredocs(cmd: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut end: Option<&str> = None;
    for line in cmd.split('\n') {
        if let Some(e) = end {
            if strip(line) == e {
                end = None;
            }
            continue;
        }
        out.push(line);
        end = heredoc_end(line);
    }
    out.join("\n")
}

/// One simple command: its text, its subshell scope, and its `<` inputs.
#[derive(Debug, PartialEq, Eq)]
struct Segment {
    text: String,
    scope: Vec<usize>,
    inputs: Vec<String>,
}

const WORD_END: &[char] = &[' ', '\t', '\n', ';', '&', '|', '(', ')', '<', '>', '`'];

/// The raw word starting at `i`, quotes kept, and the index after it.
fn read_word(cs: &[char], mut i: usize) -> (String, usize) {
    let start = i;
    let mut quote: Option<char> = None;
    while i < cs.len() {
        let c = cs[i];
        if let Some(q) = quote {
            if c == '\\' && q == '"' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
        } else if c == '\\' {
            i += 2;
            continue;
        } else if c == '\'' || c == '"' {
            quote = Some(c);
        } else if WORD_END.contains(&c) {
            break;
        }
        i += 1;
    }
    (cs[start..i.min(cs.len())].iter().collect(), i)
}

/// Where a trailing file descriptor number starts in `text`: digits at the
/// end, after the start or a space or tab.
fn fd_start(text: &str) -> Option<usize> {
    let head = text.trim_end_matches(is_digit);
    (head.len() < text.len() && (head.is_empty() || head.ends_with([' ', '\t'])))
        .then_some(head.len())
}

/// Segments accumulate here while the command text is walked.
#[derive(Default)]
struct Splitter {
    out: Vec<Segment>,
    buf: String,
    inputs: Vec<String>,
    scope: Vec<usize>,
}

impl Splitter {
    fn flush(&mut self) {
        let text = strip(&self.buf);
        if !text.is_empty() || !self.inputs.is_empty() {
            self.out.push(Segment {
                text: text.to_owned(),
                scope: self.scope.clone(),
                inputs: std::mem::take(&mut self.inputs),
            });
        }
        self.buf.clear();
        self.inputs.clear();
    }
}

/// Simple commands in order, with redirections taken out of their text.
///
/// Walks the text once, tracking quotes, so a `;` or `>` inside quotes stays
/// part of its word. Redirections come out here because `shlex` keeps no
/// record of quoting: after it, `'>'` and `>` look the same.
#[allow(
    clippy::many_single_char_names,
    clippy::too_many_lines,
    reason = "one character walk, kept whole so its index moves stay in view"
)]
fn split_commands(cmd: &str) -> Vec<Segment> {
    let cmd = strip_heredocs(cmd).replace("\\\n", " ");
    let cs: Vec<char> = cmd.chars().collect();
    let n = cs.len();
    let mut s = Splitter::default();
    let mut groups = 0;
    let mut quote: Option<char> = None;
    let mut backtick = false;
    let mut i = 0;
    while i < n {
        let c = cs[i];
        if let Some(q) = quote {
            s.buf.push(c);
            if c == '\\' && q == '"' && i + 1 < n {
                s.buf.push(cs[i + 1]);
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == '\\' && i + 1 < n {
            s.buf.push(c);
            s.buf.push(cs[i + 1]);
            i += 2;
            continue;
        }
        if c == '\'' || c == '"' {
            quote = Some(c);
            s.buf.push(c);
            i += 1;
            continue;
        }
        let at_word_start = s
            .buf
            .chars()
            .next_back()
            .is_none_or(|l| l == ' ' || l == '\t');
        if c == '#' && at_word_start {
            while i < n && cs[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '<' || c == '>' || (c == '&' && cs.get(i + 1) == Some(&'>')) {
            // A leading file descriptor number, as in `2>`, is part of the redirect.
            if let Some(k) = fd_start(&s.buf) {
                s.buf.truncate(k);
            }
            let mut j = i;
            while j < n && matches!(cs[j], '<' | '>' | '&' | '|') {
                j += 1;
            }
            let op: String = cs[i..j].iter().collect();
            let dup = |c: char| is_digit(c) || c == '-';
            if op.ends_with('&') && j < n && dup(cs[j]) {
                while j < n && dup(cs[j]) {
                    j += 1;
                }
                i = j;
                continue;
            }
            while j < n && matches!(cs[j], ' ' | '\t') {
                j += 1;
            }
            if j < n && cs[j] == '(' {
                // Process substitution: `<(cmd)` runs a command, not a file.
                i = j;
                continue;
            }
            let (word, k) = read_word(&cs, j);
            i = k;
            if op == "<"
                && !word.is_empty()
                && let Some(words) = shlex::split(&word)
            {
                s.inputs.extend(words);
            }
            continue;
        }
        if matches!(c, ';' | '|' | '\n' | '&') {
            s.flush();
            i += 1;
            continue;
        }
        if c == '(' || (c == '$' && cs.get(i + 1) == Some(&'(')) {
            s.flush();
            groups += 1;
            s.scope.push(groups);
            i += if c == '$' { 2 } else { 1 };
            continue;
        }
        if c == ')' {
            s.flush();
            s.scope.pop();
            i += 1;
            continue;
        }
        if c == '`' {
            s.flush();
            if backtick && !s.scope.is_empty() {
                s.scope.pop();
            } else {
                groups += 1;
                s.scope.push(groups);
            }
            backtick = !backtick;
            i += 1;
            continue;
        }
        s.buf.push(c);
        i += 1;
    }
    s.flush();
    s.out
}

static ASSIGN: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z_]\w*="));
const KEYWORDS: [&str; 11] = [
    "{", "}", "!", "if", "then", "else", "elif", "do", "while", "until", "time",
];
const WRAPPERS: [&str; 8] = [
    "sudo", "command", "builtin", "exec", "nice", "nohup", "env", "rtk",
];

/// `words` without leading assignments, keywords and transparent wrappers.
fn command_words(mut words: &[String]) -> &[String] {
    while let Some(w) = words.first() {
        let w = w.as_str();
        if KEYWORDS.contains(&w) || ASSIGN.is_match(w) {
            words = &words[1..];
        } else if WRAPPERS.contains(&w) {
            words = &words[1..];
            if w == "rtk" && words.first().is_some_and(|p| p == "proxy") {
                words = &words[1..];
            }
            while matches!(w, "env" | "sudo" | "nice")
                && words.first().is_some_and(|o| o.starts_with('-'))
            {
                words = &words[1..];
            }
        } else {
            break;
        }
    }
    words
}

/// Options as (name, value) pairs, then operands.
type Parsed = (Vec<(String, String)>, Vec<String>);

/// Options and operands from argv, GNU style: options may follow operands.
///
/// `short_val` lists the short options that take a value and `long_val` the
/// long ones. An unknown option is taken as a flag.
fn getopt(words: &[String], short_val: &str, long_val: &[&str]) -> Parsed {
    let mut opts = Vec::new();
    let mut operands = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let w = &words[i];
        i += 1;
        if w == "--" {
            operands.extend(words[i..].iter().cloned());
            break;
        }
        if let Some(rest) = w.strip_prefix("--") {
            let (name, mut val, eq) = match rest.split_once('=') {
                Some((name, val)) => (name, val.to_owned(), true),
                None => (rest, String::new(), false),
            };
            if !eq && long_val.contains(&name) && i < words.len() {
                val.clone_from(&words[i]);
                i += 1;
            }
            opts.push((format!("--{name}"), val));
        } else if w.len() > 1 && w.starts_with('-') {
            let body = &w[1..];
            for (k, ch) in body.char_indices() {
                if short_val.contains(ch) {
                    let mut val = body[k + ch.len_utf8()..].to_owned();
                    if val.is_empty() && i < words.len() {
                        val.clone_from(&words[i]);
                        i += 1;
                    }
                    opts.push((format!("-{ch}"), val));
                    break;
                }
                opts.push((format!("-{ch}"), String::new()));
            }
        } else {
            operands.push(w.clone());
        }
    }
    (opts, operands)
}

fn has(opts: &[(String, String)], names: &[&str]) -> bool {
    opts.iter().any(|(o, _)| names.contains(&o.as_str()))
}

/// Files and the line ranges each is read over.
pub(super) type Reads = (Vec<String>, Vec<Range>);

/// A head/tail count: its sign (`+`, `-` or none) and its number.
fn count(val: &str) -> Option<(Option<char>, i64)> {
    let sign = val.chars().next().filter(|c| matches!(c, '+' | '-'));
    Some((sign, number(&val[sign.map_or(0, char::len_utf8)..])?))
}

fn head_tail(words: &[String], tail: bool) -> Reads {
    let words: Vec<String> = words
        .iter()
        .map(|w| match w.strip_prefix('-') {
            Some(n) if number(n).is_some() => format!("-n{n}"),
            _ => w.clone(),
        })
        .collect();
    let (opts, files) = getopt(&words, "nc", &["lines", "bytes"]);
    let mut range: Range = if tail {
        (Some(-10), None)
    } else {
        (Some(1), Some(10))
    };
    for (o, v) in &opts {
        match o.as_str() {
            "-c" | "--bytes" => range = (None, None),
            "-n" | "--lines" => {
                range = match count(v) {
                    Some((Some('+'), n)) if tail => (Some(n), None),
                    Some((_, n)) if tail => (Some(-n), None),
                    None | Some((Some('-'), _)) => (None, None),
                    Some((_, n)) => (Some(1), Some(n)),
                };
            }
            _ => {}
        }
    }
    (files, vec![range])
}

static SED_RANGE: LazyLock<Regex> = LazyLock::new(|| re(r"^([0-9]+)(?:,([0-9]+|\$))?p$"));
static SED_QUIT: LazyLock<Regex> = LazyLock::new(|| re(r"^\d+q$"));

/// `A,Bp` commands, `;`- or -e-separated, as ranges; empty for anything else.
fn sed_ranges(scripts: &[&str]) -> Vec<Range> {
    let mut out = Vec::new();
    for cmd in scripts.iter().flat_map(|s| s.split(';')).map(strip) {
        if cmd.is_empty() || SED_QUIT.is_match(cmd) {
            continue;
        }
        let Some(m) = SED_RANGE.captures(cmd) else {
            return Vec::new();
        };
        let Some(start) = number(&m[1]) else {
            return Vec::new();
        };
        let end = match m.get(2).map(|g| g.as_str()) {
            Some("$") => None,
            Some(n) => match number(n) {
                Some(n) => Some(n),
                None => return Vec::new(),
            },
            None => Some(start),
        };
        out.push((Some(start), end));
    }
    out
}

fn sed(words: &[String]) -> Option<Reads> {
    let (opts, mut operands) = getopt(words, "efl", &["expression", "file", "line-length"]);
    if has(&opts, &["-i", "--in-place", "-f", "--file"]) {
        return None;
    }
    let mut scripts: Vec<&str> = opts
        .iter()
        .filter(|(o, _)| o == "-e" || o == "--expression")
        .map(|(_, v)| v.as_str())
        .collect();
    let first;
    if scripts.is_empty() {
        if operands.is_empty() {
            return None;
        }
        first = operands.remove(0);
        scripts.push(&first);
    }
    let mut ranges = if has(&opts, &["-n", "--quiet", "--silent"]) {
        sed_ranges(&scripts)
    } else {
        Vec::new()
    };
    if ranges.is_empty() {
        ranges.push((None, None));
    }
    Some((operands, ranges))
}

static AWK_NR: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r"^\s*(NR\s*(?:==|>=|<=|>|<)\s*\d+(?:\s*(?:&&|,)\s*NR\s*(?:==|>=|<=|>|<)\s*\d+)?)",
        r"\s*(?:\{\s*print(?:\s+\$0)?\s*;?\s*\})?\s*$",
    ))
});
static NR_TEST: LazyLock<Regex> = LazyLock::new(|| re(r"NR\s*(==|>=|<=|>|<)\s*(\d+)"));

/// The line range an `NR` test program selects; `None` when a number is not
/// plain ASCII or too big.
fn awk_range(tests: &str) -> Option<Range> {
    let nums: Vec<(&str, i64)> = NR_TEST
        .captures_iter(tests)
        .map(|m| Some((m.get(1)?.as_str(), number(m.get(2)?.as_str())?)))
        .collect::<Option<_>>()?;
    if tests.contains(',') {
        return Some((Some(nums.first()?.1), Some(nums.get(1)?.1)));
    }
    let (mut lo, mut hi) = (1, None);
    for (op, v) in nums {
        match op {
            "==" => (lo, hi) = (v, Some(v)),
            ">=" => lo = v,
            ">" => lo = v.saturating_add(1),
            "<=" => hi = Some(v),
            _ => hi = Some(v.saturating_sub(1)),
        }
    }
    Some((Some(lo), hi))
}

fn awk(words: &[String]) -> Option<Reads> {
    let (opts, operands) = getopt(words, "Fvf", &["field-separator", "assign", "file"]);
    if has(&opts, &["-f", "--file"]) {
        return None;
    }
    let (prog, rest) = operands.split_first()?;
    let files = rest
        .iter()
        .filter(|w| !ASSIGN.is_match(w))
        .cloned()
        .collect();
    let range = AWK_NR
        .captures(prog)
        .and_then(|m| awk_range(m.get(1)?.as_str()))
        .unwrap_or((None, None));
    Some((files, vec![range]))
}

const GREP_SHORT: &str = "efmABCdD";
const GREP_LONG: &[&str] = &[
    "regexp",
    "file",
    "max-count",
    "after-context",
    "before-context",
    "context",
    "include",
    "exclude",
    "exclude-dir",
    "label",
    "devices",
    "directories",
];
const RG_SHORT: &str = "efgmABCtTMjr";
const RG_LONG: &[&str] = &[
    "regexp",
    "file",
    "glob",
    "iglob",
    "type",
    "type-not",
    "max-count",
    "context",
    "after-context",
    "before-context",
    "max-columns",
    "threads",
    "encoding",
    "replace",
    "sort",
    "sortr",
    "max-depth",
    "max-filesize",
    "type-add",
    "pre",
    "pre-glob",
    "colors",
    "color",
    "engine",
    "path-separator",
    "context-separator",
    "field-match-separator",
    "field-context-separator",
    "ignore-file",
    "dfa-size-limit",
    "regex-size-limit",
];

/// Whether a searched path is a file: it is one on disk, or, when it is not
/// there or not safe to look for, its name has an extension.
pub(super) fn is_file(path: &RecordedPath) -> bool {
    if let Some(p) = path.local()
        && p.exists()
    {
        return p.is_file();
    }
    path.name().trim_start_matches('.').contains('.')
}

fn search(words: &[String], rg: bool) -> Option<Reads> {
    let (short, long) = if rg {
        (RG_SHORT, RG_LONG)
    } else {
        (GREP_SHORT, GREP_LONG)
    };
    let (opts, mut operands) = getopt(words, short, long);
    if has(&opts, &["--files", "--type-list"]) {
        return None;
    }
    if !has(&opts, &["-e", "-f", "--regexp", "--file"]) && !operands.is_empty() {
        operands.remove(0);
    }
    Some((operands, vec![(None, None)]))
}

/// The programs that search files or whole directories alike.
pub(super) const SEARCHERS: [&str; 4] = ["grep", "egrep", "fgrep", "rg"];

/// What the program `prog` reads given `args`; `None` when it reads nothing
/// its arguments tell.
pub(super) fn program(prog: &str, args: &[String]) -> Option<Reads> {
    match prog {
        "cat" => Some((getopt(args, "", &[]).1, vec![(None, None)])),
        "head" | "tail" => Some(head_tail(args, prog == "tail")),
        "sed" | "gsed" => sed(args),
        "awk" | "gawk" | "mawk" | "nawk" => awk(args),
        _ if SEARCHERS.contains(&prog) => search(args, prog == "rg"),
        _ => None,
    }
}

// Text that cannot name a reader is not split: shlex dominates the cost.
const READER: &str = r"\b(?:cat|head|tail|g?sed|[gmn]?awk|[ef]?grep|rg)\b";
static READER_RX: LazyLock<Regex> = LazyLock::new(|| re(READER));
static READER_OR_CD: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"{READER}|\bcd\b")));

/// Every file a shell command reads, as far as its text shows; relative
/// paths resolve against `cwd`.
pub fn shell_reads(cmd: &str, cwd: Option<&RecordedPath>, env: &impl Env) -> Vec<Read> {
    let mut out = Vec::new();
    if !READER_RX.is_match(cmd) {
        return out;
    }
    let resolve = |path: &str, here: Option<&RecordedPath>| {
        RecordedPath::read_in_shell(&known(path, env)?, here)
    };
    let mut cwds: HashMap<Vec<usize>, Option<RecordedPath>> =
        HashMap::from([(Vec::new(), cwd.cloned())]);
    for seg in split_commands(cmd) {
        if seg.inputs.is_empty() && !READER_OR_CD.is_match(&seg.text) {
            continue;
        }
        let here = (0..=seg.scope.len())
            .rev()
            .find_map(|k| cwds.get(&seg.scope[..k]))
            .cloned()
            .flatten();
        let Some(all) = shlex::split(&seg.text) else {
            continue;
        };
        let words = command_words(&all);
        let Some(first) = words.first() else {
            continue;
        };
        let prog = first.rsplit('/').next().unwrap_or(first);
        if prog == "cd" {
            let target = words[1..]
                .iter()
                .find(|w| !w.starts_with('-'))
                .map_or("~", String::as_str);
            cwds.insert(seg.scope.clone(), resolve(target, here.as_ref()));
            continue;
        }
        let searching = SEARCHERS.contains(&prog);
        let Some((files, ranges)) = program(prog, &words[1..]) else {
            continue;
        };
        for f in files.iter().chain(&seg.inputs) {
            let Some(path) = resolve(f, here.as_ref()) else {
                continue;
            };
            if searching && !is_file(&path) {
                continue;
            }
            out.extend(ranges.iter().map(|&(start, end)| Read {
                path: path.clone(),
                start,
                end,
                via: prog.to_owned(),
            }));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::paths::tests::{env, rec};

    type Row = (&'static str, Option<i64>, Option<i64>);

    fn reads(cmd: &str) -> Vec<(String, Option<i64>, Option<i64>)> {
        reads_in("/w", cmd)
    }

    fn reads_in(cwd: &str, cmd: &str) -> Vec<(String, Option<i64>, Option<i64>)> {
        shell_reads(cmd, Some(&rec(cwd)), &env(&[("HOME", "/home/u")]))
            .into_iter()
            .map(|r| (r.path.to_string(), r.start, r.end))
            .collect()
    }

    #[rstest]
    #[case("cat a", &["D:/w/a"])]
    #[case("cat /c/x/a", &["C:/x/a"])]
    #[case(r#"cat "C:\x\a""#, &["C:/x/a"])]
    #[case(r"cat C:\\x\\a", &["C:/x/a"])]
    #[case::backslashes_lost(r"cat C:\x\a", &[])]
    #[case("cd /c/x && cat a", &["C:/x/a"])]
    #[case::own_mounts("cat /tmp/a", &["/tmp/a"])]
    fn a_posix_shell_on_windows(#[case] cmd: &str, #[case] want: &[&str]) {
        let got: Vec<String> = reads_in(r"D:\w", cmd).into_iter().map(|r| r.0).collect();
        assert_eq!(got, want);
    }

    #[rstest]
    #[case("cat a b", &[("/w/a", None, None), ("/w/b", None, None)])]
    #[case("head -20 a", &[("/w/a", Some(1), Some(20))])]
    #[case("head --lines=5 a", &[("/w/a", Some(1), Some(5))])]
    #[case("tail -n 7 a", &[("/w/a", Some(-7), None)])]
    #[case("tail -n +5 a", &[("/w/a", Some(5), None)])]
    #[case("sed -n '3,9p' a", &[("/w/a", Some(3), Some(9))])]
    #[case(r"sed -n 4,\$p a", &[("/w/a", Some(4), None)])]
    #[case("sed 's/x/y/' a", &[("/w/a", None, None)])]
    #[case::sed_in_place_writes("sed -i 's/x/y/' a", &[])]
    #[case("awk 'NR>=3 && NR<=9' a", &[("/w/a", Some(3), Some(9))])]
    #[case("awk 'NR==2,NR==4 {print}' a", &[("/w/a", Some(2), Some(4))])]
    #[case("awk -F: '{print $1}' a", &[("/w/a", None, None)])]
    #[case("grep -n -e x a.txt b.txt", &[("/w/a.txt", None, None), ("/w/b.txt", None, None)])]
    #[case::recursive_grep_names_no_file("grep -rn x src", &[])]
    #[case("rg -g '*.py' -n foo src/x.py", &[("/w/src/x.py", None, None)])]
    #[case("grep '>' a.txt", &[("/w/a.txt", None, None)])]
    #[case("cat a 2>&1 >out.txt", &[("/w/a", None, None)])]
    #[case("wc -l < a.txt; head < b.txt", &[("/w/b.txt", Some(1), Some(10))])]
    #[case("cat ~/x", &[("/home/u/x", None, None)])]
    #[case::unexpanded("cat $HOME/x *.md", &[])]
    #[case("FOO=1 rtk proxy cat a", &[("/w/a", None, None)])]
    #[case("cat a # cat b", &[("/w/a", None, None)])]
    #[case("cat 'unterminated", &[])]
    #[case("ls | xargs cat", &[])]
    #[case("echo 'cat a; cat b'", &[])]
    #[case::subshell_cd("(cd d && cat a); cat b", &[("/w/d/a", None, None), ("/w/b", None, None)])]
    #[case::cd_persists("cd d && cat a\ncat b", &[("/w/d/a", None, None), ("/w/d/b", None, None)])]
    #[case::heredoc_is_data("cat > out.md <<'EOF'\ncat secret\nEOF\nhead -3 a", &[("/w/a", Some(1), Some(3))])]
    fn shell_reads_cases(#[case] cmd: &str, #[case] want: &[Row]) {
        let want: Vec<_> = want.iter().map(|&(p, s, e)| (p.to_owned(), s, e)).collect();
        assert_eq!(reads(cmd), want);
    }

    #[test]
    fn shell_relative_path_needs_a_cwd() {
        let got = shell_reads("cat a /abs/b", None, &env(&[]));
        assert_eq!(
            got,
            [Read {
                path: rec("/abs/b"),
                start: None,
                end: None,
                via: "cat".into(),
            }]
        );
    }

    #[rstest]
    #[case("cat <<EOF", Some("EOF"))]
    #[case("cat <<- 'END'", Some("END"))]
    #[case("cat <<\"a.b-c\" x", Some("a.b-c"))]
    #[case::here_string("cat <<<EOF", None)]
    #[case::unclosed_quote("cat <<'EOF", None)]
    #[case::second_operator("x <<<y <<Z", Some("Z"))]
    fn heredoc_delimiter(#[case] line: &str, #[case] want: Option<&str>) {
        assert_eq!(heredoc_end(line), want);
    }

    /// The `shlex` crate splits POSIX quoting and escapes for every form
    /// segment text can take.
    #[rstest]
    #[case("cat a 'b c' \"d e\"", &["cat", "a", "b c", "d e"])]
    #[case(r#"a"b c"d"#, &["ab cd"])]
    #[case(r"a\ b", &["a b"])]
    #[case(r#""x\"y""#, &["x\"y"])]
    #[case(r#""x\qy""#, &[r"x\qy"])]
    #[case("a ''", &["a", ""])]
    #[case("a#b", &["a#b"])]
    fn shlex_splits_words(#[case] text: &str, #[case] want: &[&str]) {
        assert_eq!(shlex::split(text).unwrap(), want);
    }

    #[rstest]
    #[case("'a")]
    #[case("\"a")]
    #[case("a\\")]
    fn shlex_rejects_unclosed_quotes_and_escapes(#[case] text: &str) {
        assert_eq!(shlex::split(text), None);
    }
}

//! The files a PowerShell command reads, as far as its text shows.
//!
//! Only these forms count:
//!
//! ```text
//! Get-Content FILE...                          whole file; also gc, cat, type
//!   -TotalCount N (-Head, -First)              1-N
//!   -Tail N (-Last)                            start -N (the last N)
//!   | Select-Object -Skip S -First N           S+1 to S+N, of one file
//!   | Select-Object -Last N                    start -N
//! Select-String PATTERN FILE...                whole file, only for paths
//!                                              that are files; also sls
//! a program `shell_reads` knows                as it reads it there
//! ```
//!
//! Commands split on unquoted `;`, `&`, `&&`, `||`, `|`, newlines,
//! parentheses and braces. `Set-Location DIR` moves the directory later
//! relative paths resolve against. `\` is an ordinary character and the
//! backtick escapes. Parameter names are known by any prefix of them.
//!
//! Skipped rather than guessed: what [`shell_reads`] skips, and values that
//! come from a variable or an expression.
//!
//! [`shell_reads`]: super::shell_reads

use std::sync::LazyLock;

use regex::Regex;

use super::shell::{SEARCHERS, is_file, program};
use super::{Range, Read, digits, resolve};
use crate::paths::{Env, RecordedPath};

/// One command: its words, each the items of a comma-separated list.
type Command = Vec<Vec<String>>;

/// Words, commands and pipelines accumulate here while the text is walked.
#[derive(Default)]
struct Splitter {
    out: Vec<Vec<Command>>,
    pipeline: Vec<Command>,
    command: Command,
    word: Option<String>,
    /// The next word is another item of the last one's list.
    listed: bool,
    /// The next word is where a redirection goes.
    redirected: bool,
}

impl Splitter {
    fn push(&mut self, c: char) {
        self.word.get_or_insert_default().push(c);
    }

    fn end_word(&mut self) {
        let Some(word) = self.word.take() else {
            return;
        };
        if std::mem::take(&mut self.redirected) {
            return;
        }
        match self.command.last_mut() {
            Some(list) if self.listed => list.push(word),
            _ => self.command.push(vec![word]),
        }
        self.listed = false;
    }

    fn end_command(&mut self) {
        self.end_word();
        self.listed = false;
        self.redirected = false;
        self.pipeline.push(std::mem::take(&mut self.command));
    }

    fn end_pipeline(&mut self) {
        self.end_command();
        self.out.push(std::mem::take(&mut self.pipeline));
    }
}

/// The index past the first `close` at or after `i`, else the end.
fn past(cs: &[char], i: usize, close: &[char]) -> usize {
    (i..cs.len())
        .find(|&k| cs[k..].starts_with(close))
        .map_or(cs.len(), |k| k + close.len())
}

/// The pipelines of `cmd`, each its commands in order.
fn pipelines(cmd: &str) -> Vec<Vec<Command>> {
    let cs: Vec<char> = cmd.chars().collect();
    let mut s = Splitter::default();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        let next = cs.get(i + 1).copied();
        i += 1;
        match c {
            '\'' | '"' => {
                s.word.get_or_insert_default();
                while let Some(&q) = cs.get(i) {
                    i += 1;
                    match (q == c, cs.get(i)) {
                        // A doubled quote is one of the string's own.
                        (true, Some(&again)) if again == c => i += 1,
                        (true, _) => break,
                        (false, Some(&escaped)) if q == '`' && c == '"' => {
                            s.push(escaped);
                            i += 1;
                            continue;
                        }
                        _ => {}
                    }
                    s.push(q);
                }
            }
            '@' if matches!(next, Some('\'' | '"')) && s.word.is_none() => {
                let quote = cs[i];
                i = past(&cs, i, &['\n', quote, '@']);
                s.word = Some("$".to_owned());
            }
            '`' => {
                i += 1;
                match next {
                    // A line continued on the next.
                    Some('\n') => s.end_word(),
                    Some('\r') if cs.get(i) == Some(&'\n') => {
                        s.end_word();
                        i += 1;
                    }
                    Some(escaped) => s.push(escaped),
                    None => {}
                }
            }
            '<' if next == Some('#') => i = past(&cs, i, &['#', '>']),
            '#' if s.word.is_none() => {
                i = past(&cs, i, &['\n']);
                s.end_pipeline();
            }
            '>' => {
                // A leading stream, as in `2>`, is part of the redirection.
                if matches!(
                    s.word.as_deref(),
                    Some("*" | "1" | "2" | "3" | "4" | "5" | "6")
                ) {
                    s.word = None;
                }
                s.end_word();
                if next == Some('>') {
                    i += 1;
                }
                if cs.get(i) == Some(&'&') {
                    i += 2;
                } else {
                    s.redirected = true;
                }
            }
            ',' => {
                s.end_word();
                s.listed = !s.command.is_empty();
            }
            '|' if next == Some('|') => {
                s.end_pipeline();
                i += 1;
            }
            '|' => s.end_command(),
            ';' | '&' | '\n' | '(' | ')' | '{' | '}' => s.end_pipeline(),
            _ if c.is_whitespace() => s.end_word(),
            _ => s.push(c),
        }
    }
    s.end_pipeline();
    s.out
}

/// A cmdlet's parameters that take a value, aliases included, as
/// `(name, what it is)`.
type Parameters = &'static [(&'static str, &'static str)];

const GET_CONTENT: Parameters = &[
    ("path", "path"),
    ("literalpath", "path"),
    ("pspath", "path"),
    ("totalcount", "first"),
    ("head", "first"),
    ("first", "first"),
    ("tail", "last"),
    ("last", "last"),
    ("readcount", ""),
    ("encoding", ""),
    ("delimiter", ""),
    ("filter", ""),
    ("include", ""),
    ("exclude", ""),
    ("stream", ""),
    ("credential", ""),
];
const SELECT_STRING: Parameters = &[
    ("path", "path"),
    ("literalpath", "path"),
    ("pspath", "path"),
    ("pattern", "pattern"),
    ("encoding", ""),
    ("context", ""),
    ("culture", ""),
    ("include", ""),
    ("exclude", ""),
    ("inputobject", ""),
];
const SELECT_OBJECT: Parameters = &[
    ("first", "first"),
    ("last", "last"),
    ("skip", "skip"),
    ("property", ""),
    ("expandproperty", ""),
    ("excludeproperty", ""),
    ("index", ""),
    ("skiplast", ""),
];
const SET_LOCATION: Parameters = &[
    ("path", "path"),
    ("literalpath", "path"),
    ("pspath", "path"),
    ("stackname", ""),
];
/// The ones every cmdlet has.
const COMMON: Parameters = &[
    ("erroraction", ""),
    ("ea", ""),
    ("errorvariable", ""),
    ("ev", ""),
    ("informationaction", ""),
    ("infa", ""),
    ("informationvariable", ""),
    ("iv", ""),
    ("outbuffer", ""),
    ("ob", ""),
    ("outvariable", ""),
    ("ov", ""),
    ("pipelinevariable", ""),
    ("pv", ""),
    ("progressaction", ""),
    ("proga", ""),
    ("warningaction", ""),
    ("wa", ""),
    ("warningvariable", ""),
    ("wv", ""),
];

/// The arguments of one cmdlet call.
struct Arguments {
    /// Each value given by name, by what its parameter is.
    named: Vec<(&'static str, Vec<String>)>,
    /// The rest, in order.
    placed: Vec<Vec<String>>,
}

impl Arguments {
    /// `words` read against a cmdlet's `parameters`; one it does not list is
    /// taken as a switch.
    fn new(words: &[Vec<String>], parameters: Parameters) -> Self {
        let mut named = Vec::new();
        let mut placed = Vec::new();
        let mut words = words.iter();
        while let Some(word) = words.next() {
            let Some(name) = word[0].strip_prefix('-').filter(|n| !n.is_empty()) else {
                placed.push(word.clone());
                continue;
            };
            let (name, inline) = match name.split_once(':') {
                Some((name, value)) => (name, Some(value)),
                None => (name, None),
            };
            let name = name.to_ascii_lowercase();
            let mut known = parameters.iter().chain(COMMON);
            let exact = known.clone().find(|(p, _)| *p == name);
            let Some(&(_, what)) = exact.or_else(|| known.find(|(p, _)| p.starts_with(&name)))
            else {
                continue;
            };
            let value = match inline.filter(|v| !v.is_empty()) {
                Some(value) => std::iter::once(value.to_owned())
                    .chain(word[1..].iter().cloned())
                    .collect(),
                None => words.next().cloned().unwrap_or_default(),
            };
            named.push((what, value));
        }
        Self { named, placed }
    }

    fn has(&self, what: &str) -> bool {
        self.named.iter().any(|(n, _)| *n == what)
    }

    /// The count given for `what`; `None` when there is none or it is not
    /// plain digits.
    fn count(&self, what: &str) -> Option<i64> {
        let (_, value) = self.named.iter().find(|(n, _)| *n == what)?;
        digits(value.first()?)
    }

    /// Every value given for a path, by name or by place.
    fn paths(self) -> Vec<String> {
        let named = self.named.into_iter().filter(|(n, _)| *n == "path");
        let named = named.map(|(_, value)| value);
        named.chain(self.placed).flatten().collect()
    }
}

/// The lines a `Get-Content` with these arguments gives.
fn lines_of(args: &Arguments) -> Range {
    match (args.count("first"), args.count("last")) {
        (Some(n), None) => (Some(1), Some(n)),
        (None, Some(n)) => (Some(-n), None),
        _ => (None, None),
    }
}

/// The lines of a whole file that `next`, the command it is piped into,
/// keeps.
fn kept_by(next: Option<&Command>) -> Range {
    let whole = (None, None);
    let Some((name, rest)) = next.and_then(|c| c.split_first()) else {
        return whole;
    };
    if !matches!(
        name[0].to_ascii_lowercase().as_str(),
        "select-object" | "select"
    ) {
        return whole;
    }
    let args = Arguments::new(rest, SELECT_OBJECT);
    match (args.count("skip"), args.count("first"), args.count("last")) {
        (None, None, Some(n)) => (Some(-n), None),
        (Some(s), None, None) if !args.has("first") => (Some(s.saturating_add(1)), None),
        (s, Some(n), None) if s.is_some() || !args.has("skip") => {
            let s = s.unwrap_or(0);
            (Some(s.saturating_add(1)), Some(s.saturating_add(n)))
        }
        _ => whole,
    }
}

// Text that cannot name a reader is not split.
static READER: LazyLock<Regex> = LazyLock::new(|| {
    let names = r"(?i)\b(?:get-content|gc|cat|type|select-string|sls|head|tail|g?sed|[gmn]?awk|[ef]?grep|rg)\b";
    Regex::new(names).unwrap_or_else(|e| unreachable!("constant pattern: {e}"))
});

/// Every file a PowerShell command reads, as far as its text shows; relative
/// paths resolve against `cwd`.
pub fn powershell_reads(cmd: &str, cwd: Option<&RecordedPath>, env: &impl Env) -> Vec<Read> {
    let mut out = Vec::new();
    if !READER.is_match(cmd) {
        return out;
    }
    let mut here = cwd.cloned();
    let mut left: Vec<Option<RecordedPath>> = Vec::new();
    for pipeline in pipelines(cmd) {
        for (i, command) in pipeline.iter().enumerate() {
            // `$x = command` keeps what the command gives.
            let command = match command.get(1) {
                Some(eq) if eq[0] == "=" => &command[2..],
                _ => command,
            };
            let Some((name, rest)) = command.split_first() else {
                continue;
            };
            let name = name[0].to_ascii_lowercase();
            let name = name.rsplit(['/', '\\']).next().unwrap_or(&name);
            let name = name.strip_suffix(".exe").unwrap_or(name);
            let (via, files, ranges) = match name {
                "set-location" | "cd" | "chdir" | "sl" | "push-location" | "pushd" => {
                    if name.starts_with("push") {
                        left.push(here.clone());
                    }
                    let to = Arguments::new(rest, SET_LOCATION).paths();
                    let to = to.first().map_or("~", String::as_str);
                    here = resolve(to, here.as_ref(), env);
                    continue;
                }
                "pop-location" | "popd" => {
                    here = left.pop().flatten();
                    continue;
                }
                "get-content" | "gc" | "cat" | "type" => {
                    let args = Arguments::new(rest, GET_CONTENT);
                    let mut range = lines_of(&args);
                    let counted = args.has("first") || args.has("last");
                    let files = args.paths();
                    if !counted && files.len() == 1 {
                        range = kept_by(pipeline.get(i + 1));
                    }
                    ("Get-Content", files, vec![range])
                }
                "select-string" | "sls" => {
                    let mut args = Arguments::new(rest, SELECT_STRING);
                    if !args.has("pattern") && !args.placed.is_empty() {
                        args.placed.remove(0);
                    }
                    ("Select-String", args.paths(), vec![(None, None)])
                }
                _ => {
                    let words: Vec<String> = rest.iter().flatten().cloned().collect();
                    let Some((files, ranges)) = program(name, &words) else {
                        continue;
                    };
                    (name, files, ranges)
                }
            };
            let searching = via == "Select-String" || SEARCHERS.contains(&via);
            for file in files {
                let Some(path) = resolve(&file, here.as_ref(), env) else {
                    continue;
                };
                if searching && !is_file(&path) {
                    continue;
                }
                out.extend(ranges.iter().map(|&(start, end)| Read {
                    path: path.clone(),
                    start,
                    end,
                    via: via.to_owned(),
                }));
            }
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

    #[rstest]
    #[case(r"Get-Content C:\work\a.rs", &[("C:/work/a.rs", None, None)])]
    #[case::aliases(r"gc a; cat b; TYPE c", &[("C:/w/a", None, None), ("C:/w/b", None, None), ("C:/w/c", None, None)])]
    #[case::named("Get-Content -Raw -Path a -Encoding utf8", &[("C:/w/a", None, None)])]
    #[case::common("gc a -ea SilentlyContinue -WarningAction Ignore; cd v -ea 0; gc b", &[("C:/w/a", None, None), ("C:/w/v/b", None, None)])]
    #[case::prefix("gc -Lit a -Tot 5", &[("C:/w/a", Some(1), Some(5))])]
    #[case::inline("gc -Path:a -Tail:3", &[("C:/w/a", Some(-3), None)])]
    #[case::list("gc a, 'b c' ,d", &[("C:/w/a", None, None), ("C:/w/b c", None, None), ("C:/w/d", None, None)])]
    #[case::first("gc a | Select-Object -First 20", &[("C:/w/a", Some(1), Some(20))])]
    #[case::skip_first("gc a | select -Skip 10 -First 5", &[("C:/w/a", Some(11), Some(15))])]
    #[case::skip("gc a | select -Skip 10", &[("C:/w/a", Some(11), None)])]
    #[case::last("gc a | select -Last 5", &[("C:/w/a", Some(-5), None)])]
    #[case::computed("gc a | select -Skip $n -First 5", &[("C:/w/a", None, None)])]
    #[case::filtered_first("gc a | ? { $_ } | select -First 5", &[("C:/w/a", None, None)])]
    #[case::assigned("$x = gc a", &[("C:/w/a", None, None)])]
    #[case::in_parentheses("(Get-Content a).Count", &[("C:/w/a", None, None)])]
    #[case::moved(r"cd D:\v; gc a; cd ..\u; gc b", &[("D:/v/a", None, None), ("D:/u/b", None, None)])]
    #[case::pushed("pushd sub; gc a; popd; gc b", &[("C:/w/sub/a", None, None), ("C:/w/b", None, None)])]
    #[case::rooted(r"gc \v\a", &[("C:/v/a", None, None)])]
    #[case::share(r"gc \\srv\share\a", &[("//srv/share/a", None, None)])]
    #[case::home(r"gc ~/a", &[("C:/Users/u/a", None, None)])]
    #[case::quoted(r#"gc "C:\my dir\a""#, &[("C:/my dir/a", None, None)])]
    #[case::doubled_quote("gc 'it''s'", &[("C:/w/it's", None, None)])]
    #[case::continued("gc `\n  a", &[("C:/w/a", None, None)])]
    #[case::redirected("gc a 2>$null > out.txt; gc b 2>&1", &[("C:/w/a", None, None), ("C:/w/b", None, None)])]
    #[case::comments("gc a # gc b\n<# gc c #> gc d", &[("C:/w/a", None, None), ("C:/w/d", None, None)])]
    #[case::here_string("Set-Content x @'\ngc a\n'@\ngc b", &[("C:/w/b", None, None)])]
    #[case::variable("gc $f; gc \"$d\\a\"; gc $env:USERPROFILE\\x", &[])]
    #[case::wildcard("gc *.txt", &[])]
    #[case::search("sls foo a.txt, src", &[("C:/w/a.txt", None, None)])]
    #[case::search_named("Select-String -Path a.txt -Pattern foo", &[("C:/w/a.txt", None, None)])]
    #[case::search_piped("gc a | Select-String foo", &[("C:/w/a", None, None)])]
    #[case::program(r"rg -n foo src\x.py", &[("C:/w/src/x.py", None, None)])]
    #[case::called(r"& 'C:\bin\rg.exe' foo x.py", &[("C:/w/x.py", None, None)])]
    #[case::not_a_reader("Get-ChildItem a; Write-Output 'gc a'", &[])]
    fn powershell_reads_cases(#[case] cmd: &str, #[case] want: &[Row]) {
        let env = env(&[("HOME", r"C:\Users\u")]);
        let got: Vec<_> = powershell_reads(cmd, Some(&rec(r"C:\w")), &env)
            .into_iter()
            .map(|r| (r.path.to_string(), r.start, r.end))
            .collect();
        let want: Vec<_> = want.iter().map(|&(p, s, e)| (p.to_owned(), s, e)).collect();
        assert_eq!(got, want);
    }

    #[rstest]
    #[case("'")]
    #[case("\"`")]
    #[case("@'")]
    #[case("<#")]
    #[case("gc `")]
    #[case("gc a >")]
    #[case(", ,")]
    #[case("= =")]
    #[case("gc -")]
    #[case("gc a 2>&")]
    fn unfinished_text_is_read_as_far_as_it_goes(#[case] cmd: &str) {
        powershell_reads(&format!("gc a; {cmd}"), None, &env(&[]));
    }
}

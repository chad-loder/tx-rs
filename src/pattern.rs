//! Search patterns: tx's regex syntax compiled with the `regex` crate,
//! case-sensitive, with `^` and `$` anchoring each line.
//!
//! A verb keeps text that matches any of its includes, or every text when it
//! has none, and that matches none of its excludes.
//!
//! [`translate`] closes the gap between the two dialects. Features the `regex`
//! crate lacks (lookaround, backreferences, atomic groups, possessive
//! quantifiers, conditionals, the locale flag) fail with an error naming the
//! feature and the nearest pattern that works.
//!
//! Corpus trap: transcripts are JSON lines, so [`prefilter`] runs against
//! escaped text and must never drop a line the decoded text would match.

use std::fmt::Write as _;

use regex::{Regex, RegexBuilder};
use regex_syntax::hir::literal::{ExtractKind, Extractor};

use crate::encode::quote;
use crate::error::{Error, Result};

/// A pattern's leading inline flags, as in `(?i)`, and the rest of it.
#[must_use]
pub fn split_flags(pattern: &str) -> (&str, &str) {
    if let Some(rest) = pattern.strip_prefix("(?") {
        let n = rest.bytes().take_while(|c| b"aiLmsux".contains(c)).count();
        if n > 0 && rest.as_bytes().get(n) == Some(&b')') {
            return pattern.split_at(n + 3);
        }
    }
    ("", pattern)
}

/// `text` compiled as a regex, with `^` and `$` anchoring each line and `\A`
/// and `\z` the whole text, as grep matches. `word` puts the pattern between
/// `\b`, after any leading flags.
///
/// # Errors
///
/// [`Error::Usage`] for a pattern that uses a feature the `regex` crate lacks,
/// or that is not a valid regex.
pub fn compile(text: &str, word: bool) -> Result<Regex> {
    let wrapped;
    let source = if word {
        let (flags, body) = split_flags(text);
        wrapped = format!(r"{flags}\b(?:{body})\b");
        &wrapped
    } else {
        text
    };
    let translated = rewrite(source, text)?;
    RegexBuilder::new(&translated)
        .multi_line(true)
        .build()
        .map_err(|e| {
            let msg = e.to_string();
            let problem = msg.lines().last().unwrap_or_default();
            let problem = problem.strip_prefix("error: ").unwrap_or(problem);
            Error::usage(format!(
                r"{}: not a valid regex ({problem}); escape special characters, as in \(",
                quote(text)
            ))
        })
}

/// `pattern` rewritten from tx's regex syntax into `regex` crate syntax.
///
/// - `\Z` becomes `\z`: both match only at the very end of the text.
/// - A leading `(?a)` makes `\w \d \s \b` and their negations ASCII-only.
/// - `\<` and `\>` stay literal; the `regex` crate reads them as word
///   boundaries.
/// - `{,n}` repeats zero to `n` times and `{}` any number of times; a `{` that
///   starts no repetition is a literal.
/// - `[`, `&` and `~` inside a class are literals, never nested classes or set
///   operations.
/// - `(?#...)` comments are dropped.
///
/// # Errors
///
/// [`Error::Usage`] naming the feature and its replacement for lookaround,
/// backreferences, atomic groups, possessive quantifiers, conditional groups
/// and the `(?L)` flag.
pub fn translate(pattern: &str) -> Result<String> {
    rewrite(pattern, pattern)
}

/// [`translate`] of `pattern`, with errors naming `shown`.
fn rewrite(pattern: &str, shown: &str) -> Result<String> {
    let fail =
        |problem: &str, fix: &str| Error::usage(format!("{}: {problem}; {fix}", quote(shown)));
    let (flags, body) = split_flags(pattern);
    let letters = flags
        .strip_prefix("(?")
        .and_then(|f| f.strip_suffix(')'))
        .unwrap_or_default();
    if letters.contains('L') {
        return Err(fail(
            "the (?L) locale flag is not supported",
            "drop it, or use (?a) for ASCII-only matching",
        ));
    }
    let ascii = letters.contains('a');
    let verbose = letters.contains('x');
    let mut out = String::with_capacity(pattern.len() + 8);
    let kept: String = letters
        .chars()
        .filter(|c| !matches!(c, 'a' | 'u'))
        .collect();
    if !kept.is_empty() {
        let _ = write!(out, "(?{kept})");
    }

    // Inside a class, the byte offset where its members start: a `]` there is a member.
    let mut class: Option<usize> = None;
    // Whether the last token was a quantifier, so a `+` after it makes it possessive.
    let mut quantified = false;
    let mut i = 0;
    while let Some(c) = body[i..].chars().next() {
        let at = i;
        i += c.len_utf8();
        if c == '\\' {
            let Some(e) = body[i..].chars().next() else {
                out.push('\\');
                break;
            };
            i += e.len_utf8();
            quantified = false;
            if !push_escape(&mut out, e, class.is_some(), ascii) {
                return Err(fail(
                    &format!(r"backreference \{e} is not supported"),
                    "repeat the group's pattern instead of a backreference",
                ));
            }
            continue;
        }
        if let Some(start) = class {
            if c == ']' && at > start {
                class = None;
            }
            push_member(&mut out, c, verbose);
            continue;
        }
        if verbose && c.is_whitespace() {
            out.push(c);
            continue;
        }
        let was_quantified = std::mem::replace(&mut quantified, false);
        match c {
            '[' => class = Some(i + usize::from(body[i..].starts_with('^'))),
            '(' => {
                let rest = &body[at..];
                if let Some((problem, fix)) = unsupported_group(rest) {
                    return Err(fail(problem, fix));
                }
                if rest.starts_with("(?#") {
                    i = rest.find(')').map_or(body.len(), |n| at + n + 1);
                    continue;
                }
            }
            '+' if was_quantified => {
                return Err(fail(
                    "possessive quantifiers are not supported",
                    "drop the trailing + instead",
                ));
            }
            '*' | '+' | '?' => quantified = true,
            '{' => {
                if let Some((len, counts)) = repetition(&body[i..]) {
                    out.push_str(&counts);
                    i += len;
                    quantified = true;
                } else {
                    out.push_str(r"\{");
                }
                continue;
            }
            '}' => out.push('\\'),
            '#' if verbose => {
                let end = body[at..].find('\n').map_or(body.len(), |n| at + n);
                out.push_str(&body[at..end]);
                i = end;
                continue;
            }
            _ => {}
        }
        out.push(c);
    }
    Ok(out)
}

/// Pushes the `regex` crate form of the escape `\e`; false for a
/// backreference, which has none.
fn push_escape(out: &mut String, e: char, in_class: bool, ascii: bool) -> bool {
    match (e, in_class) {
        ('1'..='9', false) => return false,
        ('Z', false) => out.push_str(r"\z"),
        ('<' | '>', _) => out.push(e),
        _ => {
            if let Some(s) = ascii.then(|| ascii_class(e, in_class)).flatten() {
                out.push_str(s);
            } else {
                out.push('\\');
                out.push(e);
            }
        }
    }
    true
}

/// Pushes `c`, a member of a class, as a literal wherever tx's syntax reads
/// one.
/// The `regex` crate ignores whitespace in a verbose class and reads `[`, `&`
/// and `~` as nested classes and set operations.
fn push_member(out: &mut String, c: char, verbose: bool) {
    if verbose && c.is_whitespace() {
        let _ = write!(out, r"\x{{{:X}}}", u32::from(c));
        return;
    }
    if matches!(c, '[' | '&' | '~') {
        out.push('\\');
    }
    out.push(c);
}

/// The problem and the fix for a group syntax the `regex` crate lacks, at the
/// start of `rest`.
fn unsupported_group(rest: &str) -> Option<(&'static str, &'static str)> {
    const GROUPS: [(&str, &str, &str); 7] = [
        (
            "(?=",
            "lookahead is not supported",
            "match the text itself in a plain group instead of a lookahead",
        ),
        (
            "(?!",
            "negative lookahead is not supported",
            "use --exclude-* or a second search instead of a negative lookahead",
        ),
        (
            "(?<=",
            "lookbehind is not supported",
            "use a plain group instead of a lookbehind",
        ),
        (
            "(?<!",
            "negative lookbehind is not supported",
            "use --exclude-* or a second search instead of a negative lookbehind",
        ),
        (
            "(?P=",
            "backreferences are not supported",
            "repeat the group's pattern instead of a backreference",
        ),
        (
            "(?>",
            "atomic groups are not supported",
            "use a plain group (?:...) instead",
        ),
        (
            "(?(",
            "conditional groups are not supported",
            "use a second search instead of a conditional",
        ),
    ];
    // A flag group past the start is an error; the `regex` crate applies it
    // to the rest, so `caddy(?i)` would quietly stay case-sensitive.
    if !split_flags(rest).0.is_empty() {
        return Some((
            "global flags not at the start of the expression",
            "move them to the start, or scope them as (?i:...)",
        ));
    }
    GROUPS
        .iter()
        .find(|(open, _, _)| rest.starts_with(open))
        .map(|&(_, problem, fix)| (problem, fix))
}

/// The length of a repetition `{m,n}` after its `{`, and the same
/// repetition in `regex` crate syntax. None when the `{` is a literal.
fn repetition(rest: &str) -> Option<(usize, String)> {
    let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
    let lo = &rest[..digits(rest)];
    let after = &rest[lo.len()..];
    let (hi, comma) = match after.strip_prefix(',') {
        Some(tail) => (Some(&tail[..digits(tail)]), 1),
        None => (None, 0),
    };
    let len = lo.len() + comma + hi.map_or(0, str::len);
    if !rest[len..].starts_with('}') {
        return None;
    }
    let lo = if lo.is_empty() { "0" } else { lo };
    let counts = match hi {
        Some(hi) => format!("{{{lo},{hi}}}"),
        None if len == 0 => "{0,}".to_owned(),
        None => format!("{{{lo}}}"),
    };
    Some((len + 1, counts))
}

/// The ASCII-only form of `\e` under the `(?a)` flag, inside a class or
/// outside one. None when `e` has no Unicode meaning to narrow.
fn ascii_class(e: char, in_class: bool) -> Option<&'static str> {
    Some(match (e, in_class) {
        ('w', true) => "0-9A-Za-z_",
        ('d', true) => "0-9",
        ('s', true) => r"\t\n\x0B\x0C\r\x20",
        ('w', false) => "[0-9A-Za-z_]",
        ('d', false) => "[0-9]",
        ('s', false) => r"[\t\n\x0B\x0C\r\x20]",
        ('W', _) => "[^0-9A-Za-z_]",
        ('D', _) => "[^0-9]",
        ('S', _) => r"[^\t\n\x0B\x0C\r\x20]",
        ('b', false) => r"(?-u:\b)",
        ('B', false) => r"(?-u:\B)",
        _ => return None,
    })
}

/// One verb's includes and excludes.
#[derive(Debug, Clone, Default)]
pub struct Patterns {
    /// Text must match one of these, when there are any.
    pub includes: Vec<Regex>,
    /// Text must match none of these.
    pub excludes: Vec<Regex>,
}

impl Patterns {
    /// Whether `text` matches an include, or there are none, and no exclude.
    #[must_use]
    pub fn keeps(&self, text: &str) -> bool {
        if !self.includes.is_empty() && !self.includes.iter().any(|p| p.is_match(text)) {
            return false;
        }
        !self.excludes.iter().any(|p| p.is_match(text))
    }
}

/// ASCII-lowercased literals, at least one of which must appear in any line
/// whose decoded text can match. None when the pattern is too rich for that.
///
/// The speed of this tool comes from skipping JSON parsing for text that
/// cannot match, so this test must not have false negatives. The literals
/// are the prefixes every match starts with, as `regex-syntax` extracts them:
/// `git\s+push` gives `git`, `(?i)(deploy|rollback)` gives `deploy` and
/// `rollback`. A pattern a match can start anywhere in, such as `.*x`, has
/// none, and everything gets parsed: slower, never wrong.
///
/// The test folds ASCII case whatever the pattern's flags, so it finds a
/// superset of the lines the regex matches. JSON escaping never rewrites an
/// ASCII literal without `"`, `\` or a control character, so one present in
/// the decoded text is present in the raw line too. Non-ASCII text may be
/// written as `\uXXXX`, so a literal holding any gets no prefilter, except
/// the Kelvin sign and long s that case folding adds beside `k` and `s`.
/// ASCII lowercasing keeps the length, so offsets into a lowered copy still
/// address the same lines.
#[must_use]
pub fn prefilter(pattern: &str) -> Option<Vec<Vec<u8>>> {
    let translated = translate(pattern).ok()?;
    let hir = regex_syntax::ParserBuilder::new()
        .multi_line(true)
        .build()
        .parse(&translated)
        .ok()?;
    let seq = Extractor::new().kind(ExtractKind::Prefix).extract(&hir);
    let mut out: Vec<Vec<u8>> = Vec::new();
    for lit in seq.literals()? {
        let b = lit.as_bytes();
        if FOLDED_IN
            .iter()
            .any(|f| b.windows(f.len()).any(|w| w == *f))
        {
            continue;
        }
        if b.is_empty()
            || b.iter()
                .any(|&c| !c.is_ascii() || c == b'"' || c == b'\\' || c < 0x20)
        {
            return None;
        }
        let lower = b.to_ascii_lowercase();
        if !out.contains(&lower) {
            out.push(lower);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The non-ASCII letters Unicode case folding joins to ASCII ones, in UTF-8:
/// KELVIN SIGN with `k`, LATIN SMALL LETTER LONG S with `s`. A literal
/// holding one always comes with its ASCII spelling.
const FOLDED_IN: [&[u8]; 2] = ["\u{212A}".as_bytes(), "\u{17F}".as_bytes()];

/// Literals covering every include in `patterns`; None if any has none.
///
/// Excludes only remove lines, so they never take part.
#[must_use]
pub fn prefilter_all<S: AsRef<str>>(patterns: &[S]) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    for p in patterns {
        out.extend(prefilter(p.as_ref())?);
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// The texts `heard` and `ran` search in these tests, by line number.
    const TEXTS: [&str; 6] = [
        "Deploy the Caddy config",
        r#"she said "ship it" twice"#,
        "ÉTÉ is summer",
        "CAT notes.txt",
        "cd w && cat notes.txt",
        "cd w\ncat notes.txt",
    ];

    /// The line numbers among `lines` whose text `pattern` matches.
    fn matching(pattern: &str, word: bool, lines: std::ops::RangeInclusive<usize>) -> Vec<usize> {
        let rx = compile(pattern, word).unwrap();
        lines.filter(|&n| rx.is_match(TEXTS[n - 1])).collect()
    }

    fn usage(pattern: &str) -> String {
        match compile(pattern, false) {
            Err(Error::Usage(msg)) => msg,
            other => panic!("{pattern}: {other:?}"),
        }
    }

    #[rstest]
    #[case::sensitive_by_default("heard", "caddy", &[])]
    #[case::exact_case("heard", "Caddy", &[1])]
    #[case::inline_flag_folds("heard", "(?i)caddy", &[1])]
    #[case::scoped_flag("heard", "(?i:CADDY) config", &[1])]
    #[case::ran_sensitive("ran", "cat", &[5, 6])]
    #[case::ran_folded_and_anchored("ran", "(?i)^cat", &[4, 6])]
    #[case::double_quotes("heard", r#""ship it""#, &[2])]
    #[case::non_ascii_capitals("heard", "ÉTÉ", &[3])]
    #[case::non_ascii_case_kept("heard", "été", &[])]
    #[case::non_ascii_folded("heard", "(?i)été", &[3])]
    #[case::verbose("heard", r"(?x) Caddy \s config", &[1])]
    #[case::caret_anchors_each_line("ran", "^cat", &[6])]
    #[case::dollar_anchors_each_line("ran", "notes.txt$", &[4, 5, 6])]
    #[case::backslash_a_anchors_the_text("ran", r"\Acat", &[])]
    #[case::backslash_a_at_the_start("ran", r"\Acd", &[5, 6])]
    #[case::dot_stays_on_one_line("ran", "w.cat", &[])]
    #[case::dotall_opts_in("ran", "(?s)w.cat", &[6])]
    fn matches(#[case] verb: &str, #[case] pattern: &str, #[case] lines: &[usize]) {
        let range = if verb == "heard" { 1..=3 } else { 4..=6 };
        assert_eq!(matching(pattern, false, range), lines);
    }

    #[test]
    fn word_keeps_leading_flags_first() {
        assert_eq!(matching("(?i)cat", true, 4..=6), [4, 5, 6]);
    }

    #[rstest]
    #[case("Caddy", Some(&[b"caddy" as &[u8]][..]))]
    #[case("[Cc]addy|nginx", Some(&[b"caddy" as &[u8], b"nginx"][..]))]
    #[case("(?i)Caddy", Some(&[b"caddy" as &[u8]][..]))]
    #[case("(?im)a|b", Some(&[b"a" as &[u8], b"b"][..]))]
    #[case("ÉTÉ", None)]
    #[case(r#""ship it""#, None)]
    #[case("(?x) cad dy", Some(&[b"caddy" as &[u8]][..]))]
    #[case::prefix_before_a_class("ca.dy", Some(&[b"ca" as &[u8]][..]))]
    #[case::group_alternation("(?i)(deploy|rollback)", Some(&[b"deploy" as &[u8], b"rollbac"][..]))]
    #[case::kelvin_folds_to_k("(?i)kit", Some(&[b"kit" as &[u8]][..]))]
    #[case::class_then_literal(r"git\s+push", Some(&[b"git" as &[u8]][..]))]
    #[case::bounded_gap(r"auditd.{0,80}(slow|lag)", Some(&[b"auditd" as &[u8]][..]))]
    #[case::escaped_newline(r"a\nb", None)]
    #[case::starts_anywhere(".*x", None)]
    #[case("a||b", None)]
    fn prefilter_literals(#[case] pattern: &str, #[case] want: Option<&[&[u8]]>) {
        let got = prefilter(pattern);
        let got: Option<Vec<&[u8]>> = got.as_ref().map(|v| v.iter().map(Vec::as_slice).collect());
        assert_eq!(got.as_deref(), want);
    }

    #[rstest]
    #[case(&["git", "gh|jq"], Some(&[b"git" as &[u8], b"gh", b"jq"][..]))]
    #[case(&["git", ".*t"], None)]
    #[case(&[], None)]
    fn prefilter_all_covers_every_include(
        #[case] includes: &[&str],
        #[case] want: Option<&[&[u8]]>,
    ) {
        let got = prefilter_all(includes);
        let got: Option<Vec<&[u8]>> = got.as_ref().map(|v| v.iter().map(Vec::as_slice).collect());
        assert_eq!(got.as_deref(), want);
    }

    #[rstest]
    #[case(&[], &[], "anything", true)]
    #[case(&["git"], &[], "git push", true)]
    #[case(&["git", "jq"], &[], "jq .", true)]
    #[case(&["git"], &[], "ls", false)]
    #[case(&["git"], &["push"], "git push", false)]
    #[case(&[], &["push"], "git push", false)]
    #[case(&[], &["push"], "git pull", true)]
    fn patterns_keep(
        #[case] includes: &[&str],
        #[case] excludes: &[&str],
        #[case] text: &str,
        #[case] kept: bool,
    ) {
        let all = |ps: &[&str]| ps.iter().map(|p| compile(p, false).unwrap()).collect();
        let p = Patterns {
            includes: all(includes),
            excludes: all(excludes),
        };
        assert_eq!(p.keeps(text), kept);
    }

    #[rstest]
    #[case::alternation_folded("(?i)foo|bar", "a BAR b", true)]
    #[case::word_boundaries(r"\bword\b", "a word.", true)]
    #[case::word_inside_word(r"\bword\b", "swordfish", false)]
    #[case::caret_line_start("^cmd", "x\ncmd y", true)]
    #[case::caret_mid_line("^cmd", "x cmd", false)]
    #[case::dot_star("a.*b", "a--b", true)]
    #[case::case_class("[Cc]addy", "caddy", true)]
    #[case::whitespace_run(r"foo\s+bar", "foo \t bar", true)]
    #[case::dollar_line_end("x$", "ax\nb", true)]
    #[case::bounded_capture(r"(?i)traefik.{0,160}(3\.[0-9]+)", "Traefik is v3.2", true)]
    #[case::backslash_z_end(r"txt\Z", "a.txt", true)]
    #[case::backslash_z_not_line_end(r"txt\Z", "a.txt\nb", false)]
    #[case::named_group(r"(?P<v>\d+)\.x", "12.x", true)]
    #[case::unicode_word(r"\w+", "été", true)]
    #[case::ascii_word(r"(?a)^\w+$", "été", false)]
    #[case::ascii_dot(r"(?a)é.", "éé", true)]
    #[case::ascii_class(r"(?a)[\w-]+x", "a-bx", true)]
    #[case::ascii_boundary(r"(?a)\bt", "ét", true)]
    #[case::unicode_flag("(?u)é", "é", true)]
    #[case::escaped_angle(r"\<b\>", "<b>", true)]
    #[case::open_upper_bound("ab{,2}c", "abbc", true)]
    #[case::empty_braces("ab{}c", "abbbc", true)]
    #[case::literal_brace("a{foo}", "a{foo}", true)]
    #[case::literal_close_brace("a}", "a}", true)]
    #[case::bracket_in_class("[[]x", "[x", true)]
    #[case::ampersands_in_class("[a&&b]", "&", true)]
    #[case::bracket_first_in_class("[]a]", "]", true)]
    #[case::comment_dropped("a(?#note)b", "ab", true)]
    #[case::verbose_class_space("(?x)a[ ]b", "a b", true)]
    #[case::verbose_comment("(?x)a # (?!x)\nb", "ab", true)]
    #[case::lazy("a+?b", "aab", true)]
    #[case::escaped_quote(r#"\"x\""#, r#""x""#, true)]
    fn agent_patterns(#[case] pattern: &str, #[case] text: &str, #[case] want: bool) {
        assert_eq!(
            compile(pattern, false).unwrap().is_match(text),
            want,
            "{pattern}"
        );
    }

    #[rstest]
    #[case::negative_lookahead(
        "foo(?!bar)",
        "'foo(?!bar)': negative lookahead is not supported; use --exclude-* or a second search instead of a negative lookahead"
    )]
    #[case::misplaced_flags(
        "caddy(?i)",
        "'caddy(?i)': global flags not at the start of the expression; move them to the start, or scope them as (?i:...)"
    )]
    #[case::lookahead(
        "foo(?=bar)",
        "'foo(?=bar)': lookahead is not supported; match the text itself in a plain group instead of a lookahead"
    )]
    #[case::lookbehind(
        "(?<=v)1",
        "'(?<=v)1': lookbehind is not supported; use a plain group instead of a lookbehind"
    )]
    #[case::negative_lookbehind(
        "(?<!v)1",
        "'(?<!v)1': negative lookbehind is not supported; use --exclude-* or a second search instead of a negative lookbehind"
    )]
    #[case::backreference(
        r"(a)\1",
        r"'(a)\\1': backreference \1 is not supported; repeat the group's pattern instead of a backreference"
    )]
    #[case::named_backreference(
        "(?P<x>a)(?P=x)",
        "'(?P<x>a)(?P=x)': backreferences are not supported; repeat the group's pattern instead of a backreference"
    )]
    #[case::atomic(
        "(?>ab)c",
        "'(?>ab)c': atomic groups are not supported; use a plain group (?:...) instead"
    )]
    #[case::possessive(
        "a++b",
        "'a++b': possessive quantifiers are not supported; drop the trailing + instead"
    )]
    #[case::possessive_counted(
        "a{2}+b",
        "'a{2}+b': possessive quantifiers are not supported; drop the trailing + instead"
    )]
    #[case::conditional(
        "(a)?(?(1)b|c)",
        "'(a)?(?(1)b|c)': conditional groups are not supported; use a second search instead of a conditional"
    )]
    #[case::locale(
        "(?L)a",
        "'(?L)a': the (?L) locale flag is not supported; drop it, or use (?a) for ASCII-only matching"
    )]
    #[case::invalid(
        "caddy(",
        r"'caddy(': not a valid regex (unclosed group); escape special characters, as in \("
    )]
    fn rejected(#[case] pattern: &str, #[case] want: &str) {
        assert_eq!(usage(pattern), want);
    }

    #[test]
    fn rejected_word_names_the_pattern_as_given() {
        let err = compile("a(?!b)", true).unwrap_err().to_string();
        assert!(err.starts_with("'a(?!b)': "), "{err}");
    }

    #[rstest]
    #[case::plain("abc", "'abc'")]
    #[case::single_quote("it's", r#""it's""#)]
    #[case::both_quotes(r#"it's "x""#, r#"'it\'s "x"'"#)]
    #[case::controls("a\tb\n\x07", r"'a\tb\n\x07'")]
    #[case::non_ascii("été", "'été'")]
    #[case::separator("a\u{a0}b\u{2028}", r"'a\xa0b\u2028'")]
    fn quote_escapes(#[case] s: &str, #[case] want: &str) {
        assert_eq!(quote(s), want);
    }
}

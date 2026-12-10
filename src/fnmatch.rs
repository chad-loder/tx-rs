//! Case-sensitive shell wildcards over a whole name, as `--tool` and
//! `records KIND` match tool and kind names.

use regex::Regex;

use crate::error::{Error, Result};

/// `pattern` as a regex matching whole names: `*` any run, `?` one
/// character, `[seq]` and `[!seq]` a character in or out of `seq`. A `[`
/// with no closing `]` is a literal.
///
/// # Errors
///
/// A pattern whose regex exceeds the `regex` crate's size limit.
pub fn compile(pattern: &str) -> Result<Regex> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::from("(?s)^");
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match c {
            '*' => {
                if !out.ends_with(".*") {
                    out.push_str(".*");
                }
            }
            '?' => out.push('.'),
            '[' => match class_end(&chars, i) {
                Some(end) => {
                    push_class(&mut out, &chars[i..end]);
                    i = end + 1;
                }
                None => out.push_str(r"\["),
            },
            c => out.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    out.push_str(r"\z");
    Regex::new(&out).map_err(|e| Error::usage(format!("{pattern}: {e}")))
}

/// Where the `]` closing a class that opens before `start` is. A leading
/// `!`, and then a leading `]`, are part of the class, not its end.
fn class_end(chars: &[char], start: usize) -> Option<usize> {
    let mut j = start;
    if chars.get(j) == Some(&'!') {
        j += 1;
    }
    if chars.get(j) == Some(&']') {
        j += 1;
    }
    (j..chars.len()).find(|&k| chars[k] == ']')
}

/// The class `[body]` in `regex` syntax: `!` first negates, `a-z` is a
/// range, and every other character stands for itself.
fn push_class(out: &mut String, body: &[char]) {
    let (negate, body) = match body.split_first() {
        Some(('!', rest)) => (true, rest),
        _ => (false, body),
    };
    if body.is_empty() {
        // `[!]` is any character; `[]` never closes, so cannot arrive here.
        out.push_str(if negate { "." } else { r"[^\s\S]" });
        return;
    }
    out.push('[');
    if negate {
        out.push('^');
    }
    for (k, &c) in body.iter().enumerate() {
        let range = c == '-' && k > 0 && k + 1 < body.len();
        if range {
            out.push('-');
        } else {
            if matches!(c, '\\' | '[' | ']' | '^' | '-' | '&' | '~') {
                out.push('\\');
            }
            out.push(c);
        }
    }
    out.push(']');
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::star("mcp__*", "mcp__lean-ctx__ctx_read", true)]
    #[case::star_needs_prefix("mcp__*", "Bash", false)]
    #[case::whole_name("bash", "bash2", false)]
    #[case::question("rea?", "read", true)]
    #[case::class("[bw]ash", "wash", true)]
    #[case::negated("[!b]ash", "bash", false)]
    #[case::range("hook_[a-c]*", "hook_blocked", true)]
    #[case::unclosed("a[b", "a[b", true)]
    #[case::dot_is_literal("a.b", "axb", false)]
    #[case::newline_in_name("a*", "a\nb", true)]
    #[case::bracket_first("[]a]", "]", true)]
    fn matches_whole_names(#[case] pattern: &str, #[case] name: &str, #[case] want: bool) {
        assert_eq!(compile(pattern).unwrap().is_match(name), want);
    }
}

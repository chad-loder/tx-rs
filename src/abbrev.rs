//! Long tool results cut to a budget, in the shape `grep -n -C` prints.
//!
//! A result under the budget passes through untouched. A longer one becomes a
//! header line, then kept lines prefixed by their 1-based line number in the
//! result, `N:` for a salient line and `N-` for one kept around it or for the
//! head and tail, with one `… lines A-B omitted (SIZE)` line at each gap. The
//! numbers are the result's own lines, so a gap reads as a line range of the
//! text `tx cite` prints.
//!
//! Lengths and budgets count Unicode scalar values, not bytes;
//! sizes count UTF-8 bytes. A clipped line never splits a grapheme cluster
//! that tool output carries: a mark, an emoji ZWJ sequence or modifier, or a
//! flag.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fmt::Write as _;
use std::sync::LazyLock;

use regex::Regex;
use unicode_normalization::char::canonical_combining_class;

/// Characters of kept text, before prefixes.
pub const BUDGET: usize = 2000;
/// Characters any one kept line shows.
pub const LINE_MAX: usize = 300;
/// Lines kept on either side of a salient line.
pub const CONTEXT: usize = 1;
/// Share of the budget salient lines may take; head and tail get the rest.
pub const SALIENT_SHARE: f64 = 3.0 / 4.0;
/// Of what salient lines leave, the head's part; the tail gets the rest.
pub const HEAD_SHARE: f64 = 3.0 / 5.0;

const KB: usize = 1 << 10;
const MB: usize = 1 << 20;
const ZWJ: char = '\u{200D}';

/// Failure words, matched without the `0 ` guard that [`is_error`] adds.
static ERROR_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:errors?|fail(?:ed|ures?|s)?|fatal|denied|refused|traceback|exception|panic(?:ked)?)\b|\[BLOCKED",
    )
    .unwrap_or_else(|e| unreachable!("constant pattern: {e}"))
});

/// Whether `line` looks like a failure, the lines [`abbreviate`] keeps when
/// no caller's pattern applies. A count of zero, as in `0 errors`, is not one.
#[must_use]
pub fn is_error(line: &str) -> bool {
    // A word preceded by `\b0 ` does not count. Words never overlap, so
    // checking each match's prefix stands in for a lookbehind.
    ERROR_WORDS
        .find_iter(line)
        .any(|m| m.as_str().starts_with('[') || !after_zero(&line[..m.start()]))
}

/// Whether `before` ends in `0 ` with a word boundary before the `0`.
fn after_zero(before: &str) -> bool {
    before
        .strip_suffix("0 ")
        .is_some_and(|rest| !rest.chars().next_back().is_some_and(is_word))
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A byte count as `812 B`, `41 KB` or `2.3 MB`.
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "byte counts of text fit an f64 exactly"
)]
pub fn size(n: usize) -> String {
    if n < KB {
        format!("{n} B")
    } else if n < MB {
        format!("{} KB", (n as f64 / KB as f64).round_ties_even() as u64)
    } else {
        format!("{:.1} MB", n as f64 / MB as f64)
    }
}

/// Whether `c` attaches to the character before it: a combining mark, ZWJ,
/// variation selector or emoji modifier.
fn joins(c: char) -> bool {
    canonical_combining_class(c) != 0
        || matches!(c, '\u{FE00}'..='\u{FE0F}' | '\u{1F3FB}'..='\u{1F3FF}' | ZWJ)
}

fn is_flag(c: char) -> bool {
    matches!(c, '\u{1F1E6}'..='\u{1F1FF}')
}

/// An end at or before `n` that splits no grapheme cluster.
///
/// Backs off past marks and joiners, and from inside an emoji ZWJ sequence or
/// between the two regional indicators of a flag.
fn cut_at(line: &[char], n: usize) -> usize {
    let mut end = n;
    while 0 < end && end < line.len() && (joins(line[end]) || line[end - 1] == ZWJ) {
        end -= 1;
    }
    let mut flags = 0;
    while flags < end && is_flag(line[end - 1 - flags]) {
        flags += 1;
    }
    if flags % 2 == 1 && end < line.len() && is_flag(line[end]) {
        end -= 1;
    }
    if end == 0 { n } else { end }
}

fn clip(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= LINE_MAX {
        return line.to_owned();
    }
    let end = cut_at(&chars, LINE_MAX);
    let kept: String = chars[..end].iter().collect();
    format!("{kept} … (+{} chars)", chars.len() - end)
}

/// The marker for 0-based lines `lo..=hi`.
fn gap(lines: &[&str], lo: usize, hi: usize) -> String {
    let span = if lo == hi {
        format!("line {}", lo + 1)
    } else {
        format!("lines {}-{}", lo + 1, hi + 1)
    };
    let bytes = lines[lo..=hi].iter().map(|l| l.len()).sum::<usize>() + (hi - lo);
    format!("… {span} omitted ({})", size(bytes))
}

/// `text` whole if it fits `budget`, else its salient lines with context,
/// then as much of its head and tail as the rest of the budget holds.
///
/// `where_`, a `FILE:LINE` citation, goes in the header as the command that
/// prints the text whole; empty leaves it out. `salient` picks the lines to
/// keep; `None` keeps the lines [`is_error`] accepts. Salient lines past their
/// share of the budget are counted on a last `… N more matching lines
/// omitted` line.
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    reason = "budgets are small; the cuts depend on this exact f64 arithmetic"
)]
pub fn abbreviate(text: &str, where_: &str, salient: Option<&Regex>, budget: usize) -> String {
    if text.chars().count() <= budget {
        return text.to_owned();
    }
    let lines: Vec<&str> = text.trim_end_matches('\n').split('\n').collect();
    let n = lines.len();
    let cost: Vec<usize> = lines
        .iter()
        .map(|l| l.chars().count().min(LINE_MAX))
        .collect();
    // Line index to whether it matched.
    let mut keep: BTreeMap<usize, bool> = BTreeMap::new();
    let mut spent = 0;

    let hit = |line: &str| salient.map_or_else(|| is_error(line), |re| re.is_match(line));
    let hits: Vec<usize> = (0..n).filter(|&i| hit(lines[i])).collect();
    let mut more = 0;
    for (k, &i) in hits.iter().enumerate() {
        let window: Vec<usize> = (i.saturating_sub(CONTEXT)..n.min(i + CONTEXT + 1))
            .filter(|j| !keep.contains_key(j))
            .collect();
        let c: usize = window.iter().map(|&j| cost[j]).sum();
        if (spent + c) as f64 > budget as f64 * SALIENT_SHARE {
            more = hits.len() - k;
            break;
        }
        for j in window {
            keep.insert(j, false);
        }
        keep.insert(i, true);
        spent += c;
    }

    let mut rest = budget - spent;
    let mut head = rest as f64 * HEAD_SHARE;
    let mut i = 0;
    while i < n && (keep.contains_key(&i) || cost[i] as f64 <= head) {
        if let Entry::Vacant(e) = keep.entry(i) {
            head -= cost[i] as f64;
            rest -= cost[i];
            e.insert(false);
        }
        i += 1;
    }
    let mut j = n - 1;
    while j > i && (keep.contains_key(&j) || cost[j] <= rest) {
        if let Entry::Vacant(e) = keep.entry(j) {
            rest -= cost[j];
            e.insert(false);
        }
        j -= 1;
    }

    let mut out = format!("{n} lines, {}", size(text.len()));
    if !where_.is_empty() {
        let _ = write!(out, "; whole: tx cite {where_}");
    }
    let mut next = 0;
    for (&i, &matched) in &keep {
        if i > next {
            let _ = write!(out, "\n{}", gap(&lines, next, i - 1));
        }
        let mark = if matched { ':' } else { '-' };
        let _ = write!(out, "\n{}{mark}{}", i + 1, clip(lines[i]));
        next = i + 1;
    }
    if next < n {
        let _ = write!(out, "\n{}", gap(&lines, next, n - 1));
    }
    if more > 0 {
        let s = if more == 1 { "" } else { "s" };
        let _ = write!(out, "\n… {more} more matching line{s} omitted");
    }
    out
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn long() -> String {
        (1..=1000)
            .map(|i| format!("line {i:04} ok"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn gap_re() -> Regex {
        Regex::new(r"\A… lines (\d+)-(\d+) omitted \(\d+ KB\)\z").unwrap()
    }

    fn abbr(text: &str) -> Vec<String> {
        abbreviate(text, "", None, BUDGET)
            .split('\n')
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn a_result_under_budget_passes_through() {
        assert_eq!(abbreviate("a\nb\n", "S.jsonl:5", None, BUDGET), "a\nb\n");
    }

    #[test]
    fn a_long_result_keeps_head_and_tail_with_numbered_lines() {
        let text = long();
        let out = abbreviate(&text, "S.jsonl:5", None, BUDGET);
        let out: Vec<&str> = out.split('\n').collect();
        assert_eq!(
            out[0],
            format!("1000 lines, {}; whole: tx cite S.jsonl:5", size(text.len()))
        );
        assert_eq!(out[1], "1-line 0001 ok");
        assert_eq!(out[out.len() - 1], "1000-line 1000 ok");
        let re = gap_re();
        let markers: Vec<_> = out.iter().filter(|l| l.starts_with("… ")).collect();
        let gaps: Vec<_> = out.iter().filter(|l| re.is_match(l)).collect();
        assert_eq!(markers, gaps);
        assert_eq!(gaps.len(), 1);
    }

    #[test]
    fn kept_text_stays_near_the_budget() {
        assert!(abbreviate(&long(), "", None, BUDGET).chars().count() < 2 * 2000);
    }

    #[test]
    fn a_salient_line_is_kept_with_its_neighbors() {
        let text = long().replace("line 0500 ok", "line 0500 error: BLOCKED by policy");
        let out = abbr(&text);
        let i = out
            .iter()
            .position(|l| l == "500:line 0500 error: BLOCKED by policy")
            .unwrap();
        assert_eq!(out[i - 1], "499-line 0499 ok");
        assert_eq!(out[i + 1], "501-line 0501 ok");
        assert!(gap_re().is_match(&out[i - 2]));
        assert!(gap_re().is_match(&out[i + 2]));
    }

    #[test]
    fn a_caller_pattern_replaces_the_error_pattern() {
        let re = Regex::new("0700").unwrap();
        let out = abbreviate(&long(), "", Some(&re), BUDGET);
        assert!(out.split('\n').any(|l| l == "700:line 0700 ok"));
    }

    #[test]
    fn matches_past_their_share_are_counted() {
        let text = (0..1000)
            .map(|i| format!("fatal {i:04}"))
            .collect::<Vec<_>>()
            .join("\n");
        let out = abbr(&text);
        let re = Regex::new(r"\A… \d+ more matching lines omitted\z").unwrap();
        assert!(re.is_match(&out[out.len() - 1]));
    }

    #[test]
    fn one_huge_line_is_clipped_with_its_length() {
        let out = abbr(&"x".repeat(5000));
        assert_eq!(out[1], format!("1-{} … (+4700 chars)", "x".repeat(300)));
        assert_eq!(out.len(), 2);
    }

    #[rstest]
    #[case::combining_accent("e\u{301}", "")]
    #[case::emoji_zwj_sequence("\u{1F469}\u{200D}\u{1F4BB}", "")]
    #[case::emoji_skin_tone("\u{1F44D}\u{1F3FD}", "")]
    #[case::flag("\u{1F1FA}\u{1F1F8}", "")]
    #[case::plain("ab", "a")]
    fn a_clipped_line_splits_no_grapheme(#[case] tail: &str, #[case] kept: &str) {
        let line = format!("{}{tail}{}", "x".repeat(299), "y".repeat(3000));
        let out = abbr(&line);
        assert!(out[1].starts_with(&format!("1-{}{kept} … (+", "x".repeat(299))));
    }

    #[test]
    fn gap_numbers_are_the_results_own_lines() {
        let out = abbr(&long());
        let re = gap_re();
        let k = out.iter().position(|l| re.is_match(l)).unwrap();
        let m = re.captures(&out[k]).unwrap();
        let (lo, hi): (usize, usize) = (m[1].parse().unwrap(), m[2].parse().unwrap());
        let num = |l: &str| l.split_once('-').unwrap().0.parse::<usize>().unwrap();
        assert_eq!(num(&out[k - 1]), lo - 1);
        assert_eq!(num(&out[k + 1]), hi + 1);
    }

    #[rstest]
    #[case("error: BLOCKED", true)]
    #[case("2 failed, 9 passed", true)]
    #[case("0 errors, 0 warnings", false)]
    #[case("0 failures", false)]
    #[case("10 errors", true)]
    #[case("all tests passed", false)]
    fn error_pattern(#[case] line: &str, #[case] salient: bool) {
        assert_eq!(is_error(line), salient);
    }

    #[test]
    fn size_units() {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "2.3 MB, truncated to whole bytes"
        )]
        let mb = (2.3 * f64::from(1 << 20)) as usize;
        assert_eq!(
            (size(812), size(41 * 1024), size(mb)),
            ("812 B".into(), "41 KB".into(), "2.3 MB".into())
        );
    }
}

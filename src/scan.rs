//! Finding the lines of a transcript that can match, before any JSON is
//! parsed.
//!
//! Parsing is the cost of a search, so a literal prefilter skips every line
//! that cannot hold a match. The prefilter must never drop a line the full
//! search would keep (see [`crate::pattern::prefilter`]).

use aho_corasick::{AhoCorasick, AhoCorasickBuilder};
use memchr::{memchr, memchr_iter, memrchr};
use serde_json::Value;

use crate::error::{Error, Result};
use crate::harness::{self, Harness};

/// Case-insensitive ASCII literals, at least one of which is in every line
/// that can match.
#[derive(Debug, Clone)]
pub struct Prefilter(AhoCorasick);

impl Prefilter {
    /// A prefilter over `literals`, which are ASCII; `None` for an empty
    /// list, which passes every line.
    ///
    /// # Errors
    ///
    /// Literals too many or too long for the automaton.
    pub fn new(literals: &[Vec<u8>]) -> Result<Option<Self>> {
        if literals.is_empty() {
            return Ok(None);
        }
        AhoCorasickBuilder::new()
            .ascii_case_insensitive(true)
            .build(literals)
            .map(|ac| Some(Self(ac)))
            .map_err(|e| Error::usage(format!("prefilter: {e}")))
    }

    fn find(&self, hay: &[u8]) -> Option<usize> {
        self.0.find(hay).map(|m| m.start())
    }
}

/// One scan's prefilter for each harness: what marks a line that can match
/// differs from one harness's lines to another's.
#[derive(Debug, Default)]
pub struct Prefilters(Vec<(&'static str, Prefilter)>);

impl Prefilters {
    /// The prefilter over what `literals` gives for each harness; none for
    /// a harness it gives `None` or nothing, whose every line is read.
    ///
    /// # Errors
    ///
    /// Literals too many or too long for the automaton.
    pub fn new(literals: impl Fn(&'static Harness) -> Option<Vec<Vec<u8>>>) -> Result<Self> {
        let mut each = Vec::new();
        for h in harness::ALL {
            let own = Prefilter::new(&literals(h).unwrap_or_default())?;
            each.extend(own.map(|pre| (h.name, pre)));
        }
        Ok(Self(each))
    }

    /// The prefilter for `harness`'s lines.
    #[must_use]
    pub fn of(&self, harness: &Harness) -> Option<&Prefilter> {
        let own = self.0.iter().find(|(name, _)| *name == harness.name);
        own.map(|(_, pre)| pre)
    }
}

/// A line that can match: its number from 1, its bytes without the newline,
/// and the offset in the blob where it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate<'a> {
    /// The line number, counted as `jq`'s `input_line_number` counts it.
    pub line: u64,
    /// The line's bytes, without its newline.
    pub raw: &'a [u8],
    /// Where the line starts in the blob.
    pub at: usize,
}

/// Every non-empty line of `blob` that can match `pre`, in order. Without a
/// prefilter, every non-empty line.
///
/// With one, the search jumps from hit to hit rather than walking lines, and
/// counts newlines between consecutive hits, so line numbers stay exact in
/// one pass over the blob.
pub fn candidates<'a>(
    blob: &'a [u8],
    pre: Option<&'a Prefilter>,
) -> Box<dyn Iterator<Item = Candidate<'a>> + 'a> {
    let Some(pre) = pre else {
        let mut at = 0;
        return Box::new(
            blob.split(|&b| b == b'\n')
                .zip(1..)
                .filter_map(move |(raw, line)| {
                    let start = at;
                    at += raw.len() + 1;
                    (!raw.is_empty()).then_some(Candidate {
                        line,
                        raw,
                        at: start,
                    })
                }),
        );
    };
    let mut pos = 0;
    let mut line = 1u64;
    let mut counted = 0;
    Box::new(std::iter::from_fn(move || {
        if pos > blob.len() {
            return None;
        }
        let off = pos + pre.find(&blob[pos..])?;
        line += memchr_iter(b'\n', &blob[counted..off]).count() as u64;
        counted = off;
        let start = memrchr(b'\n', &blob[..off]).map_or(0, |i| i + 1);
        let end = memchr(b'\n', &blob[off..]).map_or(blob.len(), |i| off + i);
        pos = end + 1;
        Some(Candidate {
            line,
            raw: &blob[start..end],
            at: start,
        })
    }))
}

/// The latest record time read so far in one transcript: the time a record
/// without its own takes. A transcript is only appended to, so no record was
/// written before any time above it.
#[derive(Debug)]
pub struct Latest {
    stamp: &'static [u8],
    pos: usize,
    key: String,
    ts: String,
}

impl Latest {
    /// No time read yet, in a transcript whose raw lines hold a record's
    /// time after `stamp` (see [`crate::harness::Lines::stamp`]).
    #[must_use]
    pub fn new(stamp: &'static [u8]) -> Self {
        Self {
            stamp,
            pos: 0,
            key: String::new(),
            ts: String::new(),
        }
    }

    /// The latest time in `blob` before offset `at`, empty when there is none.
    /// Reads on from where the last call stopped, so `at` must not decrease
    /// across calls on one blob.
    pub fn before(&mut self, blob: &[u8], at: usize) -> &str {
        let span = &blob[self.pos.min(at)..at];
        for i in memchr::memmem::find_iter(span, self.stamp) {
            let rest = &span[i + self.stamp.len()..];
            let Some(end) = memchr(b'"', rest) else {
                continue;
            };
            let Ok(ts) = std::str::from_utf8(&rest[..end]) else {
                continue;
            };
            let key = crate::clock::key(ts);
            if key > self.key {
                self.key = key;
                ts.clone_into(&mut self.ts);
            }
        }
        self.pos = self.pos.max(at);
        &self.ts
    }

    /// `own`, a record's time, or when it is empty [`Self::before`] the record
    /// at offset `at`.
    pub fn or<'a>(&'a mut self, own: &'a str, blob: &[u8], at: usize) -> &'a str {
        if own.is_empty() {
            self.before(blob, at)
        } else {
            own
        }
    }
}

/// How far back [`follows_compaction`] walks before it gives up.
pub const COMPACTION_RUN: usize = 64;

/// Whether the line at offset `at` ends a run of attachments that follows a
/// compaction summary, as the files Claude Code reads back in do.
///
/// Walks back from `at`, parsing at most [`COMPACTION_RUN`] records; a run
/// reaching past the blob's start reads as not following one.
#[must_use]
pub fn follows_compaction(blob: &[u8], at: usize) -> bool {
    let Some(mut end) = at.checked_sub(1) else {
        return false;
    };
    for _ in 0..COMPACTION_RUN {
        if end == 0 {
            return false;
        }
        let start = memrchr(b'\n', &blob[..end]).map_or(0, |i| i + 1);
        let raw = &blob[start..end];
        let Some(prev) = start.checked_sub(1) else {
            return check(raw).unwrap_or(false);
        };
        end = prev;
        if raw.is_empty() {
            continue;
        }
        if let Some(answer) = check(raw) {
            return answer;
        }
    }
    false
}

/// For one record walking back: `Some(answer)` when it settles the
/// question, `None` for an attachment, which continues the run.
fn check(raw: &[u8]) -> Option<bool> {
    let Ok(Value::Object(rec)) = serde_json::from_slice::<Value>(raw) else {
        return Some(false);
    };
    if rec.get("type").and_then(Value::as_str) == Some("attachment") {
        return None;
    }
    Some(rec.get("isCompactSummary") == Some(&Value::Bool(true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(blob: &[u8], literals: &[&str]) -> Vec<(u64, String, usize)> {
        let literals: Vec<Vec<u8>> = literals.iter().map(|l| l.as_bytes().to_vec()).collect();
        let pre = Prefilter::new(&literals).unwrap();
        candidates(blob, pre.as_ref())
            .map(|c| (c.line, String::from_utf8_lossy(c.raw).into_owned(), c.at))
            .collect()
    }

    #[test]
    fn latest_is_the_highest_time_above_not_the_nearest() {
        let blob = concat!(
            r#"{"type":"user","timestamp":"2026-12-10T07:00:05.000Z"}"#,
            "\n",
            r#"{"type":"attachment","timestamp":"2026-12-10T07:00:01.000Z"}"#,
            "\n",
            r#"{"type":"mode","text":"{\"timestamp\":\"2026-12-11T00:00:00.000Z\"}"}"#,
            "\n",
            r#"{"type":"mode"}"#,
            "\n",
        )
        .as_bytes();
        let at = |n: usize| {
            blob.split(|&b| b == b'\n')
                .take(n)
                .map(|l| l.len() + 1)
                .sum()
        };
        let mut latest = Latest::new(br#""timestamp":""#);
        assert_eq!(latest.before(blob, 0), "");
        assert_eq!(latest.before(blob, at(2)), "2026-12-10T07:00:05.000Z");
        assert_eq!(latest.before(blob, at(3)), "2026-12-10T07:00:05.000Z");
    }

    #[test]
    fn without_a_prefilter_every_non_empty_line() {
        assert_eq!(
            lines(b"a\n\nb\n", &[]),
            [(1, "a".into(), 0), (3, "b".into(), 3)]
        );
    }

    #[test]
    fn prefilter_keeps_exact_line_numbers_and_folds_case() {
        let blob = b"one\ntwo CADDY\nthree\ncaddy caddy\nfour";
        assert_eq!(
            lines(blob, &["caddy"]),
            [(2, "two CADDY".into(), 4), (4, "caddy caddy".into(), 20)]
        );
    }

    #[test]
    fn prefilter_finds_a_hit_on_the_last_line_without_newline() {
        assert_eq!(lines(b"x\nlast hit", &["hit"]), [(2, "last hit".into(), 2)]);
    }

    #[test]
    fn any_literal_selects_a_line_once() {
        assert_eq!(lines(b"ab\ncd\nabcd\n", &["a", "d"]).len(), 3);
    }

    #[test]
    fn compaction_run_is_found_through_attachments() {
        let blob =
            b"{\"isCompactSummary\":true}\n{\"type\":\"attachment\"}\n{\"type\":\"attachment\"}\n";
        let at = blob.len() - 22;
        assert!(follows_compaction(blob, at));
        let blob = b"{\"type\":\"user\"}\n{\"type\":\"attachment\"}\n{\"type\":\"attachment\"}\n";
        assert!(!follows_compaction(blob, blob.len() - 22));
    }
}

//! `--since` and `--until`: Prometheus-style durations back from now, and
//! the half-open range of clock keys they resolve to.

use std::sync::LazyLock;

use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use regex::Regex;

use crate::clock;
use crate::encode::quote;
use crate::error::{Error, Result};

/// Units largest first, the order terms must appear in, with their seconds.
/// A year is 365 days, as in Prometheus.
const UNITS: [(&str, u64); 6] = [
    ("y", 31_536_000),
    ("w", 604_800),
    ("d", 86_400),
    ("h", 3_600),
    ("m", 60),
    ("s", 1),
];

/// Units finer than a transcript's timestamps.
const TOO_SMALL: [&str; 4] = ["ms", "us", "µs", "ns"];

static DURATIONISH: LazyLock<Regex> = LazyLock::new(|| constant(r"\A[\d.][\d.]*[^\W\d_]"));
static TERM: LazyLock<Regex> = LazyLock::new(|| constant(r"(\d+(?:\.\d+)?|\.\d+)([^\W\d_]+)"));

fn constant(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("constant pattern: {e}"))
}

/// Whole seconds in a duration such as `1y2w3d4h5m6s`, or `None` when
/// `text` is not one.
///
/// Terms run from the largest unit to the smallest, each at most once. A
/// term may carry a fraction, as in Go (`1.5h`); the total rounds to the
/// second.
///
/// # Errors
///
/// Text that starts like a duration but breaks a rule, saying which; also a
/// bare number, so a mistyped year never reads as a few seconds ago.
pub fn parse_duration(text: &str) -> Result<Option<u64>> {
    let t = text.trim();
    if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::usage(format!(
            "{}: no unit; a duration needs one (90s, 2h), a date needs month and day (2026-09-17)",
            quote(text)
        )));
    }
    if !DURATIONISH.is_match(t) {
        return Ok(None);
    }
    let terms: Vec<(&str, &str)> = TERM
        .captures_iter(t)
        .map(|c| {
            (
                c.get(1).map_or("", |m| m.as_str()),
                c.get(2).map_or("", |m| m.as_str()),
            )
        })
        .collect();
    if joined(&terms) != t {
        return Err(Error::usage(format!(
            "{}: not a duration; write its terms together, as in 1h30m",
            quote(text)
        )));
    }
    let mut ranks = Vec::with_capacity(terms.len());
    for &(_, unit) in &terms {
        if TOO_SMALL.contains(&unit) {
            return Err(Error::usage(format!(
                "{}: {unit} is finer than transcript times; the smallest unit is s",
                quote(text)
            )));
        }
        let Some(rank) = UNITS.iter().position(|(u, _)| *u == unit) else {
            return Err(Error::usage(format!(
                "{}: unknown unit {}; units are lowercase y w d h m s",
                quote(text),
                quote(unit)
            )));
        };
        ranks.push(rank);
    }
    if ranks.windows(2).any(|w| w[0] >= w[1]) {
        let mut unique = ranks.clone();
        unique.sort_unstable();
        unique.dedup();
        if unique.len() < ranks.len() {
            return Err(Error::usage(format!(
                "{}: each unit may appear only once",
                quote(text)
            )));
        }
        let mut sorted = terms.clone();
        sorted.sort_by_key(|(_, u)| UNITS.iter().position(|(x, _)| x == u));
        let fixed = joined(&sorted);
        return Err(Error::usage(format!(
            "{}: units go largest first; did you mean {fixed}?",
            quote(text)
        )));
    }
    let total: f64 = terms
        .iter()
        .zip(&ranks)
        .map(|((n, _), &r)| n.parse::<f64>().unwrap_or(0.0) * seconds(r))
        .sum();
    Ok(Some(round(total)))
}

fn joined(terms: &[(&str, &str)]) -> String {
    terms.iter().flat_map(|&(n, u)| [n, u]).collect()
}

#[expect(clippy::cast_precision_loss, reason = "unit lengths are exact in f64")]
fn seconds(rank: usize) -> f64 {
    UNITS[rank].1 as f64
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "rounds half up by truncating a non-negative total plus 0.5"
)]
fn round(total: f64) -> u64 {
    (total + 0.5) as u64
}

/// `--since` and `--until` as clock keys for the range [since, until); ""
/// where unset.
///
/// A duration counts back from `now`. `--until +DURATION` ends that long
/// after the resolved `--since`, so `+15m` is exactly 15 minutes.
///
/// # Errors
///
/// A malformed bound, its message prefixed with the option it came from.
pub fn resolve(
    since: Option<&str>,
    until: Option<&str>,
    now: Timestamp,
    local: &TimeZone,
) -> Result<(String, String)> {
    let point = |text: &str, end: bool| -> Result<String> {
        let opt = if end { "--until" } else { "--since" };
        let prefixed = |e: Error| Error::usage(format!("{opt} {e}"));
        match parse_duration(text).map_err(prefixed)? {
            None => clock::bound(text, end, local).map_err(prefixed),
            Some(secs) => Ok(clock::key_of(back(now, secs))),
        }
    };
    let lo = match since {
        Some(s) if !s.is_empty() => point(s, false)?,
        _ => String::new(),
    };
    let hi = match until {
        Some(u) if u.trim().starts_with('+') => {
            let stripped = u.trim();
            if lo.is_empty() {
                return Err(Error::usage(format!(
                    "--until {}: counts from --since, which is not set",
                    quote(stripped)
                )));
            }
            let secs = parse_duration(&stripped[1..])
                .map_err(|e| Error::usage(format!("--until {e}")))?
                .ok_or_else(|| {
                    Error::usage(format!(
                        "--until {}: a leading + takes a duration, as in +15m",
                        quote(u)
                    ))
                })?;
            let start = DateTime::strptime("%Y-%m-%d %H:%M:%S.%f", &lo)
                .and_then(|dt| dt.to_zoned_datetime(TimeZone::UTC))
                .map_err(|e| Error::usage(format!("--since {}: {e}", quote(&lo))))?;
            clock::key_of(forward(start.timestamp(), secs))
        }
        Some(u) if !u.is_empty() => point(u, true)?,
        _ => String::new(),
    };
    Ok((lo, hi))
}

fn back(now: Timestamp, secs: u64) -> Timestamp {
    let d = SignedDuration::from_secs(i64::try_from(secs).unwrap_or(i64::MAX));
    now.checked_sub(d).unwrap_or(Timestamp::MIN)
}

fn forward(at: Timestamp, secs: u64) -> Timestamp {
    let d = SignedDuration::from_secs(i64::try_from(secs).unwrap_or(i64::MAX));
    at.checked_add(d).unwrap_or(Timestamp::MAX)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn now() -> Timestamp {
        "2026-10-08T12:00:00Z".parse().unwrap()
    }

    #[rstest]
    #[case("10m", 600)]
    #[case("1h30m", 5400)]
    #[case("2d", 172_800)]
    #[case("1w", 604_800)]
    #[case::year_is_365_days("1y", 31_536_000)]
    #[case("90s", 90)]
    #[case("0s", 0)]
    #[case("1y2w3d4h5m6s", 31_536_000 + 2 * 604_800 + 3 * 86_400 + 4 * 3_600 + 5 * 60 + 6)]
    #[case::fraction("1.5h", 5400)]
    #[case("0.5d", 43_200)]
    #[case(".5m", 30)]
    #[case::no_float_error("1.1h", 3960)]
    #[case::rounds_down("0.4s", 0)]
    #[case::rounds_up("0.5s", 1)]
    #[case("1d12.5h", 131_400)]
    #[case(" 2h ", 7200)]
    fn parses(#[case] text: &str, #[case] secs: u64) {
        assert_eq!(parse_duration(text).unwrap(), Some(secs));
    }

    #[rstest]
    #[case("h")]
    #[case("2026-09-17")]
    #[case("2026-09-17 04:18")]
    #[case("-5m")]
    #[case("")]
    #[case("+5m")]
    fn other_forms_are_not_durations(#[case] text: &str) {
        assert_eq!(parse_duration(text).unwrap(), None);
    }

    #[rstest]
    #[case("500ms", "finer than transcript times")]
    #[case("10us", "finer than transcript times")]
    #[case("1µs", "finer than transcript times")]
    #[case("5ns", "finer than transcript times")]
    #[case("3mo", "unknown unit 'mo'")]
    #[case::uppercase("1W", "unknown unit 'W'; units are lowercase")]
    #[case("1H30M", "unknown unit 'H'")]
    #[case("30m1h", "did you mean 1h30m?")]
    #[case("10s2d5h", "did you mean 2d5h10s?")]
    #[case("1h1h", "each unit may appear only once")]
    #[case("1h30m1h", "each unit may appear only once")]
    #[case("1.5.h", "not a duration")]
    #[case("1h 30m", "write its terms together")]
    #[case("1h30", "not a duration")]
    #[case::bare_number("2026", "no unit")]
    fn malformed_durations_say_why(#[case] text: &str, #[case] why: &str) {
        let e = parse_duration(text).unwrap_err().to_string();
        assert!(e.contains(why), "{e}");
    }

    #[rstest]
    #[case::back_from_now(
        "2h30m",
        "15m",
        "2026-10-08 09:30:00.000000",
        "2026-10-08 11:45:00.000000"
    )]
    #[case::plus_window(
        "2026-10-01 10:00",
        "+15m",
        "2026-10-01 10:00:00.000000",
        "2026-10-01 10:15:00.000000"
    )]
    #[case::plus_after_duration(
        "1h",
        "+1h30m",
        "2026-10-08 11:00:00.000000",
        "2026-10-08 12:30:00.000000"
    )]
    #[case::half_open(
        "2026-09-17",
        "2026-09-17 04:22",
        "2026-09-17 00:00:00.000000",
        "2026-09-17 04:23:00.000000"
    )]
    fn resolves(#[case] since: &str, #[case] until: &str, #[case] lo: &str, #[case] hi: &str) {
        let got = resolve(Some(since), Some(until), now(), &TimeZone::UTC).unwrap();
        assert_eq!(got, (lo.to_owned(), hi.to_owned()));
    }

    #[test]
    fn keeps_the_current_instant_to_the_microsecond() {
        let now: Timestamp = "2026-10-08T12:00:00.123456Z".parse().unwrap();
        let got = resolve(Some("1h"), None, now, &TimeZone::UTC).unwrap();
        assert_eq!(got.0, "2026-10-08 11:00:00.123456");
    }

    #[rstest]
    #[case(None, Some("+15m"), "counts from --since, which is not set")]
    #[case(Some("30m2h"), None, "--since '30m2h': units go largest first")]
    #[case(None, Some("1h1h"), "--until '1h1h': each unit")]
    #[case(Some("1h"), Some("+x"), "--until '+x': a leading + takes a duration")]
    #[case(Some("1h"), Some("+5ms"), "--until '5ms': ms is finer")]
    #[case(Some("yesterday"), None, "--since 'yesterday': not a date")]
    fn bound_errors_name_their_option(
        #[case] since: Option<&str>,
        #[case] until: Option<&str>,
        #[case] msg: &str,
    ) {
        let e = resolve(since, until, now(), &TimeZone::UTC)
            .unwrap_err()
            .to_string();
        assert!(e.contains(msg), "{e}");
    }
}

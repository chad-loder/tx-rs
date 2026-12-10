//! Times as tx reads them from the command line and shows them.
//!
//! Transcripts record UTC. A time typed without a zone is local, as ISO 8601
//! reads it; `Z` or `+hh:mm` names the zone. Plain output shows local time,
//! so any time it prints can be typed back as a bound; machine output carries
//! UTC to the millisecond with `Z`.
//!
//! Bounds and record times compare as key strings: UTC to the microsecond,
//! fixed width, so comparing the text compares the time. A range is half-open:
//! `--since` starts at what it names, inclusive; `--until` ends where the next
//! unit it names begins, exclusive. `--until` of a bare date is before the next
//! local midnight, however many digits a record's time carries.
//!
//! The local zone is a parameter: the binary passes the zone the `TZ`
//! environment variable names, or the system's.

use std::sync::LazyLock;

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::{Offset, TimeZone};
use jiff::{SignedDuration, Timestamp};
use regex::Regex;

use crate::encode::quote;
use crate::error::{Error, Result};

static WHEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\A([0-9]{4})-([0-9]{2})-([0-9]{2})(?:[T ]([0-9]{2})(?::([0-9]{2})(?::([0-9]{2})(?:\.([0-9]+))?)?)?(Z|[+-][0-9]{2}(?::?[0-9]{2})?)?)?\z",
    )
    .unwrap_or_else(|e| unreachable!("constant pattern: {e}"))
});

const MICRO_DIGITS: usize = 6;

/// A record timestamp (`2026-10-14T05:48:57.462Z`, or `2026-10-14 05:48:57`
/// with no zone, which is UTC) as an instant; `None` if it is not one.
#[must_use]
pub fn utc(ts: &str) -> Option<Timestamp> {
    if let Ok(t) = ts.parse::<Timestamp>() {
        return Some(t);
    }
    let dt = ts.parse::<DateTime>().ok()?;
    dt.to_zoned_datetime(TimeZone::UTC)
        .ok()
        .map(|z| z.timestamp())
}

/// Record time `ts` as output prints it: in zone `local`, to the day at
/// `tslen` 10 and to the second at 19; or, for machine output, UTC to the
/// millisecond with `Z`, a fixed width so the strings sort in time order.
/// Empty when `ts` is not a time.
#[must_use]
pub fn show(ts: &str, tslen: usize, machine: bool, local: &TimeZone) -> String {
    let Some(t) = utc(ts) else {
        return String::new();
    };
    if machine {
        let dt = t.to_zoned_datetime(TimeZone::UTC).datetime();
        return format!(
            "{}.{:03}Z",
            dt.strftime("%Y-%m-%dT%H:%M:%S"),
            dt.subsec_nanosecond() / 1_000_000
        );
    }
    let mut out = t
        .to_zoned_datetime(local.clone())
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string();
    out.truncate(tslen.min(out.len()));
    out
}

/// An instant as a key: `2026-10-14 05:48:57.462000`, UTC to the microsecond.
#[must_use]
pub fn key_of(t: Timestamp) -> String {
    let dt = t.to_zoned_datetime(TimeZone::UTC).datetime();
    format!(
        "{}.{:06}",
        dt.strftime("%Y-%m-%d %H:%M:%S"),
        dt.subsec_nanosecond() / 1000
    )
}

/// A record timestamp as a key; empty when it is not a time.
#[must_use]
pub fn key(ts: &str) -> String {
    // Claude Code's own form, `2026-10-14T05:48:57.462Z`, without parsing.
    let b = ts.as_bytes();
    if b.len() == 24 && ts.is_ascii() && b[10] == b'T' && b[19] == b'.' && b[23] == b'Z' {
        return format!("{} {}000", &ts[..10], &ts[11..23]);
    }
    utc(ts).map(key_of).unwrap_or_default()
}

/// A `--since`/`--until` date or date-time as a key.
///
/// A start bound (`end` false) is the first instant of what `text` names; an
/// end bound is the first instant after it, for a half-open range:
/// a bare date ends at the next midnight in `local`, `04:22` at `04:23`,
/// `04:22:32.68` at `04:22:32.69`. The step is taken on the wall clock, so a
/// local day across a daylight-saving change is still the whole day.
///
/// # Errors
///
/// [`Error::Usage`] with a message naming `text` when it is not such a date,
/// names no real date or time, or falls outside years 1 to 9999.
pub fn bound(text: &str, end: bool, local: &TimeZone) -> Result<String> {
    let fail = |why: &str| Error::usage(format!("{}: {why}", quote(text)));
    let Some(m) = WHEN.captures(text.trim()) else {
        return Err(fail(
            "not a date like 2026-09-17 or '2026-09-17 04:18', nor a duration like 1h30m",
        ));
    };
    let num = |i: usize| -> i64 {
        m.get(i)
            .map_or(0, |g| g.as_str().parse().unwrap_or_default())
    };
    let frac = m
        .get(7)
        .map_or("", |g| &g.as_str()[..g.len().min(MICRO_DIGITS)]);
    let micro: i64 = if frac.is_empty() {
        0
    } else {
        format!("{frac:0<MICRO_DIGITS$}")
            .parse()
            .unwrap_or_default()
    };
    let mut dt = civil(
        num(1),
        num(2),
        num(3),
        [
            ("hour", num(4), 23),
            ("minute", num(5), 59),
            ("second", num(6), 59),
        ],
        micro,
    )
    .map_err(|why| fail(&why))?;
    if end {
        let step = if !frac.is_empty() {
            #[allow(clippy::cast_possible_truncation, reason = "frac has at most 6 digits")]
            SignedDuration::from_micros(10_i64.pow((MICRO_DIGITS - frac.len()) as u32))
        } else if m.get(6).is_some() {
            SignedDuration::from_secs(1)
        } else if m.get(5).is_some() {
            SignedDuration::from_mins(1)
        } else if m.get(4).is_some() {
            SignedDuration::from_hours(1)
        } else {
            SignedDuration::from_hours(24)
        };
        dt = dt
            .checked_add(step)
            .map_err(|_| fail("date value out of range"))?;
    }
    let zone = match m.get(8).map(|g| g.as_str()) {
        Some(z) => TimeZone::fixed(offset(z).map_err(|why| fail(&why))?),
        None => local.clone(),
    };
    let t = dt
        .to_zoned_datetime(zone)
        .map_err(|_| fail("date value out of range"))?
        .timestamp();
    Ok(key_of(t))
}

/// A civil date-time from parts, failing with messages such as `month must
/// be in 1..12` that name the bad part.
fn civil(
    year: i64,
    month: i64,
    day: i64,
    clock: [(&str, i64, i64); 3],
    micro: i64,
) -> Result<DateTime, String> {
    if !(1..=9999).contains(&year) {
        return Err(format!("year must be in 1..9999, not {year}"));
    }
    if !(1..=12).contains(&month) {
        return Err(format!("month must be in 1..12, not {month}"));
    }
    #[allow(
        clippy::cast_possible_truncation,
        reason = "year and month are checked above; day and clock fields have 2 digits"
    )]
    let (y, mo) = (year as i16, month as i8);
    let last = i64::from(
        Date::new(y, mo, 1)
            .map_err(|e| e.to_string())?
            .days_in_month(),
    );
    if !(1..=last).contains(&day) {
        return Err(format!(
            "day {day} must be in range 1..{last} for month {month} in year {year}"
        ));
    }
    for (name, v, max) in clock {
        if !(0..=max).contains(&v) {
            return Err(format!("{name} must be in 0..{max}, not {v}"));
        }
    }
    #[allow(
        clippy::cast_possible_truncation,
        reason = "every field is range-checked above"
    )]
    let time = Time::new(
        clock[0].1 as i8,
        clock[1].1 as i8,
        clock[2].1 as i8,
        (micro * 1000) as i32,
    )
    .map_err(|e| e.to_string())?;
    #[allow(
        clippy::cast_possible_truncation,
        reason = "day is range-checked above"
    )]
    let date = Date::new(y, mo, day as i8).map_err(|e| e.to_string())?;
    Ok(date.to_datetime(time))
}

/// The offset `Z`, `+hh`, `+hhmm` or `+hh:mm` names, strictly within a day
/// (exclusive); minutes past 59 carry into the hours.
fn offset(text: &str) -> Result<Offset, String> {
    if text == "Z" {
        return Ok(Offset::UTC);
    }
    let sign: i64 = if text.starts_with('-') { -1 } else { 1 };
    let digits = text[1..].replace(':', "");
    let hours: i64 = digits[..2].parse().unwrap_or_default();
    let mins: i64 = digits[2..].parse().unwrap_or_default();
    let secs = sign * (hours * 3600 + mins * 60);
    if secs.abs() >= 86_400 {
        return Err(format!(
            "offset must be a timedelta strictly between -timedelta(hours=24) and \
             timedelta(hours=24), not {}",
            timedelta_text(secs)
        ));
    }
    #[allow(clippy::cast_possible_truncation, reason = "under a day of seconds")]
    Offset::from_seconds(secs as i32).map_err(|e| e.to_string())
}

/// `secs` whole seconds as the offset error writes them:
/// `datetime.timedelta(days=1, seconds=3600)`.
fn timedelta_text(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let parts: Vec<String> = [("days", days), ("seconds", rem)]
        .into_iter()
        .filter(|&(_, v)| v != 0)
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    if parts.is_empty() {
        "datetime.timedelta(0)".to_owned()
    } else {
        format!("datetime.timedelta({})", parts.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// UTC-4 in October (EDT), UTC-5 in January (EST).
    fn ny() -> TimeZone {
        TimeZone::get("America/New_York").unwrap()
    }

    #[rstest]
    // A start is the first instant of what is named, an end the first after it.
    #[case::local_midnight("2026-10-01", false, "2026-10-01 04:00:00.000000")]
    #[case::next_local_midnight("2026-10-01", true, "2026-10-02 04:00:00.000000")]
    #[case::standard_time("2026-01-15", false, "2026-01-15 05:00:00.000000")]
    #[case("2026-10-01 09", false, "2026-10-01 13:00:00.000000")]
    #[case("2026-10-01 09", true, "2026-10-01 14:00:00.000000")]
    #[case("2026-10-01 09:30", true, "2026-10-01 13:31:00.000000")]
    #[case("2026-10-01T09:30:15", false, "2026-10-01 13:30:15.000000")]
    #[case("2026-10-01T09:30:15", true, "2026-10-01 13:30:16.000000")]
    #[case("2026-10-01T09:30:15.250", false, "2026-10-01 13:30:15.250000")]
    #[case::step_of_the_last_digit("2026-10-01T09:30:15.250", true, "2026-10-01 13:30:15.251000")]
    #[case("2026-10-01T09:30:15.5", true, "2026-10-01 13:30:15.600000")]
    #[case::past_microseconds_cut(
        "2026-10-01T09:30:15.1234567",
        false,
        "2026-10-01 13:30:15.123456"
    )]
    #[case("2026-10-01T09:30:15.1234567", true, "2026-10-01 13:30:15.123457")]
    #[case::z_utc_as_given("2026-10-01T09:30:15Z", false, "2026-10-01 09:30:15.000000")]
    #[case("2026-10-01 09:30Z", true, "2026-10-01 09:31:00.000000")]
    #[case("2026-10-01T09:30:00+02:00", false, "2026-10-01 07:30:00.000000")]
    #[case("2026-10-01T09:30:00+0530", false, "2026-10-01 04:00:00.000000")]
    #[case("2026-10-01T09:30:00-07", false, "2026-10-01 16:30:00.000000")]
    #[case(" 2026-10-01 ", false, "2026-10-01 04:00:00.000000")]
    // Wall-clock steps: a local day is the whole day across a DST change.
    #[case::fall_back_25_hours("2026-11-01", false, "2026-11-01 04:00:00.000000")]
    #[case("2026-11-01", true, "2026-11-02 05:00:00.000000")]
    #[case::spring_forward_23_hours("2026-03-08", false, "2026-03-08 05:00:00.000000")]
    #[case("2026-03-08", true, "2026-03-09 04:00:00.000000")]
    #[case::rolls_the_year("2026-12-31", true, "2027-01-01 05:00:00.000000")]
    #[case::rolls_the_day("2026-10-01 23", true, "2026-10-02 04:00:00.000000")]
    fn bound_reads_local_time_and_iso_zones(
        #[case] text: &str,
        #[case] end: bool,
        #[case] want: &str,
    ) {
        assert_eq!(bound(text, end, &ny()).unwrap(), want);
    }

    #[test]
    fn bound_past_the_last_date_is_an_error() {
        let e = bound("9999-12-31", true, &ny()).unwrap_err().to_string();
        assert_eq!(e, "'9999-12-31': date value out of range");
    }

    #[rstest]
    #[case::claude_codes_form_unparsed("2026-10-01T02:30:00.687Z", "2026-10-01 02:30:00.687000")]
    #[case("2026-10-01T02:30:00Z", "2026-10-01 02:30:00.000000")]
    #[case("2026-10-01T04:30:00.5+02:00", "2026-10-01 02:30:00.500000")]
    #[case("2026-10-01 02:30:00", "2026-10-01 02:30:00.000000")]
    #[case("", "")]
    #[case("nonsense", "")]
    fn key_is_fixed_width_utc(#[case] ts: &str, #[case] want: &str) {
        assert_eq!(key(ts), want);
    }

    #[rstest]
    #[case("2026-13-01", "month must be in 1..12")]
    #[case("2026-02-30", "day 30 must be in range 1..28")]
    #[case("2026-10-01 25:00", "hour must be in 0..23")]
    #[case("2026-10-01T09:00+25:00", "offset must be")]
    #[case::a_zone_needs_a_time("2026-10-01Z", "not a date")]
    #[case("10/01/2026", "not a date")]
    #[case("2026-10-01 9:30", "not a date")]
    fn bound_errors_name_the_value(#[case] text: &str, #[case] why: &str) {
        let e = bound(text, false, &ny()).unwrap_err().to_string();
        assert!(e.starts_with(&quote(text)), "{e}");
        assert!(e.contains(why), "{e}");
    }

    #[test]
    fn offset_error_names_the_timedelta() {
        let e = bound("2026-10-01T09:00+25:00", false, &ny())
            .unwrap_err()
            .to_string();
        assert_eq!(
            e,
            "'2026-10-01T09:00+25:00': offset must be a timedelta strictly between \
             -timedelta(hours=24) and timedelta(hours=24), not \
             datetime.timedelta(days=1, seconds=3600)"
        );
    }

    #[test]
    fn utc_reads_both_record_forms() {
        let a = utc("2026-10-14T05:48:57.462Z").unwrap();
        let b = utc("2026-10-14 05:48:57").unwrap();
        assert_eq!(a.as_second(), b.as_second());
        assert_eq!(b.subsec_nanosecond(), 0);
        assert_eq!(utc("2026-10-14T07:48:57+02:00"), Some(b));
        assert_eq!(utc("nonsense"), None);
    }

    #[test]
    fn show_is_local_in_plain_and_utc_for_machines() {
        let tz = ny();
        let ts = "2026-10-01T02:30:00.000Z";
        assert_eq!(show(ts, 10, false, &tz), "2026-09-30"); // the local date, a day earlier
        assert_eq!(show(ts, 19, false, &tz), "2026-09-30 22:30:00");
        assert_eq!(show(ts, 19, true, &tz), "2026-10-01T02:30:00.000Z");
        assert_eq!(
            show("2026-10-01T02:30:00.687Z", 10, true, &tz),
            "2026-10-01T02:30:00.687Z"
        );
        assert_eq!(
            show("2026-10-01 02:30:00", 19, true, &tz),
            "2026-10-01T02:30:00.000Z"
        );
        assert_eq!(show("", 10, false, &tz), "");
    }

    #[test]
    fn machine_times_sort_in_time_order() {
        let tz = TimeZone::UTC;
        let mut stamps = [
            "2026-10-01T02:30:00.900Z",
            "2026-10-01T02:30:00.050Z",
            "2026-10-01T02:29:59.999Z",
            "2026-10-01T02:30:01Z",
        ];
        let mut shown: Vec<String> = stamps.iter().map(|s| show(s, 19, true, &tz)).collect();
        assert!(shown.iter().all(|s| s.len() == shown[0].len()));
        shown.sort();
        stamps.sort_by_key(|s| key(s));
        let want: Vec<String> = stamps.iter().map(|s| show(s, 19, true, &tz)).collect();
        assert_eq!(shown, want);
    }

    #[test]
    fn a_shown_time_types_back_to_the_same_instant() {
        let tz = TimeZone::get("Asia/Kolkata").unwrap();
        let ts = "2026-10-01T22:15:09.000Z";
        let shown = show(ts, 19, false, &tz);
        assert_eq!(
            bound(&shown, false, &tz).unwrap(),
            "2026-10-01 22:15:09.000000"
        );
        let machine = show(ts, 19, true, &tz);
        assert_eq!(
            bound(&machine, false, &tz).unwrap(),
            "2026-10-01 22:15:09.000000"
        );
    }
}

//! ISO 8601 local time helpers: seconds <-> civil date, date shifting, and grid date-run grouping.

use chrono::Datelike;
use serde::{Deserialize, Serialize};

pub use crate::stacks::iso_seconds;
use crate::{Catalog, PhotoId, SortKey};

pub const WEEKDAYS: [&str; 7] = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
pub const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// Unix seconds -> `YYYY-MM-DDTHH:MM:SS` (UTC, proleptic Gregorian; shifts by 400y cycles outside chrono's range).
pub fn civil(secs: i64) -> String {
    let (days, sod) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (cycles, rest) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    // `rest + 719_163` (1970-01-01 = CE day 719_163) is always a valid CE day.
    let date = i32::try_from(rest + 719_163).ok().and_then(chrono::NaiveDate::from_num_days_from_ce_opt);
    let time = u32::try_from(sod).ok().and_then(|s| chrono::NaiveTime::from_num_seconds_from_midnight_opt(s, 0));
    match (date, time) {
        (Some(d), Some(t)) => {
            let y = i128::from(d.year()) + i128::from(cycles) * 400;
            let y = i64::try_from(y).unwrap_or(if y < 0 { i64::MIN } else { i64::MAX });
            // `{:04}` avoids `%Y`'s `+` prefix for years > 9999.
            format!("{y:04}-{}", d.and_time(t).format("%m-%dT%H:%M:%S"))
        }
        _ => "1970-01-01T00:00:00".to_string(),
    }
}

/// Unix seconds -> local RFC 3339 (`None` outside 1970..=9999).
pub fn local(secs: i64) -> Option<String> {
    // Guard against chrono local-zone lookup panics on extreme timestamps.
    if !(0..=253_402_300_799).contains(&secs) {
        return None;
    }
    let local = chrono::DateTime::from_timestamp(secs, 0)?.with_timezone(&chrono::Local);
    // Reject 5-digit years caused by positive UTC offsets on 9999-12-31.
    if chrono::Datelike::year(&local) > 9999 {
        return None;
    }
    Some(local.to_rfc3339_opts(chrono::SecondsFormat::Secs, false))
}

/// Current local time as RFC 3339.
#[cfg(not(target_arch = "wasm32"))]
pub fn now_local() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    local(secs).unwrap_or_else(|| civil(secs))
}

/// Parse ISO time to Unix seconds; respects timezone offset, defaults naive times to UTC.
pub fn instant(iso: &str) -> Option<i64> {
    let iso = iso.trim();
    chrono::DateTime::parse_from_rfc3339(iso).map(|t| t.timestamp()).ok().or_else(|| iso_seconds(iso))
}

pub fn weekday(iso: &str) -> Option<&'static str> {
    let days = iso_seconds(iso.get(..10)?)?.div_euclid(86_400);
    let date = chrono::NaiveDate::from_num_days_from_ce_opt(i32::try_from(days.checked_add(719_163)?).ok()?)?;
    Some(WEEKDAYS[date.weekday().num_days_from_monday() as usize])
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    let first = chrono::NaiveDate::from_ymd_opt(year, month, 1);
    let next = first.and_then(|f| f.checked_add_months(chrono::Months::new(1)));
    match (first, next) {
        (Some(f), Some(n)) => u32::try_from(n.signed_duration_since(f).num_days()).unwrap_or(0),
        _ => 0,
    }
}

/// Shift ISO time by `secs`, preserving fractional seconds and timezone; `None` if unparseable or outside 0000..=9999.
pub fn shift_iso(iso: &str, secs: i64) -> Option<String> {
    let iso = iso.trim();
    let tail = iso.get(tail_start(iso)?..)?;
    let base = iso_seconds(iso)?;
    // Reject impossible calendar dates (e.g. 2026-02-30) that arithmetic would roll over.
    if civil(base).get(..10) != iso.get(..10) {
        return None;
    }
    let t = base.checked_add(secs)?;
    let (first, last) = (iso_seconds("0000-01-01T00:00:00")?, iso_seconds("9999-12-31T23:59:59")?);
    if !(first..=last).contains(&t) {
        return None;
    }
    Some(format!("{}{tail}", civil(t)))
}

/// Byte index where preserved suffix (fraction/zone) starts, or `None` if `iso` has trailing garbage.
fn tail_start(iso: &str) -> Option<usize> {
    let b = iso.as_bytes();
    let digits = |x: &[u8]| !x.is_empty() && x.iter().all(u8::is_ascii_digit);
    let digits_at = |a: usize, z: usize| b.get(a..z).is_some_and(digits);
    let at = |i: usize, c: u8| b.get(i) == Some(&c);
    if !(digits_at(0, 4) && at(4, b'-') && digits_at(5, 7) && at(7, b'-') && digits_at(8, 10)) {
        return None;
    }
    if b.len() == 10 {
        return Some(10);
    }
    if !((at(10, b'T') || at(10, b' ')) && digits_at(11, 13) && at(13, b':') && digits_at(14, 16)) {
        return None;
    }
    // Seconds are optional (`10:00+02:00`); if absent, tail starts after minutes.
    let start = if !at(16, b':') {
        16
    } else if digits_at(17, 19) {
        19
    } else {
        return None;
    };
    let mut zone = b.get(start..)?;
    // Fraction only allowed after seconds (`10:00.5` is invalid).
    if let ([b'.', rest @ ..], 19) = (zone, start) {
        let n = rest.iter().take_while(|c| c.is_ascii_digit()).count();
        zone = rest.get(n..)?;
        if n == 0 {
            return None;
        }
    }
    let ok = match zone {
        [] | [b'Z'] => true,
        [b'+' | b'-', h1, h2, b':', m1, m2] => digits(&[*h1, *h2, *m1, *m2]),
        [b'+' | b'-', hm @ ..] => matches!(hm.len(), 2 | 4) && digits(hm),
        _ => false,
    };
    ok.then_some(start)
}

/// Reduced ISO 8601 capture date: `YYYY` (0001–9999) or `YYYY-MM` (01–12).
pub fn partial_capture(s: &str) -> Option<(u16, Option<u8>)> {
    let digits = |x: &str| x.bytes().all(|c| c.is_ascii_digit());
    let year = s.get(..4).filter(|y| digits(y)).and_then(|y| y.parse::<u16>().ok()).filter(|y| *y > 0)?;
    match s.get(4..)? {
        "" => Some((year, None)),
        rest => {
            let month = rest.strip_prefix('-').filter(|m| m.len() == 2 && digits(m))?.parse::<u8>().ok()?;
            (1..=12).contains(&month).then_some((year, Some(month)))
        }
    }
}

/// Expands `partial_capture` to period start (`YYYY-MM-01T00:00:00`) for sorting/grouping/filtering.
pub fn capture_start(c: &str) -> std::borrow::Cow<'_, str> {
    match partial_capture(c) {
        Some((y, m)) => format!("{y:04}-{:02}-01T00:00:00", m.unwrap_or(1)).into(),
        None => c.into(),
    }
}

pub fn valid_date_prefix(s: &str) -> bool {
    let part = |range: std::ops::Range<usize>| -> Option<u32> {
        let sub = s.get(range)?;
        sub.bytes().all(|c| c.is_ascii_digit()).then(|| sub.parse().ok()).flatten()
    };
    match s.len() {
        4 => part(0..4).is_some(),
        7 if s.as_bytes().get(4) == Some(&b'-') => {
            let (Some(y), Some(m)) = (part(0..4), part(5..7)) else { return false };
            chrono::NaiveDate::from_ymd_opt(y as i32, m, 1).is_some()
        }
        10 if s.as_bytes().get(4) == Some(&b'-') && s.as_bytes().get(7) == Some(&b'-') => {
            let (Some(y), Some(m), Some(d)) = (part(0..4), part(5..7), part(8..10)) else { return false };
            chrono::NaiveDate::from_ymd_opt(y as i32, m, d).is_some()
        }
        _ => false,
    }
}

/// True if `c` is a valid capture time (`iso_seconds` or `partial_capture`); enforced by `Op::SetCaptured`.
pub fn is_capture_time(c: &str) -> bool {
    iso_seconds(&capture_start(c)).is_some()
}

/// Normalize user input to `YYYY-MM-DDTHH:MM:SS`; `None` if invalid.
pub fn normalize_iso(s: &str) -> Option<String> {
    // Reject truncated times (11..16 chars).
    if (11..16).contains(&s.trim().len()) {
        return None;
    }
    let t = iso_seconds(s)?;
    let out = civil(t);
    if out.get(..10) != s.trim().get(..10) {
        return None;
    }
    Some(out)
}

/// `normalize_iso` preserving fractional seconds and timezone offset.
pub fn normalize_iso_keeping_zone(s: &str) -> Option<String> {
    let out = normalize_iso(s)?;
    let s = s.trim();
    let tail = s.get(tail_start(s)?..)?;
    Some(format!("{out}{tail}"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GroupBy {
    #[default]
    Auto,
    None,
    Day,
    Month,
    Year,
}

impl GroupBy {
    pub fn parse(s: &str) -> Option<GroupBy> {
        Some(match s.to_ascii_lowercase().as_str() {
            "auto" => GroupBy::Auto,
            "none" | "off" => GroupBy::None,
            "day" => GroupBy::Day,
            "month" => GroupBy::Month,
            "year" => GroupBy::Year,
            _ => return None,
        })
    }
    fn prefix(self) -> usize {
        match self {
            GroupBy::Year => 4,
            GroupBy::Month => 7,
            _ => 10,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DateRun {
    pub key: String,
    pub label: String,
    pub start: usize,
    pub count: usize,
}

pub fn display_time(iso: &str) -> String {
    if partial_capture(iso).is_some() {
        return group_label(iso);
    }
    let num = |r: std::ops::Range<usize>| iso.get(r).and_then(|v| v.parse::<u32>().ok());
    let (Some(y), Some(mo), Some(d)) = (num(0..4), num(5..7), num(8..10)) else { return iso.to_string() };
    let Some(month) = MONTHS.get((mo as usize).wrapping_sub(1)) else { return iso.to_string() };
    let date = format!("{month} {d}, {y}");
    // Require `:` before seconds so `+02:00` zone hours aren't read as seconds.
    let secs = if iso.get(16..17) == Some(":") { num(17..19) } else { None };
    match (num(11..13), num(14..16), secs) {
        (Some(h), Some(mi), s) => {
            let (h12, ampm) = match h {
                0 => (12, "AM"),
                1..=11 => (h, "AM"),
                12 => (12, "PM"),
                _ => (h - 12, "PM"),
            };
            format!("{date} at {h12}:{mi:02}:{:02} {ampm}", s.unwrap_or(0))
        }
        _ => date,
    }
}

pub fn group_label(key: &str) -> String {
    let month = |k: &str| k.get(5..7).and_then(|m| m.parse::<usize>().ok()).and_then(|m| MONTHS.get(m.wrapping_sub(1)));
    let year = key.get(..4).unwrap_or(key);
    match key.len() {
        10 => match (weekday(key), month(key), key.get(8..10).and_then(|d| d.parse::<u32>().ok())) {
            (Some(w), Some(m), Some(d)) => format!("{w}, {d} {m} {year}"),
            _ => key.to_string(),
        },
        7 => month(key).map(|m| format!("{m} {year}")).unwrap_or_else(|| key.to_string()),
        4 => key.to_string(),
        _ => "Unknown Date".into(),
    }
}

impl Catalog {
    /// Group `ids` into consecutive date runs; stack members inherit their first member's group.
    pub fn date_runs(&self, ids: &[PhotoId], key: SortKey, by: GroupBy) -> Vec<DateRun> {
        if !groups_by_date(key, by) || ids.is_empty() {
            return Vec::new();
        }
        date_runs_of(ids, &self.stack_index(), |_, id| self.date_group(id, key, by))
    }

    pub fn date_group(&self, id: PhotoId, key: SortKey, by: GroupBy) -> String {
        let Some(p) = self.photo(id) else { return String::new() };
        let d = match key {
            SortKey::CaptureDate => p.captured.as_deref(),
            SortKey::ImportDate => Some(p.imported.as_str()),
            SortKey::EditDate => p.edited.as_deref(),
            _ => None,
        };
        let d = d.map(capture_start);
        d.as_deref().filter(|d| iso_seconds(d.get(..10).unwrap_or("")).is_some()).and_then(|d| d.get(..by.prefix())).unwrap_or("").to_string()
    }
}

pub fn groups_by_date(key: SortKey, by: GroupBy) -> bool {
    by != GroupBy::None && matches!(key, SortKey::CaptureDate | SortKey::ImportDate | SortKey::EditDate)
}

pub fn date_runs_of<K: AsRef<str>>(
    ids: &[PhotoId],
    stacks: &std::collections::HashMap<PhotoId, (crate::StackId, usize)>,
    mut group: impl FnMut(usize, PhotoId) -> K,
) -> Vec<DateRun> {
    let mut runs: Vec<DateRun> = Vec::new();
    let mut stack_key: std::collections::HashMap<crate::StackId, String> = Default::default();
    for (i, id) in ids.iter().enumerate() {
        let own;
        let k: &str = match stacks.get(id) {
            Some((sid, _)) => stack_key.entry(*sid).or_insert_with(|| group(i, *id).as_ref().to_string()),
            None => {
                own = group(i, *id);
                own.as_ref()
            }
        };
        match runs.last_mut() {
            Some(r) if r.key == k => r.count += 1,
            _ => runs.push(DateRun { label: group_label(k), key: k.to_string(), start: i, count: 1 }),
        }
    }
    runs
}

/// Extract first valid `YYYY-MM-DD[THH:MM[:SS]]` (years 1800–2199) from filename; missing time defaults to 00:00:00.
pub fn date_from_filename(name: &str) -> Option<String> {
    let b = name.as_bytes();
    let is_digit = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    let two = |i: usize| -> Option<u32> {
        let d = b.get(i..i.checked_add(2)?)?;
        d.iter().all(u8::is_ascii_digit).then(|| u32::from(d[0] - b'0') * 10 + u32::from(d[1] - b'0'))
    };
    // one optional separator from `seps` at `i`: where the next field starts
    let sep = |i: usize, seps: &[u8]| if b.get(i).is_some_and(|c| seps.contains(c)) { i + 1 } else { i };
    for start in 0..b.len() {
        if !is_digit(start) || (start > 0 && is_digit(start - 1)) {
            continue;
        }
        let Some(year) = b.get(start..start + 4).filter(|d| d.iter().all(u8::is_ascii_digit)) else { continue };
        let year = year.iter().fold(0i32, |a, d| a * 10 + i32::from(d - b'0'));
        if !(1800..=2199).contains(&year) {
            continue;
        }
        let i = start + 4;
        let date_sep = b.get(i).copied().filter(|c| b"-_. ".contains(c));
        let i = if date_sep.is_some() { i + 1 } else { i };
        let Some(month) = two(i) else { continue };
        // the same separator between month and day as between year and month
        let i = i + 2;
        let i = match date_sep {
            Some(c) if b.get(i) == Some(&c) => i + 1,
            Some(_) => continue,
            None => i,
        };
        let Some(day) = two(i) else { continue };
        let Some(date) = chrono::NaiveDate::from_ymd_opt(year, month, day) else { continue };
        let end = i + 2;
        let time = (|| {
            let i = sep(end, b"T_-. ");
            let h = two(i)?;
            let i = sep(i + 2, b"-_.:");
            let m = two(i)?;
            let j = sep(i + 2, b"-_.:");
            let s = two(j).unwrap_or(0);
            chrono::NaiveTime::from_hms_opt(h, m, s)
        })();
        let time = match time {
            Some(t) => t,
            // Reject dates immediately followed by another digit (e.g. `202609211`).
            None if is_digit(end) => continue,
            None => chrono::NaiveTime::MIN,
        };
        return Some(date.and_time(time).format("%Y-%m-%dT%H:%M:%S").to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn instant_reads_the_zone_and_no_zone_is_utc() {
        use super::{instant, iso_seconds};
        let utc = iso_seconds("2026-04-01T08:00:00");
        assert!(utc.is_some());
        assert_eq!(instant("2026-04-01T08:00:00"), utc);
        assert_eq!(instant("2026-04-01T08:00:00Z"), utc);
        assert_eq!(instant("2026-04-01T10:00:00+02:00"), utc);
        assert_eq!(instant(" 2026-04-01T03:00:00.250-05:00 "), utc);
        assert_eq!(instant("garbage"), None);
    }

    #[test]
    fn date_from_filename_reads_common_names() {
        use super::date_from_filename as f;
        assert_eq!(f("IMG_20260921_143000.jpg").as_deref(), Some("2026-09-21T14:30:00"));
        assert_eq!(f("2026-09-21-12-00-00.raw").as_deref(), Some("2026-09-21T12:00:00"));
        assert_eq!(f("PXL_20260921_143000123.jpg").as_deref(), Some("2026-09-21T14:30:00"));
        assert_eq!(f("IMG-20260921-WA0001.jpg").as_deref(), Some("2026-09-21T00:00:00"));
        assert_eq!(f("2026-09-21 14.30.15.heic").as_deref(), Some("2026-09-21T14:30:15"));
        assert_eq!(f("Screenshot 2026-09-21 at 14.30.jpg").as_deref(), Some("2026-09-21T00:00:00"));
        assert_eq!(f("scan_19850704.tif").as_deref(), Some("1985-07-04T00:00:00"));
        // no date, impossible dates, numbers that only look like one
        for name in ["DSC_1234.NEF", "IMG_20260230_120000.jpg", "202609211.jpg", "2026-09_21.jpg", "", "_DSC9999.ARW", "30000101.jpg"] {
            assert_eq!(f(name), None, "{name}");
        }
        // a bad time leaves the date at midnight
        assert_eq!(f("20260921_256100.jpg").as_deref(), Some("2026-09-21T00:00:00"));
    }

    #[test]
    fn date_from_filename_never_panics_on_hostile_names() {
        for name in [
            "2",
            "20",
            "2026",
            "2026-",
            "2026-0",
            "2026-09-",
            "2026-09-2",
            "20260921T",
            "20260921T1",
            "20260921T12:",
            "é2026ü09ö21",
            "\u{0}2026\u{0}",
            "9999999999999999999999",
        ] {
            let _ = super::date_from_filename(name);
        }
        let long = "2".repeat(100_000);
        assert_eq!(super::date_from_filename(&long), None);
    }

    use super::*;
    use crate::{Op, Photo, Source};

    #[test]
    fn shift_refuses_a_time_it_cant_fully_read() {
        for bad in [
            "2026-01-01T10:0",
            "2026-01-01T10",
            "2026-01-01T",
            "2026-01-01T10:00:xx",
            "2026-01-01T10:00:0",
            "2026-01-01T10:00:00+",
            "2026-01-01T10:00:00+2",
            "2026-01-01T10:00:00+02:0",
            "2026-01-01T10:00:00.",
            "2026-01-01T10:00:00.5.5",
            "2026-01-01T10:00.5",
            "2026-01-01T10:00:00ZZ",
            "2026-01-01T10:00:00 and more",
            "2026-01-01T10:00 and more",
            "2026-01-01x10:00:00",
            "2026/01/01T10:00:00",
        ] {
            assert_eq!(shift_iso(bad, 3600), None, "{bad} doesn't fully read, so it must not be written back");
        }
        // multi-byte characters where the time, the seconds and the zone start never panic
        for at in [11, 16, 18, 21] {
            let mut s = String::from("2026-01-01T10:00:00+02:00");
            s.replace_range(at..at + 1, "é");
            assert_eq!(shift_iso(&s, 3600), None, "{s}");
            assert_eq!(shift_iso(s.get(..at + 2).unwrap(), 3600), None, "{s}");
        }
    }

    #[test]
    fn shift_keeps_a_fraction_and_zone_and_reads_back() {
        for (from, to) in [
            ("2026-01-01", "2026-01-01T01:00:00"),
            (" 2026-01-01T10:00 ", "2026-01-01T11:00:00"),
            ("2026-01-01 10:00:30", "2026-01-01T11:00:30"),
            ("2026-01-01T10:00:30.5", "2026-01-01T11:00:30.5"),
            ("2026-01-01T10:00:30Z", "2026-01-01T11:00:30Z"),
            ("2026-01-01T10:00:30+02:00", "2026-01-01T11:00:30+02:00"),
            ("2026-01-01T10:00:30-0500", "2026-01-01T11:00:30-0500"),
            ("2026-01-01T10:00:30+02", "2026-01-01T11:00:30+02"),
            ("2026-01-01T10:00:30.125+02:00", "2026-01-01T11:00:30.125+02:00"),
        ] {
            assert_eq!(shift_iso(from, 3600).as_deref(), Some(to), "{from}");
            assert_eq!(shift_iso(to, 0).as_deref(), Some(to), "{to} reads back");
        }
    }

    /// Sorting, grouping and date rules read with `iso_seconds`, which stays lenient: only the
    /// write path refuses what it can't fully read.
    #[test]
    fn reading_stays_lenient_for_sorting() {
        let at_ten = iso_seconds("2026-01-01T10:00:00");
        assert_eq!(iso_seconds("2026-01-01T10:00:00 and more"), at_ten);
        assert_eq!(iso_seconds("2026-01-01T10:00:xx"), at_ten);
        assert_eq!(iso_seconds("2026-01-01T10:0"), iso_seconds("2026-01-01"));
    }

    #[test]
    fn display_time_ignores_zone_offset_without_seconds() {
        assert_eq!(display_time("2022-03-30T22:11+02:00"), "March 30, 2022 at 10:11:00 PM");
        assert_eq!(display_time("2022-03-30T22:11-05:00"), "March 30, 2022 at 10:11:00 PM");
        assert_eq!(display_time("2022-03-30T22:11Z"), "March 30, 2022 at 10:11:00 PM");
        assert_eq!(display_time("2022-03-30T22:11:11"), "March 30, 2022 at 10:11:11 PM");
        // as the Info panel shows them: midnight is 12 AM, a date alone has no time, anything else is shown as it is
        assert_eq!(display_time("2022-03-30T22:05:01.5-04:00"), "March 30, 2022 at 10:05:01 PM");
        assert_eq!(display_time("2022-01-02T00:00:00"), "January 2, 2022 at 12:00:00 AM");
        assert_eq!(display_time("2022-07-04"), "July 4, 2022");
        assert_eq!(display_time("someday"), "someday");
    }

    #[test]
    fn calendar() {
        assert_eq!(civil(0), "1970-01-01T00:00:00");
        assert_eq!(civil(951_782_400), "2000-02-29T00:00:00");
        // A year past 9999 keeps the plain zero-padded year (no `+`), as the old `{y:04}` did.
        assert_eq!(civil(253_402_300_800), "10000-01-01T00:00:00");
        // Beyond chrono's year range the old `civil_from_days` still converted; pin that output
        // (never the epoch) in both directions and at the i64 extremes.
        assert_eq!(civil(10_000_000_000_000), "318857-05-20T17:46:40");
        assert_eq!(civil(-10_000_000_000_000), "-314918-08-13T06:13:20");
        assert_eq!(civil(i64::MAX), "292277026596-12-04T15:30:07");
        assert_eq!(civil(i64::MIN), "-292277022657-01-27T08:29:52");
        // the same instant in this computer's zone, with its offset; nothing outside 1970..=9999
        // (a day in from both ends: the first and last instants fall outside 1970..=9999 in a zone
        // west or east of UTC)
        for secs in [86_400, 951_782_400, 1_777_630_830, 253_402_300_799 - 86_400] {
            let d = chrono::DateTime::parse_from_rfc3339(&local(secs).unwrap()).unwrap();
            assert_eq!(d.timestamp(), secs);
            assert_eq!(d.offset().local_minus_utc(), d.with_timezone(&chrono::Local).offset().local_minus_utc());
        }
        assert_eq!(local(-1), None);
        assert_eq!(local(253_402_300_800), None);
        assert_eq!(local(i64::MIN), None);
        assert_eq!(weekday("2026-09-30"), Some("Wednesday"));
        assert_eq!(weekday("2026-10-01T09:00:00"), Some("Thursday"));
        assert_eq!(weekday("2000-02-29"), Some("Tuesday"));
        assert_eq!([days_in_month(2026, 2), days_in_month(2028, 2), days_in_month(1900, 2), days_in_month(2000, 2)], [28, 29, 28, 29]);
        assert_eq!([days_in_month(2026, 4), days_in_month(2026, 12), days_in_month(0, 1)], [30, 31, 31]);
        assert_eq!([days_in_month(2026, 0), days_in_month(2026, 13), days_in_month(i32::MAX, 12)], [0, 0, 0]);
        assert_eq!(group_label("2026-09-29"), "Tuesday, 29 September 2026");
        assert_eq!(group_label("2026-02"), "February 2026");
        assert_eq!(group_label("2026"), "2026");
        assert_eq!(group_label(""), "Unknown Date");
        // non-ASCII keys of a date's length used to be sliced mid-character
        assert_eq!(group_label("2024-01é0"), "2024-01é0");
        assert_eq!(group_label("202é01"), "January 202é01");
        assert_eq!(shift_iso("2026-12-31T23:30:00", 3600).as_deref(), Some("2027-01-01T00:30:00"));
        assert_eq!(shift_iso("2026-03-01T00:00:00.25+02:00", -1).as_deref(), Some("2026-02-28T23:59:59.25+02:00"));
        assert_eq!(shift_iso("nope", 5), None);
        // hostile shifts never overflow, and a result outside years 0000–9999 (which no ISO date
        // here can read back) is refused rather than stored
        for secs in [i64::MAX, i64::MIN, i64::MAX / 2, -(i64::MAX / 2)] {
            assert_eq!(shift_iso("2026-01-01T00:00:00", secs), None, "{secs}");
        }
        assert_eq!(shift_iso("9999-12-31T23:59:59", 1), None);
        assert_eq!(shift_iso("0000-01-01T00:00:00", -1), None);
        assert_eq!(shift_iso("9999-12-31T23:59:58", 1).as_deref(), Some("9999-12-31T23:59:59"));
        assert_eq!(normalize_iso("2026-04-01 10:05").as_deref(), Some("2026-04-01T10:05:00"));
        assert_eq!(normalize_iso("2026-02-30"), None);
    }

    #[test]
    fn normalize_iso_rejects_a_truncated_time() {
        for s in ["2026-04-01 9:30", "2026-04-01T10", "2026-04-01 10:5"] {
            assert_eq!(normalize_iso(s), None, "{s}");
        }
        assert_eq!(normalize_iso("2026-04-01 09:30").as_deref(), Some("2026-04-01T09:30:00"));
        assert_eq!(normalize_iso("2026-04-01").as_deref(), Some("2026-04-01T00:00:00"));
    }

    #[test]
    fn shift_refuses_impossible_dates() {
        assert_eq!(shift_iso("2026-02-30T10:00:00", 60), None);
        assert_eq!(shift_iso("2026-02-29T10:00:00", 0), None);
        assert_eq!(shift_iso("2026-04-31T10:00:00", 0), None);
        assert_eq!(shift_iso("2024-02-29T10:00:00", 0).as_deref(), Some("2024-02-29T10:00:00"));
    }

    #[test]
    fn shift_keeps_the_zone_of_a_time_without_seconds() {
        assert_eq!(shift_iso("2026-01-01T10:00+02:00", 3600).as_deref(), Some("2026-01-01T11:00:00+02:00"));
        assert_eq!(shift_iso("2026-01-01T10:00Z", 60).as_deref(), Some("2026-01-01T10:01:00Z"));
        assert_eq!(shift_iso("2026-01-01T10:00", 3600).as_deref(), Some("2026-01-01T11:00:00"));
        assert_eq!(shift_iso("2026-01-01T10:00:30+02:00", 3600).as_deref(), Some("2026-01-01T11:00:30+02:00"));
        assert_eq!(shift_iso("2026-01-01T10:00:00.5-05:00", 3600).as_deref(), Some("2026-01-01T11:00:00.5-05:00"));
        assert_eq!(shift_iso("2026-01-01T10:00:00-0500", 60).as_deref(), Some("2026-01-01T10:01:00-0500"));
        assert_eq!(shift_iso("2026-01-01", 3600).as_deref(), Some("2026-01-01T01:00:00"), "a date gets a time");
        assert_eq!(iso_seconds("2026-01-01T10:00+02:00"), iso_seconds("2026-01-01T10:00"), "+02 is the zone, not 2 seconds");
        let shifted = shift_iso("2026-01-01T10:00+02:00", 3600).unwrap();
        assert_eq!(shift_iso(&shifted, 0).as_deref(), Some(shifted.as_str()), "the result reads back");
    }

    #[test]
    fn shifting_a_malformed_time_never_panics() {
        for bad in [
            "2026-01-01T10:0",
            "2026-01-01T10:00+",
            "2026-01-01T10:00:00+2",
            "2026-01-01T10:00é",
            "2026-01-01T10:00:0é",
            "2026-01-01T10:00:00+0é:00",
            "2026-01-01T",
            "2026-01-01Té",
        ] {
            for secs in [0, 3600, -86_400, i64::MAX, i64::MIN] {
                let _ = shift_iso(bad, secs);
            }
        }
        assert_eq!(shift_iso("nope+02:00", 3600), None);
    }

    #[test]
    fn runs_by_day_month_year_keep_stacks_together() {
        let mut c = Catalog::new();
        let times = ["2026-09-30T18:00:00", "2026-09-30T09:00:00", "2026-09-29T23:59:00", "2026-08-01T10:00:00", "2025-12-31T10:00:00", ""];
        let mut ids = Vec::new();
        for t in times {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::Demo { scene: 1 }, "a.jpg", "JPEG", 3, 2, "2026-10-01T00:00:00");
            p.captured = (!t.is_empty()).then(|| t.to_string());
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            ids.push(id);
        }
        let shape = |r: &[DateRun]| r.iter().map(|r| (r.key.clone(), r.start, r.count)).collect::<Vec<_>>();
        let day = c.date_runs(&ids, SortKey::CaptureDate, GroupBy::Day);
        // the undated photo is grouped under Unknown Date
        assert_eq!(
            shape(&day),
            vec![
                ("2026-09-30".into(), 0, 2),
                ("2026-09-29".into(), 2, 1),
                ("2026-08-01".into(), 3, 1),
                ("2025-12-31".into(), 4, 1),
                (String::new(), 5, 1)
            ]
        );
        assert_eq!(day[0].label, "Wednesday, 30 September 2026");
        assert_eq!(day[4].label, "Unknown Date");
        assert_eq!(c.date_runs(&ids, SortKey::CaptureDate, GroupBy::Auto), day);
        assert_eq!(
            shape(&c.date_runs(&ids, SortKey::CaptureDate, GroupBy::Month)),
            vec![("2026-09".into(), 0, 3), ("2026-08".into(), 3, 1), ("2025-12".into(), 4, 1), (String::new(), 5, 1)]
        );
        assert_eq!(
            shape(&c.date_runs(&ids, SortKey::CaptureDate, GroupBy::Year)),
            vec![("2026".into(), 0, 4), ("2025".into(), 4, 1), (String::new(), 5, 1)]
        );
        assert!(c.date_runs(&ids, SortKey::FileName, GroupBy::Day).is_empty());
        assert!(c.date_runs(&ids, SortKey::CaptureDate, GroupBy::None).is_empty());
        // edit date: unedited photos have no date
        let r = c.date_runs(&ids, SortKey::EditDate, GroupBy::Day);
        assert_eq!(shape(&r), vec![(String::new(), 0, 6)]);
        assert_eq!(r[0].label, "Unknown Date");
        // a stack spanning midnight stays in its first member's group
        let op = c.group_ops(ids[1], &[ids[1], ids[2]], false).unwrap();
        c.apply(op).unwrap();
        let arranged = c.arrange_stacks(&ids[..5]);
        assert_eq!(
            shape(&c.date_runs(&arranged, SortKey::CaptureDate, GroupBy::Day))[..2],
            [("2026-09-30".into(), 0, 3), ("2026-08-01".into(), 3, 1)]
        );
    }

    /// A year or a month alone (`1983`, `1983-04`: a scanned print's date) and nothing else.
    #[test]
    fn a_partial_capture_time_is_a_year_or_a_month_alone() {
        assert_eq!(partial_capture("1983"), Some((1983, None)));
        assert_eq!(partial_capture("1983-04"), Some((1983, Some(4))));
        for not in [
            "",
            "0000",
            "0000-00",
            "1983-00",
            "1983-13",
            "1983-4",
            "1983-04-",
            "198",
            "19830",
            " 1983",
            "1983 ",
            "1983-04-12",
            "１９８３",
            "1983-０4",
            "198０",
            "garbage",
        ] {
            assert_eq!(partial_capture(not), None, "{not}");
        }
        assert_eq!(capture_start("1983"), "1983-01-01T00:00:00");
        assert_eq!(capture_start("1983-04"), "1983-04-01T00:00:00");
        assert_eq!(capture_start("2024-01-16T12:34:56Z"), "2024-01-16T12:34:56Z");
        assert_eq!(display_time("1983"), "1983");
        assert_eq!(display_time("1983-04"), "April 1983");
    }

    /// A catalog with one photo per `(capture time, import time)`, each stored through `SetCaptured`.
    fn dated(times: &[(&str, &str)]) -> (Catalog, Vec<PhotoId>) {
        let mut c = Catalog::new();
        let mut ids = Vec::new();
        for (captured, imported) in times {
            let id = c.alloc_photo_id();
            let p = Photo::new(id, Source::Demo { scene: 1 }, "a.jpg", "JPEG", 3, 2, imported);
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            c.apply(Op::SetCaptured { id, captured: Some((*captured).into()) }).unwrap();
            ids.push(id);
        }
        (c, ids)
    }

    const PERIODS: [(&str, &str); 6] = [
        ("1983-04-01T00:00:01", "2026-10-01T00:00:00"),
        ("1983-04", "2026-10-01T00:00:00"),
        ("1983-03-31T23:59:59", "2026-10-01T00:00:00"),
        ("1983", "2026-10-01T00:00:00"),
        ("1982-12-31T23:59:59", "2026-10-01T00:00:00"),
        ("1984-01", "2026-10-01T00:00:00"),
    ];

    /// The library holds a partial capture time as stated, and still refuses what isn't a date.
    #[test]
    fn a_partial_capture_time_is_held_as_stated() {
        let (mut c, ids) = dated(&PERIODS);
        assert_eq!(c.photo(ids[1]).unwrap().captured.as_deref(), Some("1983-04"));
        for bad in ["1983-13", "0000-00", "0000", "text", "１９８３"] {
            assert!(c.apply(Op::SetCaptured { id: ids[0], captured: Some(bad.into()) }).is_err(), "{bad}");
        }
    }

    /// Sorted by capture date, a partial time is the start of its period, ahead of every time in it
    /// (as a day alone, `1983-04-01`, comes before its times): even one imported later than a photo
    /// taken at midnight on the 1st.
    #[test]
    fn a_partial_capture_time_sorts_as_the_start_of_its_period() {
        let mut times = PERIODS.to_vec();
        times[1].1 = "2026-10-02T00:00:00";
        times.push(("1983-04-01T00:00:00", "2026-10-01T00:00:00"));
        let (c, _) = dated(&times);
        for ascending in [true, false] {
            let sort = crate::Sort { key: SortKey::CaptureDate, ascending, ..Default::default() };
            let mut order: Vec<_> =
                c.query(&crate::Filter::default(), &sort).iter().map(|id| c.photo(*id).unwrap().captured.clone().unwrap()).collect();
            if !ascending {
                order.reverse();
            }
            assert_eq!(
                order,
                ["1982-12-31T23:59:59", "1983", "1983-03-31T23:59:59", "1983-04", "1983-04-01T00:00:00", "1983-04-01T00:00:01", "1984-01"]
            );
            let mut by_order: Vec<_> = c.photos().collect();
            by_order.sort_by(|a, b| sort.order(a, b));
            let by_order: Vec<_> = by_order.iter().map(|p| p.id).collect();
            assert_eq!(by_order, c.query(&crate::Filter::default(), &sort), "Sort::order agrees with the query");
        }
    }

    /// Date headers and the By Date section put a partial time at the start of its period.
    #[test]
    fn a_partial_capture_time_groups_at_the_start_of_its_period() {
        let (c, ids) = dated(&PERIODS);
        let group = |id, by| c.date_group(id, SortKey::CaptureDate, by);
        assert_eq!(
            (group(ids[1], GroupBy::Year), group(ids[1], GroupBy::Month), group(ids[1], GroupBy::Day)),
            ("1983".into(), "1983-04".into(), "1983-04-01".into())
        );
        assert_eq!((group(ids[3], GroupBy::Month), group(ids[3], GroupBy::Day)), ("1983-01".into(), "1983-01-01".into()));
        let by_date = c.date_groups();
        let y1983 = by_date.iter().find(|g| g.year == "1983").unwrap();
        assert_eq!(y1983.count, 4, "{by_date:?}");
        assert!(y1983.months.contains(&("1983-04".into(), 2)), "{by_date:?}");
        assert!(y1983.months.contains(&("1983-01".into(), 1)), "{by_date:?}");
    }

    /// Date filters and smart-collection rules read a partial time as the start of its period.
    #[test]
    fn a_partial_capture_time_meets_filters_and_rules_as_the_start_of_its_period() {
        let (c, ids) = dated(&PERIODS);
        let sort = crate::Sort { key: SortKey::CaptureDate, ascending: true, ..Default::default() };
        let matching = |f: crate::Filter| {
            let mut found: Vec<_> = c.query(&f, &sort).iter().map(|id| c.photo(*id).unwrap().captured.clone().unwrap()).collect();
            found.sort();
            found
        };
        assert_eq!(matching(crate::Filter { date: Some("1983-04-01".into()), ..Default::default() }), ["1983-04", "1983-04-01T00:00:01"]);
        assert_eq!(
            matching(crate::Filter { date_from: Some("1983-04-01".into()), date_to: Some("1983-04-30".into()), ..Default::default() }),
            ["1983-04", "1983-04-01T00:00:01"]
        );
        assert_eq!(matching(crate::Filter { text: "date:1983-01".into(), ..Default::default() }), ["1983"]);
        let rule = |op: &str, value: serde_json::Value| {
            let set: crate::RuleSet =
                serde_json::from_value(serde_json::json!({"match": "all", "rules": [{"field": "captureDate", "op": op, "value": value}]})).unwrap();
            set.matches(c.photo(ids[1]).unwrap(), &c)
        };
        assert!(rule("is", "1983-04".into()));
        assert!(rule("is", "1983".into()));
        assert!(rule("is", "1983-04-01".into()));
        assert!(!rule("is", "1983-03".into()));
        assert!(rule("between", serde_json::json!(["1983-04-01", "1983-04-30"])));
        assert!(!rule("after", "1983-04-01T00:00:01".into()));
    }

    /// A year or a month alone has no time of day, so photos dated to the same one are not a burst.
    #[test]
    fn partial_capture_times_are_not_stacked_by_time() {
        let mut c = Catalog::new();
        let mut ids = Vec::new();
        for (i, t) in ["1983", "1983", "1983-04", "1983-04"].iter().enumerate() {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::Demo { scene: 1 }, &format!("{i}.jpg"), "JPEG", 3, 2, "2026-10-01T00:00:00");
            p.captured = Some((*t).into());
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            ids.push(id);
        }
        assert!(c.auto_stack_groups(&ids, 60.0).is_empty());
    }

    #[test]
    fn valid_date_prefix_checks_calendar_and_shape() {
        for ok in ["2026", "0000", "2026-01", "2026-12", "2026-11-30", "2024-02-29"] {
            assert!(valid_date_prefix(ok), "{ok}");
        }
        for bad in ["", "202", "20265", "20x6", "é202", "2026-00", "2026-13", "2026/05", "2025-02-29", "2026-02-30", "2026-1-1", "2026-11-30T10:00"]
        {
            assert!(!valid_date_prefix(bad), "{bad}");
        }
    }
}

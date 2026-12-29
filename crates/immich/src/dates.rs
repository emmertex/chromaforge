//! The dates sent to Immich (`fileCreatedAt`, `fileModifiedAt`): an ISO 8601 date-time in UTC,
//! `YYYY-MM-DDTHH:MM:SS.sssZ`.
//!
//! A catalog's capture time comes as the file had it: with or without a zone, with or without
//! fractions of a second (a Canon raw's sub-second time gives `2026-12-23T10:17:33.050`). Immich
//! 4.0.1 refuses a date-time without a zone ("Invalid input: expected ISO 8601 datetime string"), so
//! every photo whose capture time had fractions and no zone failed to upload; one at a whole second
//! got `.000Z` added and went through. A time with a zone is turned to UTC; one without is sent as
//! it reads, marked UTC, as the whole-second ones always were.

use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};

/// `t` (a catalog date-time, see the module docs) as Immich takes it. Text that isn't a date-time
/// is returned as it is: the server's refusal then names it.
pub fn upload_time(t: &str) -> String {
    let t = t.trim();
    if let Ok(d) = DateTime::parse_from_rfc3339(t) {
        return d.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Millis, true);
    }
    // a zone written without its colon (`+1100`), or a space for the `T`
    for f in ["%Y-%m-%dT%H:%M:%S%.f%z", "%Y-%m-%d %H:%M:%S%.f%z"] {
        if let Ok(d) = DateTime::parse_from_str(t, f) {
            return d.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Millis, true);
        }
    }
    for f in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M"] {
        if let Ok(d) = NaiveDateTime::parse_from_str(t, f) {
            return d.and_utc().to_rfc3339_opts(SecondsFormat::Millis, true);
        }
    }
    t.to_string()
}

#[cfg(test)]
mod tests {
    use super::upload_time;

    #[test]
    fn every_capture_time_goes_out_as_utc_with_milliseconds() {
        for (from, to) in [
            // a Canon raw's sub-second capture time, no zone: what Immich 4.0.1 refused
            ("2026-12-23T10:17:33.050", "2026-12-23T10:17:33.050Z"),
            ("2026-12-23T10:17:37.83", "2026-12-23T10:17:37.830Z"),
            // whole seconds, no zone: as before
            ("2026-12-23T11:00:05", "2026-12-23T11:00:05.000Z"),
            // a zone: the same instant in UTC
            ("2026-12-23T10:17:33+11:00", "2026-12-22T23:17:33.000Z"),
            ("2026-12-23T10:17:33.5+11:00", "2026-12-22T23:17:33.500Z"),
            ("2026-12-23T10:17:33+1100", "2026-12-22T23:17:33.000Z"),
            ("2019-06-01T08:00:00-03:00", "2019-06-01T11:00:00.000Z"),
            ("2026-12-23T10:17:33Z", "2026-12-23T10:17:33.000Z"),
            ("2026-12-23T10:17:33.123456Z", "2026-12-23T10:17:33.123Z"),
            // a space for the T, and minutes only
            ("2026-12-23 10:17:33", "2026-12-23T10:17:33.000Z"),
            ("2026-12-23T10:17", "2026-12-23T10:17:00.000Z"),
        ] {
            assert_eq!(upload_time(from), to, "{from}");
        }
    }

    #[test]
    fn what_isnt_a_date_time_is_sent_as_it_is() {
        assert_eq!(upload_time("not a date"), "not a date");
    }
}

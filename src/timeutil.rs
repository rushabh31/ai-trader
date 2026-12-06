//! Time helpers. The journal stores UTC timestamps as `YYYY-MM-DDTHH:MM:SS+00:00`
//! (Python's `isoformat(timespec="seconds")`), and daily caps, cooldowns and the review
//! window compare those strings, so the format must match the Python writers exactly.

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};
use chrono_tz::America::New_York;
use chrono_tz::Tz;

pub const MARKET_TZ: Tz = New_York;

pub fn now() -> DateTime<Utc> {
    Utc::now()
}

/// `2026-12-05T14:30:00+00:00`
pub fn iso(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
}

/// Market-timezone ISO (`2026-12-05T00:00:00-05:00`), as Python's `astimezone(MARKET_TZ).isoformat()`.
pub fn iso_market(dt: DateTime<Utc>) -> String {
    dt.with_timezone(&MARKET_TZ).format("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

/// Parse an ISO timestamp with `Z`, an offset, or none (taken as UTC). Fractions allowed.
pub fn parse(value: &str) -> Option<DateTime<Utc>> {
    let v = value.trim();
    if v.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(v) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(dt) = DateTime::parse_from_str(v, "%Y-%m-%dT%H:%M:%S%.f%:z") {
        return Some(dt.with_timezone(&Utc));
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(n) = NaiveDateTime::parse_from_str(v, fmt) {
            return Some(Utc.from_utc_datetime(&n));
        }
    }
    if let Ok(d) = NaiveDate::parse_from_str(v, "%Y-%m-%d") {
        return Some(Utc.from_utc_datetime(&d.and_hms_opt(0, 0, 0)?));
    }
    None
}

pub fn parse_json(value: &serde_json::Value) -> Option<DateTime<Utc>> {
    value.as_str().and_then(parse)
}

/// Midnight US/Eastern of the trading day containing `now`, in UTC.
pub fn market_midnight(now: DateTime<Utc>) -> DateTime<Utc> {
    let local = now.with_timezone(&MARKET_TZ);
    let midnight = local
        .with_hour(0)
        .and_then(|d| d.with_minute(0))
        .and_then(|d| d.with_second(0))
        .and_then(|d| d.with_nanosecond(0))
        .unwrap_or(local);
    midnight.with_timezone(&Utc)
}

pub fn minutes(n: i64) -> Duration {
    Duration::minutes(n)
}

/// Seconds as a float between two instants.
pub fn secs_between(later: DateTime<Utc>, earlier: DateTime<Utc>) -> f64 {
    (later - earlier).num_milliseconds() as f64 / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_matches_python_isoformat() {
        let dt = Utc.with_ymd_and_hms(2026, 3, 9, 14, 5, 7).unwrap();
        assert_eq!(iso(dt), "2026-03-09T14:05:07+00:00");
    }

    #[test]
    fn parses_variants() {
        let want = Utc.with_ymd_and_hms(2026, 3, 9, 14, 5, 7).unwrap();
        assert_eq!(parse("2026-03-09T14:05:07Z"), Some(want));
        assert_eq!(parse("2026-03-09T14:05:07+00:00"), Some(want));
        assert_eq!(parse("2026-03-09T10:05:07-04:00"), Some(want));
        assert_eq!(parse("2026-03-09T14:05:07"), Some(want));
        assert_eq!(parse("2026-03-09T14:05:07.123456Z").map(|d| d.timestamp()), Some(want.timestamp()));
        assert_eq!(parse("garbage"), None);
    }

    #[test]
    fn market_midnight_is_eastern() {
        // 03:00 UTC on Mar 10 is still Mar 9 in New York (EDT, -4).
        let dt = Utc.with_ymd_and_hms(2026, 3, 10, 3, 0, 0).unwrap();
        assert_eq!(iso(market_midnight(dt)), "2026-03-09T04:00:00+00:00");
        assert_eq!(iso_market(market_midnight(dt)), "2026-03-09T00:00:00-04:00");
    }
}

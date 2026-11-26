//! Time helpers (jiff with the bundled tz database: the server image has no zoneinfo).

use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime as Zoned};

pub fn now() -> i64 {
    Timestamp::now().as_second()
}

pub fn now_nanos() -> i64 {
    Timestamp::now().as_nanosecond() as i64
}

/// Current UTC time formatted with strftime.
pub fn utc(fmt: &str) -> String {
    Timestamp::now().strftime(fmt).to_string()
}

pub fn valid_tz(name: &str) -> bool {
    TimeZone::get(name).is_ok()
}

/// Named zone, falling back to `default`, then Europe/Berlin, then UTC.
pub fn tz(name: &str, default: &str) -> TimeZone {
    let n = if name.is_empty() { default } else { name };
    TimeZone::get(n)
        .or_else(|_| TimeZone::get("Europe/Berlin"))
        .unwrap_or(TimeZone::UTC)
}

pub fn now_in(tz: &TimeZone) -> Zoned {
    Timestamp::now().to_zoned_datetime(tz.clone())
}

/// "HH:MM" -> (hour, minute)
pub fn parse_hm(s: &str) -> Option<(i8, i8)> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m): (i8, i8) = (h.parse().ok()?, m.parse().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m) && s.trim().len() <= 5).then_some((h, m))
}

/// Unix seconds of today's local `hm` in the zone of `day` (DST gaps resolve forward).
pub fn at(day: &Zoned, hm: (i8, i8)) -> Option<i64> {
    day.time_zone()
        .to_zoned_datetime(day.date().at(hm.0, hm.1, 0, 0))
        .ok()
        .map(|z| z.timestamp().as_second())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hm() {
        assert_eq!(parse_hm("05:00"), Some((5, 0)));
        assert_eq!(parse_hm(" 23:59 "), Some((23, 59)));
        assert_eq!(parse_hm("24:00"), None);
        assert_eq!(parse_hm("5"), None);
        assert_eq!(parse_hm("05:000"), None);
    }

    #[test]
    fn zones() {
        assert!(valid_tz("Europe/Berlin"));
        assert!(!valid_tz("Mars/Base"));
        let z = Timestamp::from_second(1_795_651_200)
            .unwrap()
            .to_zoned_datetime(tz("", "Europe/Berlin"));
        // 05:00 Berlin in November is 04:00 UTC
        let t = at(&z, (5, 0)).unwrap();
        assert_eq!(Timestamp::from_second(t).unwrap().strftime("%H:%M").to_string(), "04:00");
    }
}

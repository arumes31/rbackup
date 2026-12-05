//! Per-job policies evaluated by the server: GFS retention and bandwidth windows.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Grandfather-father-son retention: besides the newest N restore points, keep the newest one
/// of each of the last `daily` days, `weekly` ISO weeks, `monthly` months and `yearly` years
/// that have a restore point. All zero = off.
#[derive(Serialize, Deserialize, Default, Clone, Copy, Debug, PartialEq)]
pub struct Gfs {
    #[serde(default)]
    pub daily: u32,
    #[serde(default)]
    pub weekly: u32,
    #[serde(default)]
    pub monthly: u32,
    #[serde(default)]
    pub yearly: u32,
}

impl Gfs {
    pub fn parse(s: &str) -> Option<Gfs> {
        serde_json::from_str::<Gfs>(s).ok().filter(|g| g.enabled())
    }

    pub fn enabled(&self) -> bool {
        self.daily + self.weekly + self.monthly + self.yearly > 0
    }

    pub fn valid(&self) -> bool {
        self.daily <= 3660 && self.weekly <= 520 && self.monthly <= 1200 && self.yearly <= 100
    }

    /// Ids (of `snaps`: id and finish time) kept by the period rules, in time zone `tz`.
    pub fn keep<'a>(&self, snaps: &'a [(String, i64)], tz: &TimeZone) -> HashSet<&'a str> {
        let mut newest_first: Vec<&(String, i64)> = snaps.iter().collect();
        newest_first.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
        let mut keep = HashSet::new();
        type Period = fn(jiff::civil::Date) -> (i32, i32, i32);
        let rules: [(u32, Period); 4] = [
            (self.daily, |d| (d.year() as i32, d.month() as i32, d.day() as i32)),
            (self.weekly, |d| {
                let w = d.iso_week_date();
                (w.year() as i32, w.week() as i32, 0)
            }),
            (self.monthly, |d| (d.year() as i32, d.month() as i32, 0)),
            (self.yearly, |d| (d.year() as i32, 0, 0)),
        ];
        for (n, period) in rules {
            let mut seen = HashSet::new();
            for (id, ts) in &newest_first {
                if seen.len() >= n as usize {
                    break;
                }
                let Ok(t) = Timestamp::from_second(*ts) else { continue };
                if seen.insert(period(t.to_zoned_datetime(tz.clone()).date())) {
                    keep.insert(id.as_str());
                }
            }
        }
        keep
    }
}

/// One bandwidth window: "<days> <HH:MM>-<HH:MM> <kbit>", e.g. "mon-fri 08:00-18:00 20000".
/// days: "*" or a comma list of days and ranges (mon,tue,...,sun; "sat,sun", "mon-fri").
/// A window whose end is before its start runs past midnight. 0 kbit = unlimited.
#[derive(Debug, PartialEq)]
pub struct BwRule {
    /// bit 0 = Monday ... bit 6 = Sunday
    days: u8,
    from: u16,
    to: u16,
    pub kbit: u64,
}

const DAY_NAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

fn minutes(s: &str) -> Option<u16> {
    crate::clock::parse_hm(s).map(|(h, m)| h as u16 * 60 + m as u16)
}

impl BwRule {
    pub fn parse(line: &str) -> Result<BwRule, String> {
        let bad = || format!("bandwidth window {line:?}: expected \"<days> HH:MM-HH:MM <kbit/s>\", e.g. \"mon-fri 08:00-18:00 20000\"");
        let parts: Vec<&str> = line.split_whitespace().collect();
        let [days, span, kbit] = parts[..] else { return Err(bad()) };
        let mut mask = 0u8;
        if days == "*" {
            mask = 0x7f;
        } else {
            let day = |d: &str| DAY_NAMES.iter().position(|n| d.eq_ignore_ascii_case(n));
            for part in days.split(',') {
                match part.split_once('-') {
                    Some((a, b)) => {
                        let (a, b) = (day(a).ok_or_else(bad)?, day(b).ok_or_else(bad)?);
                        let mut i = a;
                        loop {
                            mask |= 1 << i;
                            if i == b {
                                break;
                            }
                            i = (i + 1) % 7;
                        }
                    }
                    None => mask |= 1 << day(part).ok_or_else(bad)?,
                }
            }
        }
        let (from, to) = span.split_once('-').ok_or_else(bad)?;
        let (from, to) = (minutes(from).ok_or_else(bad)?, minutes(to).ok_or_else(bad)?);
        let kbit: u64 = kbit.parse().map_err(|_| bad())?;
        if from == to || kbit > 100_000_000 {
            return Err(bad());
        }
        Ok(BwRule {
            days: mask,
            from,
            to,
            kbit,
        })
    }

    /// Whether the window covers `weekday` (0 = Monday) at minute `m` of the day.
    fn covers(&self, weekday: u8, m: u16) -> bool {
        let on = |d: u8| self.days & (1 << (d % 7)) != 0;
        if self.from < self.to {
            on(weekday) && (self.from..self.to).contains(&m)
        } else {
            // past midnight: the part after midnight belongs to the day the window started
            (on(weekday) && m >= self.from) || (on(weekday + 6) && m < self.to)
        }
    }
}

/// Limit in kbit/s at `now`: the first window that covers it, else `base`.
pub fn bw_limit(rules: &[String], base: u64, tz: &TimeZone, now: Timestamp) -> u64 {
    let z = now.to_zoned_datetime(tz.clone());
    let weekday = z.weekday().to_monday_zero_offset() as u8;
    let m = z.hour() as u16 * 60 + z.minute() as u16;
    rules
        .iter()
        .filter_map(|l| BwRule::parse(l).ok())
        .find(|r| r.covers(weekday, m))
        .map_or(base, |r| r.kbit)
}

/// Default ignore patterns for new jobs: temporary and editor files. Each job can remove them.
pub const DEFAULT_IGNORE: &[&str] = &[
    "*.tmp",
    "*.temp",
    "*.swp",
    "*.swo",
    "*~",
    ".#*",
    "~$*",
    "*.part",
    "*.crdownload",
    ".~lock.*#",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> i64 {
        s.parse::<Timestamp>().unwrap().as_second()
    }

    #[test]
    fn gfs_keeps_the_newest_of_each_period() {
        // two runs a day over 40 days
        let mut snaps = vec![];
        for d in 0..40i64 {
            for h in [1, 13] {
                let t = ts("2026-01-01T00:00:00Z") + d * 86400 + h * 3600;
                snaps.push((format!("s{d:02}-{h:02}"), t));
            }
        }
        let tz = TimeZone::UTC;
        let g = Gfs {
            daily: 3,
            ..Default::default()
        };
        let mut k: Vec<&str> = g.keep(&snaps, &tz).into_iter().collect();
        k.sort();
        assert_eq!(k, ["s37-13", "s38-13", "s39-13"]);
        // weeks: 2026-01-01 is a Thursday (ISO week 1); the newest of each of the last 2 weeks
        let g = Gfs {
            weekly: 2,
            ..Default::default()
        };
        let mut k: Vec<&str> = g.keep(&snaps, &tz).into_iter().collect();
        k.sort();
        // newest overall (Monday 2026-02-09, week 7) and Sunday 2026-02-08 (end of week 6)
        assert_eq!(k, ["s38-13", "s39-13"]);
        // months: January and February
        let g = Gfs {
            monthly: 5,
            ..Default::default()
        };
        let mut k: Vec<&str> = g.keep(&snaps, &tz).into_iter().collect();
        k.sort();
        assert_eq!(k, ["s30-13", "s39-13"]);
        // rules combine; off when all zero
        let g = Gfs {
            daily: 1,
            yearly: 1,
            ..Default::default()
        };
        assert_eq!(g.keep(&snaps, &tz).len(), 1);
        assert!(Gfs::parse(r#"{"daily":0}"#).is_none());
        assert_eq!(Gfs::parse(r#"{"daily":7,"weekly":4}"#).unwrap().weekly, 4);
    }

    #[test]
    fn gfs_uses_the_job_time_zone() {
        // 23:30 UTC on Jan 1 is Jan 2 in Berlin: two separate days there, one day in UTC
        let snaps = vec![
            ("a".to_string(), ts("2026-01-01T10:00:00Z")),
            ("b".to_string(), ts("2026-01-01T23:30:00Z")),
        ];
        let g = Gfs {
            daily: 5,
            ..Default::default()
        };
        assert_eq!(g.keep(&snaps, &TimeZone::UTC).len(), 1);
        assert_eq!(g.keep(&snaps, &crate::clock::tz("Europe/Berlin", "UTC")).len(), 2);
    }

    #[test]
    fn bandwidth_windows() {
        let rules = vec!["mon-fri 08:00-18:00 20000".to_string(), "* 22:00-06:00 0".to_string()];
        let tz = TimeZone::UTC;
        let at = |s: &str| bw_limit(&rules, 5000, &tz, s.parse().unwrap());
        assert_eq!(at("2026-12-07T09:00:00Z"), 20000); // Monday office hours
        assert_eq!(at("2026-12-07T18:00:00Z"), 5000); // end is exclusive
        assert_eq!(at("2026-12-12T09:00:00Z"), 5000); // Saturday
        assert_eq!(at("2026-12-12T23:00:00Z"), 0); // night window
        assert_eq!(at("2026-12-13T05:59:00Z"), 0); // past midnight
        // a past-midnight window on one day only continues into the next morning
        let r = BwRule::parse("fri 22:00-02:00 100").unwrap();
        assert!(r.covers(4, 23 * 60) && r.covers(5, 60) && !r.covers(4, 60) && !r.covers(5, 23 * 60));
        // wrapping day range
        assert!(BwRule::parse("sat-mon 00:00-23:59 1").unwrap().covers(0, 0));
        for bad in [
            "mon 08:00 1",
            "xyz 08:00-09:00 1",
            "mon 08:00-08:00 1",
            "mon 8-9 1",
            "mon 08:00-09:00 -1",
        ] {
            assert!(BwRule::parse(bad).is_err(), "{bad}");
        }
    }
}

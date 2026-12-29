//! Workspace calendars use the same bundled TZif rules on every host.
//! Instants are Unix milliseconds. Parse once and reuse a Zone for a batch.

use crate::{CoreError, Result};
pub use jiff::civil::{Date, DateTime};
use jiff::{
    Timestamp,
    tz::{Offset, TimeZone},
};

#[derive(Clone, Debug)]
pub struct Zone(TimeZone);

fn invalid(message: &'static str) -> CoreError {
    CoreError::Legacy {
        status: 400,
        message: message.into(),
        code: None,
    }
}

fn bad() -> CoreError {
    invalid("时区无效")
}

fn instant(ms: i64) -> Result<Timestamp> {
    Timestamp::from_millisecond(ms).map_err(|_| invalid("时间超出范围"))
}

fn hour_minute(digits: [u8; 4]) -> Option<(i8, i8)> {
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let [a, b, c, d] = digits.map(|n| (n - b'0') as i8);
    let (hour, minute) = (10 * a + b, 10 * c + d);
    (hour < 24 && minute < 60).then_some((hour, minute))
}

fn minute(time: &str) -> Result<(i8, i8)> {
    match *time.as_bytes() {
        [a, b, b':', c, d] => hour_minute([a, b, c, d]),
        _ => None,
    }
    .ok_or_else(|| invalid("每日时间须为 HH:mm"))
}

impl Zone {
    /// Parse a case-insensitive IANA name, a legacy ICU alias, or a signed
    /// HH, HHMM or HH:MM offset. No system lookup or free-form POSIX rules.
    pub fn parse(name: &str) -> Result<Self> {
        let key = name.to_ascii_uppercase();
        if let Some(raw) = key.strip_prefix(['+', '-', '−']) {
            let parts = match raw.as_bytes() {
                [a, b] => [*a, *b, b'0', b'0'],
                [a, b, c, d] | [a, b, b':', c, d] => [*a, *b, *c, *d],
                _ => return Err(bad()),
            };
            let (h, m) = hour_minute(parts).ok_or_else(bad)?;
            let seconds = i32::from(h) * 3600 + i32::from(m) * 60;
            let sign = if key.starts_with('+') { 1 } else { -1 };
            return Ok(Self(TimeZone::fixed(
                Offset::from_seconds(sign * seconds).map_err(|_| bad())?,
            )));
        }
        if !key.is_ascii() {
            return Err(bad());
        }
        let target = match key.as_str() {
            "FACTORY" => return Err(bad()),
            "ACT" => "Australia/Darwin",
            "AET" => "Australia/Sydney",
            "AGT" => "America/Buenos_Aires",
            "ART" => "Africa/Cairo",
            "AST" => "America/Anchorage",
            "BET" => "America/Sao_Paulo",
            "BST" => "Asia/Dhaka",
            "CAT" => "Africa/Maputo",
            "CNT" => "America/St_Johns",
            "CST" => "America/Chicago",
            "CTT" => "Asia/Shanghai",
            "EAT" => "Africa/Nairobi",
            "ECT" => "Europe/Paris",
            "IET" => "America/Indianapolis",
            "IST" => "Asia/Calcutta",
            "JST" => "Asia/Tokyo",
            "MIT" => "Pacific/Apia",
            "NET" => "Asia/Yerevan",
            "NST" => "Pacific/Auckland",
            "PLT" => "Asia/Karachi",
            "PNT" => "America/Phoenix",
            "PRT" => "America/Puerto_Rico",
            "PST" | "US/PACIFIC-NEW" => "America/Los_Angeles",
            "SST" => "Pacific/Guadalcanal",
            "VST" => "Asia/Saigon",
            "CANADA/EAST-SASKATCHEWAN" => "America/Regina",
            "SYSTEMV/AST4" | "SYSTEMV/EST5" | "SYSTEMV/CST6" | "SYSTEMV/MST7" | "SYSTEMV/PST8"
            | "SYSTEMV/YST9" | "SYSTEMV/HST10" => {
                return TimeZone::posix(&key[8..]).map(Self).map_err(|_| bad());
            }
            "SYSTEMV/AST4ADT" | "SYSTEMV/EST5EDT" | "SYSTEMV/CST6CDT" | "SYSTEMV/MST7MDT"
            | "SYSTEMV/PST8PDT" | "SYSTEMV/YST9YDT" => {
                return TimeZone::posix(&format!("{},M4.5.0,M10.5.0", &key[8..]))
                    .map(Self)
                    .map_err(|_| bad());
            }
            _ => name,
        };
        let (zone, data) = jiff_tzdb::get(target).ok_or_else(bad)?;
        TimeZone::tzif(zone, data).map(Self).map_err(|_| bad())
    }

    /// The local calendar date and clock, including the reminder hour.
    pub fn wall(&self, ms: i64) -> Result<DateTime> {
        Ok(self.0.to_datetime(instant(ms)?))
    }

    /// The date in this zone. Its Display format is YYYY-MM-DD for workspace dates.
    pub fn local_date(&self, ms: i64) -> Result<Date> {
        Ok(self.wall(ms)?.date())
    }

    pub fn same_day(&self, a: i64, b: i64) -> Result<bool> {
        Ok(self.local_date(a)? == self.local_date(b)?)
    }

    /// Match the CLI supervisor's zonedEpoch, including its choice of side
    /// of a gap or fold. Probe the offset at the UTC guess, then at the
    /// first candidate. This is distinct from daily recurrence.
    pub fn at(&self, day: Date, time: &str) -> Result<i64> {
        let (hour, minute) = minute(time)?;
        let local = day.at(hour, minute, 0, 0);
        let apply = |offset: Offset| {
            offset
                .to_timestamp(local)
                .map_err(|_| invalid("时间超出范围"))
        };
        let guess = apply(Offset::UTC)?;
        let first = apply(self.0.to_offset(guess))?;
        Ok(apply(self.0.to_offset(first))?.as_millisecond())
    }

    /// First daily occurrence strictly after the given instant. Traverse
    /// actual minutes to skip gaps. During a fold, suppress a repeat when
    /// the anchor on this date already reached the target wall minute.
    pub fn next(&self, time: &str, after: i64) -> Result<i64> {
        let target = minute(time)?;
        let previous = self.wall(after)?;
        let mut at = after.div_euclid(60_000) * 60_000;
        for _ in 0..49 * 60 {
            at += 60_000;
            let p = self.wall(at)?;
            if (p.hour(), p.minute()) == target
                && (p.date() != previous.date() || (previous.hour(), previous.minute()) < target)
            {
                return Ok(at);
            }
        }
        Err(invalid("无法计算下一次每日执行时间"))
    }
}

pub fn next_daily(time: &str, zone: &str, after: i64) -> Result<i64> {
    Zone::parse(zone)?.next(time, after)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Generated from git show origin/dev:server/personal-os/<file> at d9f34a2b2
    // using Node 24.24.0 / ICU 78.3 (2026e). The bundled database is 2026c.
    #[test]
    fn routines_next_daily() {
        assert_eq!(jiff_tzdb::VERSION, Some("2026c"));
        // routines.ts nextDaily
        for (zone, time, after, next) in [
            ("America/New_York", "02:30", 1772953199999, 1773037800000),
            ("America/New_York", "01:30", 1793510940000, 1793511000000),
            ("America/New_York", "01:30", 1793511000000, 1793601000000),
            ("America/New_York", "01:30", 1793513400000, 1793514600000),
            ("Europe/Berlin", "02:05", 1774745880000, 1774829100000),
            ("Europe/Berlin", "02:30", 1792889100000, 1792978200000),
            ("Australia/Lord_Howe", "02:20", 1791041280000, 1791127200000),
            ("Pacific/Apia", "09:00", 1325239199000, 1325271600000),
            ("Pacific/Chatham", "09:00", 1800032400000, 1800040500000),
            ("+05:45", "00:00", -20700500, -20700000),
            ("-03:30", "23:59", 1767225600000, 1767238140000),
            ("Asia/Shanghai", "09:00", 1767229200000, 1767315600000),
            ("Africa/Casablanca", "09:00", 1792069200000, 1792141200000),
        ] {
            assert_eq!(
                next_daily(time, zone, after),
                Ok(next),
                "{zone} {time} {after}"
            );
        }
    }

    #[test]
    fn todos_and_knowledge_reminder_clocks() {
        // todos.ts todayForTodos and knowledge-reminders.ts clock
        let shanghai = Zone::parse("Asia/Shanghai").expect("Shanghai");
        for (zone, ms, date, hour, todo) in [
            (
                "Asia/Shanghai",
                1798732799999,
                "2026-12-31",
                23,
                "2026-12-31",
            ),
            (
                "Asia/Shanghai",
                1798732800000,
                "2027-01-01",
                0,
                "2027-01-01",
            ),
            (
                "America/New_York",
                1793511000000,
                "2026-11-01",
                1,
                "2026-11-01",
            ),
            (
                "America/New_York",
                1793514600000,
                "2026-11-01",
                1,
                "2026-11-01",
            ),
            (
                "America/New_York",
                1772953200000,
                "2026-03-08",
                3,
                "2026-03-08",
            ),
            (
                "Pacific/Chatham",
                1798712100000,
                "2027-01-01",
                0,
                "2026-12-31",
            ),
            ("-05:00", 1798693199000, "2026-12-30", 23, "2026-12-31"),
            ("Asia/Shanghai", 646845000000, "1990-07-02", 0, "1990-07-02"),
            ("+05:45", -20700500, "1969-12-31", 23, "1970-01-01"),
        ] {
            let local = Zone::parse(zone).expect(zone).wall(ms).expect("clock");
            assert_eq!(local.date().to_string(), date, "{zone}");
            assert_eq!(local.hour(), hour, "{zone}");
            assert_eq!(shanghai.local_date(ms).expect("date").to_string(), todo);
        }
        assert!(
            !shanghai
                .same_day(1798732799999, 1798732800000)
                .expect("midnight")
        );
    }

    #[test]
    fn supervisor_wall_time() {
        // cli-agents/supervisor.ts zoneOffsetMs and zonedEpoch
        for (zone, date, time, expected) in [
            ("America/New_York", "2026-03-08", "02:30", 1772951400000),
            ("America/New_York", "2026-11-01", "01:30", 1793511000000),
            ("Europe/Berlin", "2026-03-29", "02:30", 1774747800000),
            ("Europe/Berlin", "2026-10-25", "02:30", 1792891800000),
            ("Australia/Lord_Howe", "2026-10-04", "02:20", 1791042600000),
            ("Pacific/Apia", "2011-12-30", "09:00", 1325185200000),
            ("+05:45", "2026-01-01", "00:00", 1767204900000),
            ("-03:30", "2026-12-31", "23:30", 1798772400000),
            ("Asia/Shanghai", "1990-07-02", "00:10", 646845000000),
            ("UTC", "1969-12-31", "23:59", -60000),
        ] {
            let day: Date = date.parse().expect("date");
            assert_eq!(
                Zone::parse(zone).expect(zone).at(day, time),
                Ok(expected),
                "{zone} {date}"
            );
        }
    }

    #[test]
    fn fixed_offsets_aliases_and_invalid_inputs() {
        for bad in [
            "",
            "Factory",
            "localtime",
            "right/UTC",
            "posix/UTC",
            "+24:00",
            "UTC+8",
            "-00:60",
            "+7:30",
            "00:00",
            "Not/Real",
            "EST5EDT,M3.2.0,M11.1.0",
            "时区",
        ] {
            assert!(Zone::parse(bad).is_err(), "{bad}");
        }
        for (name, expected) in [
            ("PST", -480),
            ("SystemV/AST4", -240),
            ("SystemV/EST5EDT", -300),
            ("-05", -300),
            ("−0315", -195),
            ("+23:59", 1439),
            ("Asia/Kolkata", 330),
            ("+08:00", 480),
            ("asia/shanghai", 480),
            ("-00:00", 0),
        ] {
            let zone = Zone::parse(name).expect(name);
            assert_eq!(
                zone.at("1970-01-01".parse().expect("epoch"), "00:00"),
                Ok(-expected * 60_000),
                "{name}"
            );
        }
        let zone = Zone::parse("UTC").expect("UTC");
        for time in [
            "", "23:60", "24:00", "9:10", "09:0", "09:00:00", "０:00", "12:3x",
        ] {
            assert!(zone.next(time, 0).is_err(), "{time}");
        }
        for ms in [i64::MIN, i64::MAX] {
            assert!(zone.next("00:00", ms).is_err());
            assert!(zone.local_date(ms).is_err());
        }
    }
}

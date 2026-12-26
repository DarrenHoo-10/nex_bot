use super::{Result, invalid, minute};
use jiff::{
    Timestamp,
    tz::{Offset, TimeZone},
};

pub struct Zone(TimeZone);
fn bad() -> crate::CoreError {
    invalid("时区无效")
}
impl Zone {
    // Match the ICU legacy aliases outside the IANA link set. Never consult
    // the host timezone database or accept arbitrary POSIX rules from input.
    pub fn parse(name: &str) -> Result<Self> {
        let key = name.to_ascii_uppercase();
        if let Some(raw) = key.strip_prefix(['+', '-', '−']) {
            let parts = match raw.as_bytes() {
                [a, b] => [*a, *b, b'0', b'0'],
                [a, b, c, d] | [a, b, b':', c, d] => [*a, *b, *c, *d],
                _ => return Err(bad()),
            };
            if !parts.iter().all(u8::is_ascii_digit) {
                return Err(bad());
            }
            let [a, b, c, d] = parts.map(|n| i32::from(n - b'0'));
            let (h, m) = (10 * a + b, 10 * c + d);
            if h > 23 || m > 59 {
                return Err(bad());
            }
            let sign = if key.starts_with('+') { 1 } else { -1 };
            return Ok(Self(TimeZone::fixed(
                Offset::from_seconds(sign * (h * 3600 + m * 60)).map_err(|_| bad())?,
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
    fn wall(&self, ms: i64) -> Result<jiff::civil::DateTime> {
        Ok(self
            .0
            .to_datetime(Timestamp::from_millisecond(ms).map_err(|_| bad())?))
    }
    pub fn same_day(&self, a: i64, b: i64) -> Result<bool> {
        Ok(self.wall(a)?.date() == self.wall(b)?.date())
    }
    // Traverse actual minutes. A gap has no synthetic execution, and a fold
    // cannot issue a second copy of a minute already reached on that date.
    pub fn next(&self, time: &str, after: i64) -> Result<i64> {
        minute(time)?;
        let target = (
            time[..2].parse::<i8>().map_err(|_| bad())?,
            time[3..].parse::<i8>().map_err(|_| bad())?,
        );
        let previous = self.wall(after)?;
        let mut at = after.div_euclid(60000) * 60000;
        for _ in 0..49 * 60 {
            at += 60000;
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
    #[test]
    fn node_2026b_offsets_and_folds() {
        assert_eq!(jiff_tzdb::VERSION, Some("2026b"));
        // nextDaily in origin/dev routines.ts, Node 24 ICU 78.3.
        for (zone, after, next) in [
            ("Africa/Casablanca", 1792069200000, 1792137600000),
            ("America/Edmonton", 1800032400000, 1800115200000),
            ("America/Havana", 1800032400000, 1800108000000),
            ("asia/shanghai", 1800032400000, 1800061200000),
            ("+08:00", 1800032400000, 1800061200000),
            ("-05:00", 1800032400000, 1800108000000),
            ("Australia/Lord_Howe", 1800032400000, 1800050400000),
            ("Pacific/Chatham", 1800032400000, 1800040500000),
            ("Europe/London", 1800032400000, 1800090000000),
        ] {
            assert_eq!(
                next_daily("09:00", zone, after).expect(zone),
                next,
                "{zone}"
            );
        }
        for bad in [
            "Factory",
            "localtime",
            "right/UTC",
            "posix/UTC",
            "+24:00",
            "UTC+8",
            "-00:60",
        ] {
            assert!(Zone::parse(bad).is_err(), "{bad}");
        }
        for ok in [
            "PST",
            "SystemV/AST4",
            "SystemV/EST5EDT",
            "-05",
            "−0315",
            "+23:59",
            "Asia/Kolkata",
        ] {
            assert!(Zone::parse(ok).is_ok(), "{ok}");
        }
    }
}

use crate::{domains::cli_sessions::REPORTING_ZONE, zone::Zone};
use chrono::{DateTime, NaiveDateTime, Timelike};
use regex::Regex;
use std::sync::LazyLock;

macro_rules! matcher {
    ($pattern:literal) => {{
        static RE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($pattern).expect("supervision pattern"));
        &*RE
    }};
}

pub fn usage_limit(text: &str) -> bool {
    matcher!(r"(?i)usage limit|limit reached|(?:reached|hit) your .{0,30}limit|quota|(?:5|five)[\s-]hour limit|weekly limit|额度|用量|使用上限|次数上限").is_match(text)
}

pub fn reset_time(text: &str, at: i64) -> Option<i64> {
    if let Some(c) = matcher!(r"\|\s*([0-9]{13}|[0-9]{10})(?:[^0-9]|$)").captures(text) {
        return c[1]
            .parse::<i64>()
            .ok()?
            .checked_mul(if c[1].len() == 10 { 1000 } else { 1 });
    }
    if let Some(c)=matcher!(r"[0-9]{4}-[0-9]{2}-[0-9]{2}[T ][0-9]{2}:[0-9]{2}(?::[0-9]{2})?(?:\.[0-9]+)?(?:Z|[+-][0-9]{2}:?[0-9]{2})?").find(text){
        let mut s=c.as_str().replace(' ',"T");
        if s.as_bytes().get(16)!=Some(&b':'){s.insert_str(16,":00")}
        if let Ok(time)=DateTime::parse_from_str(&s,"%Y-%m-%dT%H:%M:%S%.f%#z"){
            return Some(time.timestamp_millis())
        }
        if let Ok(time)=NaiveDateTime::parse_from_str(&s,"%Y-%m-%dT%H:%M:%S%.f"){
            let day=time.date().to_string().parse().ok()?;
            let minute=REPORTING_ZONE.at(day,&time.format("%H:%M").to_string()).ok()?;
            return minute.checked_add(i64::from(time.second())*1000 + i64::from(time.nanosecond()/1_000_000))
        }
    }
    if let Some(m) = matcher!(
        r"\b(?:(?i:resets?|resetting))\s+(?:(?i:in|after))\s+(?:([0-9]+)\s*h)?\s*(?:([0-9]+)\s*m)?\s*(?:([0-9]+)\s*s)?(?:[^a-zA-Z]|$)"
    )
    .captures(text)
        && (m.get(1).is_some() || m.get(2).is_some() || m.get(3).is_some())
    {
        let number = |i| m.get(i).map_or(Some(0), |s| s.as_str().parse::<i64>().ok());
        let secs = number(1)?
            .checked_mul(3600)?
            .checked_add(number(2)?.checked_mul(60)?)?
            .checked_add(number(3)?)?;
        if secs > 0 {
            return at.checked_add(secs.checked_mul(1000)?);
        }
    }
    let relative=matcher!(r"\b(?:(?i:in|after))\b\s*(?:([0-9]+)\s*(?:(?i:hours?|hrs?)|h)\b)?\s*(?:(?i:and\s*))?(?:([0-9]+)\s*(?:(?i:minutes?|mins?)|m)\b)?")
        .captures(text).or_else(||matcher!(r"(?:([0-9]+)\s*小时)?\s*(?:([0-9]+)\s*分钟?)?\s*后").captures(text));
    if let Some(m) = relative
        && (m.get(1).is_some() || m.get(2).is_some())
    {
        let number = |i| m.get(i).map_or(Some(0), |s| s.as_str().parse::<i64>().ok());
        return at.checked_add(
            number(1)?
                .checked_mul(60)?
                .checked_add(number(2)?)?
                .checked_mul(60000)?,
        );
    }
    let m=matcher!(r"(?i)(?:reset|resets|resetting|重置|恢复)[^0-9]{0,20}?([0-9]{1,2})(?::([0-9]{2}))?\s*(am|pm)?(?:\s*\(([A-Za-z_+-]+(?:/[A-Za-z_+-]+)*)\))?").captures(text)?;
    let mut hour = m[1].parse::<u32>().ok()?;
    let minute = m
        .get(2)
        .map_or(Some(0), |s| s.as_str().parse::<u32>().ok())?;
    if let Some(meridiem) = m.get(3) {
        if !(1..=12).contains(&hour) {
            return None;
        }
        hour = hour % 12
            + if meridiem.as_str().eq_ignore_ascii_case("pm") {
                12
            } else {
                0
            };
    } else {
        m.get(2)?;
    }
    let explicit = m.get(4).map(|s| Zone::parse(s.as_str())).transpose().ok()?;
    let zone = explicit.as_ref().unwrap_or(&REPORTING_ZONE);
    let day = zone.local_date(at).ok()?;
    let clock = format!("{hour:02}:{minute:02}");
    // The supervisor follows the device's wall-clock reset algorithm, which
    // deliberately differs from recurring jobs on a skipped wall minute.
    let first = zone.at(day, &clock).ok()?;
    if first > at {
        return Some(first);
    }
    zone.at(day.tomorrow().ok()?, &clock).ok()
}

pub fn wait_ms(text: &str) -> Option<i64> {
    let start = text
        .char_indices()
        .rev()
        .scan(0, |n, (i, c)| {
            *n += c.len_utf16();
            (*n <= 400).then_some(i)
        })
        .last()
        .unwrap_or(0);
    let tail = &text[start..];
    if tail.contains(['?', '？']) {
        return None;
    }
    let m=matcher!(r"(?i)(?:等待|等(?:一下|一会|上)?|稍后|过|隔|wait(?:ing)?(?:\s+for)?|check(?:ing)?\s+back\s+in|sleep(?:ing)?(?:\s+for)?|resume\s+in|try\s+again\s+in)\s*([0-9]+(?:\.[0-9]+)?)\s*(秒钟?|分钟|分|小时|seconds?|secs?|minutes?|mins?|hours?|hrs?)").captures(tail)?;
    let unit = m[2].to_lowercase();
    let delay = m[1].parse::<f64>().ok()?
        * if unit.starts_with("sec") || unit.starts_with('秒') {
            1000.
        } else if unit.starts_with("min") || unit.starts_with('分') {
            60000.
        } else {
            3600000.
        };
    (30000.0..=21600000.0)
        .contains(&delay)
        .then(|| delay.round() as i64)
}

pub fn wake_delay(check: i64, chain: u32) -> i64 {
    check
        .clamp(120000, 14400000)
        .saturating_mul(1_i64 << chain.min(6))
        .min(14400000)
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    #[test]
    fn wall_reset_uses_local_dates_across_gaps_and_folds() {
        assert_eq!(
            reset_time("恢复 02:30 (Europe/Berlin)", 1792886400000),
            Some(1792891800000)
        );
        assert_eq!(
            reset_time("恢复 00:10 (Asia/Shanghai)", 646844999999),
            Some(646845000000)
        );
    }
    #[test]
    fn named_reset_calendar_handles_skipped_and_repeated_minutes() {
        assert_eq!(
            reset_time("resets 02:30 (America/New_York)", 1772949600000),
            Some(1772951400000)
        );
        let fold = "resets 01:30 (America/New_York)";
        assert_eq!(reset_time(fold, 1793510999999), Some(1793511000000));
        assert_eq!(reset_time(fold, 1793511000000), Some(1793601000000));
        assert_eq!(reset_time("恢复 14:05 (Invalid/Zone)", 0), None);
        assert_eq!(reset_time("恢复 24:00", 0), None);
        assert_eq!(
            reset_time("恢复 2026-01-01 14:00:30.123", 0),
            Some(1767247230123)
        );
    }
    #[test]
    fn node_classification_and_reset_time() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../../../fixtures/D25/cli-supervision.json"
        ))
        .unwrap();
        for sample in fixture["errors"].as_array().unwrap() {
            let s = sample["text"].as_str().unwrap();
            assert_eq!(
                reset_time(s, fixture["at"].as_i64().unwrap()),
                sample["reset"].as_i64(),
                "{s}"
            );
            assert_eq!(usage_limit(s), sample["kind"] == "usage_limit");
            for i in 1..=3 {
                let expected =
                    if matches!(sample["kind"].as_str(), Some("transient" | "rate_limit")) {
                        sample["retry"][i - 1].as_i64()
                    } else {
                        None
                    };
                assert_eq!(super::super::backoff(s, i as i64), expected);
            }
        }
        for sample in fixture["waits"].as_array().unwrap() {
            assert_eq!(
                wait_ms(sample["text"].as_str().unwrap()),
                sample["wait"].as_i64()
            )
        }
        assert_eq!(wake_delay(600000, 6), 14400000);
    }
}

use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use chrono_tz::{Asia::Shanghai, Tz};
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
            return Some(Shanghai.from_local_datetime(&time).earliest()?.timestamp_millis())
        }
    }
    let relative=matcher!(r"(?i)\b(?:in|after)\b\s*(?:([0-9]+)\s*(?:hours?|hrs?|h)\b)?\s*(?:and\s*)?(?:([0-9]+)\s*(?:minutes?|mins?|m)\b)?")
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
    let minute = m.get(2).map_or(Some(0), |s| s.as_str().parse().ok())?;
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
    let zone = m
        .get(4)
        .map_or(Some(Shanghai), |s| s.as_str().parse::<Tz>().ok())?;
    let today = DateTime::<Utc>::from_timestamp_millis(at)?
        .with_timezone(&zone)
        .date_naive();
    for date in [today, today.succ_opt()?] {
        let t = zone
            .from_local_datetime(&date.and_hms_opt(hour, minute, 0)?)
            .earliest()?
            .timestamp_millis();
        if t > at {
            return Some(t);
        }
    }
    None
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

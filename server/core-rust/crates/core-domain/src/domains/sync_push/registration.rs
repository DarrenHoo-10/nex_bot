use super::{Result, error};
use crate::zone::Zone;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

pub const LONG_TURN_MS: i64 = 300_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompletionRule {
    Always,
    Long,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRules {
    pub attention: bool,
    pub completion: CompletionRule,
    pub replies: bool,
    pub quiet: bool,
    pub quiet_start: u16,
    pub quiet_end: u16,
    pub time_zone: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyCategory {
    /// Approvals, questions, decisions, errors, and urgent Bot reports.
    Attention,
    /// Agent `done` turns and Bot job/routine completion reports (non-error/non-question).
    Completion,
    /// Ordinary Bot chat replies and reminders.
    Reply,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleDecision {
    Suppress,
    Deliver { quiet: bool },
}

impl NotificationRules {
    pub fn parse(v: &Value) -> Result<Self> {
        let obj = v.as_object().ok_or_else(invalid)?;
        let attention = obj
            .get("attention")
            .and_then(Value::as_bool)
            .ok_or_else(invalid)?;
        let completion = match obj.get("completion").and_then(Value::as_str) {
            Some("always") => CompletionRule::Always,
            Some("long") => CompletionRule::Long,
            Some("off") => CompletionRule::Off,
            _ => return Err(invalid()),
        };
        let replies = obj
            .get("replies")
            .and_then(Value::as_bool)
            .ok_or_else(invalid)?;
        let quiet = obj
            .get("quiet")
            .and_then(Value::as_bool)
            .ok_or_else(invalid)?;
        let minute = |key: &str| -> Result<u16> {
            let n = obj.get(key).and_then(Value::as_i64).ok_or_else(invalid)?;
            if !(0..=1439).contains(&n) {
                return Err(invalid());
            }
            Ok(n as u16)
        };
        let quiet_start = minute("quietStart")?;
        let quiet_end = minute("quietEnd")?;
        let tz = obj
            .get("timeZone")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 100)
            .ok_or_else(invalid)?;
        Zone::parse(tz).map_err(|_| invalid())?;
        Ok(Self {
            attention,
            completion,
            replies,
            quiet,
            quiet_start,
            quiet_end,
            time_zone: tz.to_owned(),
        })
    }

    pub fn any_enabled(&self) -> bool {
        self.attention || self.completion != CompletionRule::Off || self.replies
    }

    pub fn is_quiet_at_minute(&self, minute: u16) -> bool {
        if !self.quiet || self.quiet_start == self.quiet_end {
            return false;
        }
        let cur = minute.min(1439);
        if self.quiet_start < self.quiet_end {
            cur >= self.quiet_start && cur < self.quiet_end
        } else {
            cur >= self.quiet_start || cur < self.quiet_end
        }
    }

    pub fn is_quiet_at(&self, now_ms: i64) -> bool {
        if !self.quiet || self.quiet_start == self.quiet_end {
            return false;
        }
        let zone = Zone::parse(&self.time_zone)
            .or_else(|_| Zone::parse("UTC"))
            .ok();
        let Some(wall) = zone.and_then(|z| z.wall(now_ms).ok()) else {
            return false;
        };
        let minute = (wall.hour().max(0) as u16) * 60 + (wall.minute().max(0) as u16);
        self.is_quiet_at_minute(minute)
    }

    /// Evaluates whether a push in `category` should be delivered at `now_ms`.
    /// Called right before sending so rule updates or quiet-hours transitions
    /// while an event was queued take effect immediately.
    pub fn evaluate(
        &self,
        category: NotifyCategory,
        duration_ms: Option<i64>,
        now_ms: i64,
    ) -> RuleDecision {
        let quiet = self.is_quiet_at(now_ms);
        match category {
            NotifyCategory::Attention => {
                if !self.attention {
                    RuleDecision::Suppress
                } else {
                    RuleDecision::Deliver { quiet }
                }
            }
            NotifyCategory::Completion => {
                if quiet {
                    return RuleDecision::Suppress;
                }
                match self.completion {
                    CompletionRule::Off => RuleDecision::Suppress,
                    CompletionRule::Long => {
                        if duration_ms.is_some_and(|d| d < LONG_TURN_MS) {
                            RuleDecision::Suppress
                        } else {
                            RuleDecision::Deliver { quiet: false }
                        }
                    }
                    CompletionRule::Always => RuleDecision::Deliver { quiet: false },
                }
            }
            NotifyCategory::Reply => {
                if quiet || !self.replies {
                    RuleDecision::Suppress
                } else {
                    RuleDecision::Deliver { quiet: false }
                }
            }
        }
    }
}

pub struct Registration {
    pub token: String,
    pub environment: String,
    pub topic: String,
    pub cli: bool,
    pub reply: Vec<String>,
    pub muted: Vec<String>,
    pub all: bool,
    pub alerts: bool,
    pub activity: Option<String>,
    pub start_token: Option<String>,
    pub live_bot: bool,
    pub live_cli: bool,
    pub appearance: String,
    pub rules: Option<NotificationRules>,
    pub features: Vec<String>,
}
fn token(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    ((32..=512).contains(&s.len())
        && s.len().is_multiple_of(2)
        && s.bytes().all(|b| b.is_ascii_hexdigit()))
    .then(|| s.to_ascii_lowercase())
}
fn invalid() -> crate::CoreError {
    error(400, "推送设备参数无效")
}
fn ids(v: &Value) -> Result<Vec<String>> {
    let list = v
        .as_array()
        .filter(|a| a.len() <= 1000)
        .ok_or_else(invalid)?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for v in list {
        let id = v
            .as_str()
            .filter(|id| !id.is_empty() && id.encode_utf16().count() <= 128)
            .ok_or_else(invalid)?;
        if seen.insert(id) {
            out.push(id.to_owned())
        }
    }
    Ok(out)
}
fn parse_features(v: &Value) -> Result<Vec<String>> {
    if v.is_null() {
        return Ok(vec![]);
    }
    let list = v.as_array().filter(|a| a.len() <= 16).ok_or_else(invalid)?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in list {
        let feat = item
            .as_str()
            .filter(|s| {
                (1..=32).contains(&s.len())
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            })
            .ok_or_else(invalid)?;
        if seen.insert(feat) {
            out.push(feat.to_owned());
        }
    }
    Ok(out)
}
impl Registration {
    pub fn parse(v: &Value, topic: &str) -> Result<Self> {
        let activity = if v["activityToken"].is_null() {
            None
        } else {
            Some(token(&v["activityToken"]).ok_or(error(400, "实时活动令牌无效"))?)
        };
        let start_token = if v["startToken"].is_null() {
            None
        } else {
            Some(token(&v["startToken"]).ok_or(error(400, "实时活动启动令牌无效"))?)
        };
        for field in ["activityBotEnabled", "activityCliEnabled"] {
            if !v[field].is_null() && !v[field].is_boolean() {
                return Err(error(400, "实时活动配置无效"));
            }
        }
        let appearance = v.get("appearance").map_or(Some("system"), Value::as_str);
        if !matches!(appearance, Some("system" | "dark" | "light"))
            || v["platform"] != "ios"
            || v["bundleId"] != topic
            || !matches!(v["environment"].as_str(), Some("sandbox" | "production"))
            || (!v["notificationsEnabled"].is_null() && !v["notificationsEnabled"].is_boolean())
            || (!v["replyMode"].is_null()
                && !matches!(v["replyMode"].as_str(), Some("all" | "selected")))
        {
            return Err(invalid());
        }
        let rules = if v["rules"].is_null() {
            None
        } else {
            Some(NotificationRules::parse(&v["rules"])?)
        };
        let features = parse_features(&v["features"])?;
        let explicit_alerts = v["notificationsEnabled"] != false;
        let alerts = match &rules {
            Some(r) => explicit_alerts && r.any_enabled(),
            None => explicit_alerts,
        };
        let cli_flag = v["cliEnabled"].as_bool().ok_or_else(invalid)?;
        let live_bot = v["activityBotEnabled"] == true;
        let live_cli = v["activityCliEnabled"].as_bool().unwrap_or(cli_flag);
        let muted_raw = if v["mutedBotIds"].is_null() {
            vec![]
        } else {
            ids(&v["mutedBotIds"])?
        };
        let reply_raw = if v["replyBotIds"].is_null() && v["replyMode"] == "all" {
            vec![]
        } else {
            ids(&v["replyBotIds"])?
        };
        // When `rules` is sent with `replies=false`, iOS sends `replyMode="selected"`
        // and `replyBotIds=[]` for backwards compatibility with older Cores while still
        // expecting Bot completion reports & urgent replies for all non-muted bots.
        let (all, reply, muted) = match &rules {
            Some(r) => {
                let all = alerts
                    && (v["replyMode"] == "all" || (!r.replies && reply_raw.is_empty()));
                let reply = if alerts && !all { reply_raw } else { vec![] };
                let muted = if all { muted_raw } else { vec![] };
                (all, reply, muted)
            }
            None => {
                let all = alerts && v["replyMode"] == "all";
                let reply = if alerts && !all { reply_raw } else { vec![] };
                let muted = if all { muted_raw } else { vec![] };
                (all, reply, muted)
            }
        };
        let cli = match &rules {
            Some(r) => alerts && (r.attention || r.completion != CompletionRule::Off) && cli_flag,
            None => alerts && cli_flag,
        };
        Ok(Self {
            token: token(&v["token"]).ok_or_else(invalid)?,
            environment: v["environment"].as_str().ok_or_else(invalid)?.into(),
            topic: topic.into(),
            cli,
            reply,
            muted,
            all,
            alerts,
            activity: activity.filter(|_| live_bot || live_cli),
            start_token: start_token.filter(|_| live_bot || live_cli),
            live_bot,
            live_cli,
            appearance: appearance.ok_or_else(invalid)?.into(),
            rules,
            features,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base_reg() -> Value {
        json!({
            "platform": "ios",
            "token": "ab".repeat(32),
            "environment": "sandbox",
            "bundleId": "cn.example.app",
            "cliEnabled": true,
            "replyBotIds": ["b1"],
        })
    }

    #[test]
    fn legacy_registration_without_new_fields_keeps_exact_behavior() {
        let r = Registration::parse(&base_reg(), "cn.example.app").unwrap();
        assert!(r.alerts);
        assert!(r.cli);
        assert!(!r.all);
        assert_eq!(r.reply, vec!["b1"]);
        assert!(r.rules.is_none());
        assert!(r.start_token.is_none());
        assert!(r.features.is_empty());
    }

    #[test]
    fn registration_parses_rules_start_token_and_features() {
        let mut body = base_reg();
        body["startToken"] = json!("ef".repeat(32));
        body["activityCliEnabled"] = json!(true);
        body["features"] = json!(["withdraw", "withdraw"]);
        body["replyMode"] = json!("selected");
        body["replyBotIds"] = json!([]);
        body["mutedBotIds"] = json!(["b-muted"]);
        body["rules"] = json!({
            "attention": true,
            "completion": "long",
            "replies": false,
            "quiet": true,
            "quietStart": 1320,
            "quietEnd": 480,
            "timeZone": "Asia/Shanghai"
        });
        let r = Registration::parse(&body, "cn.example.app").unwrap();
        assert!(r.alerts);
        assert!(r.cli);
        assert!(r.all, "replies=false preserves all-except-muted for bot reports");
        assert_eq!(r.muted, vec!["b-muted"]);
        assert_eq!(r.start_token.as_deref(), Some("ef".repeat(32).as_str()));
        assert_eq!(r.features, vec!["withdraw"]);
        let rules = r.rules.unwrap();
        assert_eq!(rules.completion, CompletionRule::Long);
        assert_eq!(rules.quiet_start, 1320);
        assert_eq!(rules.quiet_end, 480);
        assert_eq!(rules.time_zone, "Asia/Shanghai");
    }

    #[test]
    fn registration_rejects_invalid_rules_or_start_token() {
        let mut bad_tz = base_reg();
        bad_tz["rules"] = json!({
            "attention": true, "completion": "always", "replies": true,
            "quiet": false, "quietStart": 0, "quietEnd": 0, "timeZone": "Invalid/Zone"
        });
        assert!(Registration::parse(&bad_tz, "cn.example.app").is_err());

        let mut bad_min = base_reg();
        bad_min["rules"] = json!({
            "attention": true, "completion": "always", "replies": true,
            "quiet": false, "quietStart": 1440, "quietEnd": 0, "timeZone": "UTC"
        });
        assert!(Registration::parse(&bad_min, "cn.example.app").is_err());

        let mut bad_start = base_reg();
        bad_start["startToken"] = json!("not-hex");
        assert!(Registration::parse(&bad_start, "cn.example.app").is_err());
    }

    #[test]
    fn rules_evaluate_categories_long_turn_and_cross_midnight_quiet() {
        let rules = NotificationRules {
            attention: true,
            completion: CompletionRule::Long,
            replies: true,
            quiet: true,
            quiet_start: 22 * 60, // 22:00
            quiet_end: 8 * 60,    // 08:00
            time_zone: "Asia/Shanghai".into(),
        };
        // 2026-12-31 15:00:00Z = 2026-12-31 23:00 Asia/Shanghai (inside quiet)
        let quiet_ms = 1798729200000;
        // 2026-12-31 04:00:00Z = 2026-12-31 12:00 Asia/Shanghai (outside quiet)
        let day_ms = 1798689600000;

        // Daytime: short completion suppressed, >=300s delivered, attention & reply delivered.
        assert_eq!(
            rules.evaluate(NotifyCategory::Completion, Some(299_999), day_ms),
            RuleDecision::Suppress
        );
        assert_eq!(
            rules.evaluate(NotifyCategory::Completion, Some(300_000), day_ms),
            RuleDecision::Deliver { quiet: false }
        );
        assert_eq!(
            rules.evaluate(NotifyCategory::Attention, Some(1_000), day_ms),
            RuleDecision::Deliver { quiet: false }
        );
        assert_eq!(
            rules.evaluate(NotifyCategory::Reply, None, day_ms),
            RuleDecision::Deliver { quiet: false }
        );

        // Quiet hours: completion and replies suppressed; attention delivered passively.
        assert_eq!(
            rules.evaluate(NotifyCategory::Completion, Some(600_000), quiet_ms),
            RuleDecision::Suppress
        );
        assert_eq!(
            rules.evaluate(NotifyCategory::Reply, None, quiet_ms),
            RuleDecision::Suppress
        );
        assert_eq!(
            rules.evaluate(NotifyCategory::Attention, None, quiet_ms),
            RuleDecision::Deliver { quiet: true }
        );

        // attention=false suppresses attention even in daytime.
        let mut off_att = rules.clone();
        off_att.attention = false;
        assert_eq!(
            off_att.evaluate(NotifyCategory::Attention, None, day_ms),
            RuleDecision::Suppress
        );

        // completion=off suppresses even long turns.
        let mut off_comp = rules.clone();
        off_comp.completion = CompletionRule::Off;
        assert_eq!(
            off_comp.evaluate(NotifyCategory::Completion, Some(900_000), day_ms),
            RuleDecision::Suppress
        );

        // replies=false suppresses replies while leaving completions unaffected.
        let mut off_rep = rules.clone();
        off_rep.replies = false;
        assert_eq!(
            off_rep.evaluate(NotifyCategory::Reply, None, day_ms),
            RuleDecision::Suppress
        );
        assert_eq!(
            off_rep.evaluate(NotifyCategory::Completion, Some(300_000), day_ms),
            RuleDecision::Deliver { quiet: false }
        );
    }
}

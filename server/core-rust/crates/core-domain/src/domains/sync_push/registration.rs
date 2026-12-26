use super::{Result, error};
use serde_json::Value;
use std::collections::HashSet;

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
    pub live_bot: bool,
    pub live_cli: bool,
    pub appearance: String,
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
impl Registration {
    pub fn parse(v: &Value, topic: &str) -> Result<Self> {
        let activity = if v["activityToken"].is_null() {
            None
        } else {
            Some(token(&v["activityToken"]).ok_or(error(400, "实时活动令牌无效"))?)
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
        let alerts = v["notificationsEnabled"] != false;
        let all = alerts && v["replyMode"] == "all";
        let cli = v["cliEnabled"].as_bool().ok_or_else(invalid)?;
        let live_bot = v["activityBotEnabled"] == true;
        let live_cli = v["activityCliEnabled"].as_bool().unwrap_or(cli);
        let muted = if v["mutedBotIds"].is_null() {
            vec![]
        } else {
            ids(&v["mutedBotIds"])?
        };
        let reply = ids(&v["replyBotIds"])?;
        Ok(Self {
            token: token(&v["token"]).ok_or_else(invalid)?,
            environment: v["environment"].as_str().ok_or_else(invalid)?.into(),
            topic: topic.into(),
            cli: alerts && cli,
            reply: if alerts && !all { reply } else { vec![] },
            muted: if all { muted } else { vec![] },
            all,
            alerts,
            activity: activity.filter(|_| live_bot || live_cli),
            live_bot,
            live_cli,
            appearance: appearance.ok_or_else(invalid)?.into(),
        })
    }
}

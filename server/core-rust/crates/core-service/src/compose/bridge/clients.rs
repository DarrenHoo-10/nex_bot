//! G owns the login list. Only this private, signed command carries machine
//! hashes. Emit public cards and never forward hashes, grants or session data.
use super::*;
use std::collections::HashSet;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Session {
    id: String,
    name: String,
    instance: Option<String>,
    seen: i64,
    created: i64,
}
fn platform(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    let has = |words: &[&str]| {
        lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|s| words.contains(&s))
    };
    if name.contains("手机")
        || has(&[
            "android", "iphone", "ipad", "ios", "mobile", "phone", "pixel", "huawei", "xiaomi",
            "redmi", "honor", "oppo", "vivo", "oneplus", "samsung",
        ])
    {
        "mobile"
    } else if name.contains("浏览器")
        || has(&["browser", "chrome", "safari", "firefox", "edge", "web"])
    {
        "web"
    } else if has(&["mac", "macos", "darwin", "macbook", "imac"]) {
        "macos"
    } else if has(&["win", "windows", "win10", "win11", "windows10", "windows11"]) {
        "windows"
    } else if has(&[
        "linux", "ubuntu", "debian", "centos", "fedora", "arch", "alpine",
    ]) {
        "linux"
    } else {
        "unknown"
    }
}
pub(super) async fn list(link: &Channel, sessions: &[Session], current: &str) -> Result<Value> {
    let gateway = link.app.service::<domains::devices::Gateway>()?;
    let hub = link.app.service::<domains::cli_sessions::Hub>()?;
    let mut claimed = HashSet::new();
    let mut cards = vec![];
    let at = now();
    for (d, wake) in gateway.directory(&link.app, &link.job, None).await? {
        if d.status == "revoked" {
            continue;
        }
        let phone = d.platform == "android";
        let online = gateway.managed_online(&d.id, d.connection, phone);
        let mut session = sessions
            .iter()
            .find(|s| d.session.as_deref() == Some(&s.id));
        if phone && (!online || session.is_none()) {
            continue;
        }
        let same = |s: &&Session| {
            d.machine
                .as_ref()
                .is_some_and(|m| !m.is_empty() && s.instance.as_ref() == Some(m))
        };
        if !phone && session.is_none() {
            session = sessions
                .iter()
                .filter(same)
                .filter(|s| !claimed.contains(s.id.as_str()))
                .min_by_key(|s| s.id != current)
                .filter(|s| online || at.saturating_sub(s.seen) >= 90_000);
        }
        if let Some(s) = session {
            claimed.insert(s.id.as_str());
            if online && !phone {
                claimed.extend(sessions.iter().filter(same).map(|v| v.id.as_str()));
            }
        }
        let sid = session.map(|s| s.id.as_str()).or(d.session.as_deref());
        let identity = &d.scope["identity"];
        let hostname = identity["hostname"].as_str().filter(|s| !s.is_empty());
        let (kind, platform, os) = match d.platform.as_str() {
            "android" => ("client", "mobile", "Android"),
            "macos" => ("computer", "macos", "macOS"),
            "linux" => ("computer", "linux", "Linux"),
            _ => ("computer", "windows", "Windows"),
        };
        let name = if d.name.is_empty() {
            session
                .map(|s| s.name.as_str())
                .filter(|v| !v.is_empty())
                .or(hostname)
                .unwrap_or("未命名设备")
        } else {
            d.name.as_str()
        };
        let mut label = vec![os.to_owned()];
        if !phone {
            if platform != "macos"
                && let Some(v) = identity["release"]
                    .as_str()
                    .and_then(|s| s.split('-').next())
                    .filter(|v| !v.is_empty())
            {
                label.push(v.chars().take(20).collect())
            }
            if let Some(v) = identity["architecture"].as_str().filter(|v| !v.is_empty()) {
                label.push(v.to_owned())
            }
        }
        let (active, engines) = if online {
            hub.managed_workload(&link.job, &d.id, d.connection)?
        } else {
            (0, json!([]))
        };
        let mut item = json!({"id":d.id,"kind":kind,"deviceId":d.id,"platform":platform,"osLabel":label.join(" · "),"name":name,"isCurrent":sid==Some(current),"online":online,"activeSessions":active,"engines":engines});
        if let Some(sid) = sid {
            item["sessionId"] = json!(sid)
        }
        if let Some(h) = hostname {
            item["hostname"] = json!(h)
        }
        if online && let Some(metrics) = gateway.telemetry(&d.id) {
            item["telemetry"] = metrics
        }
        let seen = d
            .created
            .max(d.seen.unwrap_or_default())
            .max(session.map_or(0, |s| s.seen))
            .max(item["telemetry"]["sampledAt"].as_i64().unwrap_or_default());
        item["lastSeenAt"] = json!(seen);
        if let Some(w) = wake {
            item["wakeable"] = json!(w.wakeable);
            item["wakeState"] = json!(w.wake_state);
            if let Some(e) = w.wake_error {
                item["wakeError"] = json!(e)
            }
        }
        cards.push((d.created, item));
    }
    for s in sessions.iter().filter(|s| !claimed.contains(s.id.as_str())) {
        cards.push((s.created,json!({"id":format!("session:{}",s.id),"kind":"client","sessionId":s.id,"name":if s.name.is_empty(){"未命名设备"}else{&s.name},"platform":platform(&s.name),"online":at.saturating_sub(s.seen)<90_000,"isCurrent":s.id==current,"lastSeenAt":s.seen,"activeSessions":0,"engines":[]})));
    }
    cards.sort_by_key(|(created, item)| {
        (
            item["kind"] != "computer",
            item["online"] != true,
            item["isCurrent"] != true,
            *created,
            item["id"].as_str().unwrap_or_default().to_owned(),
        )
    });
    Ok(Value::Array(cards.into_iter().map(|(_, v)| v).collect()))
}

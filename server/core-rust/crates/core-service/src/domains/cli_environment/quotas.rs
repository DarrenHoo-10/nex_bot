use super::*;
use core_domain::{
    domains::cli_environment::stats::{either, list},
    legacy_digest::hash,
};
use std::collections::{HashMap, HashSet};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const MAX_AGE: i64 = 3 * 86_400_000;
fn epoch(v: &Value) -> Option<i64> {
    let n = v.as_f64()?;
    let ms = if n > 1e12 { n } else { n * 1000. };
    (ms > 0. && ms <= 8.64e15).then_some(ms as i64)
}
fn observed(v: &Value) -> Option<i64> {
    match v {
        Value::String(s) => {
            let time = OffsetDateTime::parse(s, &Rfc3339).ok()?;
            Some((time.unix_timestamp_nanos() / 1_000_000) as i64)
        }
        _ => epoch(v),
    }
}

fn harness(s: &str) -> String {
    match s.to_ascii_lowercase().as_str() {
        "agy" | "antigravity-cli" => "antigravity",
        "claude" => "claude-code",
        "codex-cli" => "codex",
        "pi-coding-agent" => "pi",
        "z-code" => "zcode",
        x => x,
    }
    .to_owned()
}
fn identity(agent: &str, plan: &str, key: &str) -> Option<String> {
    let ns = match (agent, plan.to_ascii_lowercase().as_str()) {
        ("codex", "free" | "go" | "plus" | "pro" | "prolite" | "promax") => "codex-personal-v1",
        ("codex", "team" | "business" | "enterprise" | "edu") => "codex-member-v1",
        ("antigravity", _) => "antigravity-user-v1",
        ("claude-code", _) => "claude-member-v1",
        ("zcode", _) => "zcode-key-v1",
        _ => return None,
    };
    let p: Vec<_> = key.split(':').collect();
    if !(3..=4).contains(&p.len())
        || p[0] != ns
        || p[1].len() != 64
        || !p[1]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || p.last() == Some(&"")
        || !p[2..].iter().all(|s| {
            s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        })
    {
        return None;
    }
    Some(format!("{ns}:{}", p[1]))
}
struct Sample<'a> {
    group: usize,
    at: Option<i64>,
    agent: String,
    plan: &'a str,
    status: &'a str,
    windows: Vec<&'a Value>,
}
impl Sample<'_> {
    fn valid_time(&self, now: i64) -> i64 {
        self.at.filter(|t| *t <= now + 300000).unwrap_or(i64::MIN)
    }
    fn snapshot(&self, now: i64) -> Value {
        let age = self.at.map(|t| now - t);
        let stale = age.is_none_or(|n| !(-300_000..1_800_000).contains(&n));
        let ready = matches!(self.status, "ready" | "ok");
        let fresh = !stale && ready;
        let mut reported = false;
        let mut windows = vec![];
        for w in &self.windows {
            let Some(minutes) = w["windowMinutes"].as_i64().filter(|n| *n > 0) else {
                continue;
            };
            let Some(used) = w["usedPercent"]
                .as_f64()
                .filter(|n| (0.0..=100.).contains(n))
            else {
                continue;
            };
            reported = true;
            let reset = epoch(&w["resetsAt"]);
            if age.is_some_and(|a| a >= MAX_AGE) || reset.is_some_and(|r| r <= now) {
                continue;
            }
            let label = w["label"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or(w["windowKey"].as_str())
                .filter(|l| !l.is_empty() && !l.contains("-v1:"))
                .map(str::to_owned)
                .unwrap_or_else(|| match minutes {
                    300 => "five_hour".into(),
                    10080 => "weekly".into(),
                    n => format!("{n}m"),
                });
            let mut win = json!({"label":label,"windowMinutes":minutes,"usedPercent":w["usedPercent"],"pace":if !fresh{"idle"}else if used==100.{"exhaust"}else{"ok"},"burnRatePerHour":null,"projectedExhaustAt":null});
            if let Some(p) = w.get("provider") {
                win["provider"] = p.clone()
            }
            if let Some(r) = reset {
                win["resetsAt"] = json!(r);
                let elapsed = 1. - (r - now) as f64 / (minutes as f64 * 60000.);
                let diff = used - elapsed * 100.;
                if fresh && (0.05..1.).contains(&elapsed) && diff.abs() > 5. {
                    win["cyclePace"] = json!(if diff > 0. { "ahead" } else { "behind" })
                }
            }
            windows.push(win);
        }
        let status = if windows.is_empty() && reported {
            "expired"
        } else if !windows.is_empty() && stale {
            "stale"
        } else if windows.is_empty() && ready {
            "unavailable"
        } else {
            self.status
        };
        let mut row = json!({"harnessId":self.agent,"status":status,"windows":windows,"observedAt":self.at.map(stats::iso).unwrap_or_default()});
        if !self.plan.is_empty() {
            row["plan"] = json!(self.plan)
        }
        row
    }
}
pub fn groups(
    reports: &[Value],
    owner: &stats::Owner,
    installation: Option<&str>,
    now: i64,
) -> Vec<Value> {
    let mut groups = vec![];
    let mut rows: Vec<Vec<Value>> = vec![];
    let mut accounts = HashMap::<String, Vec<Sample<'_>>>::new();
    let mut order = vec![];
    for (index, d) in reports.iter().enumerate() {
        let core = owner
            .devices
            .iter()
            .find(|x| {
                !x["tokendanceInstallationId"].is_null()
                    && x["tokendanceInstallationId"] == d["installationId"]
            })
            .unwrap_or(&Value::Null);
        let mut group = fields(d, &["installationId", "deviceName"]);
        group["osType"] = json!(
            d["osType"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or(core["platform"].as_str())
                .unwrap_or("unknown")
        );
        for (k, from) in [
            ("deviceId", "id"),
            ("deviceName", "name"),
            ("online", "online"),
        ] {
            if !core[from].is_null() {
                group[k] = core[from].clone()
            }
        }
        groups.push(group);
        let mut direct = vec![];
        for a in list(either(&d["quotas"], &d["agents"])) {
            let agent = harness(a["harnessId"].as_str().unwrap_or(""));
            let plan = either(&a["planName"], &a["plan"]).as_str().unwrap_or("");
            let mut parts = Vec::<(Option<String>, Option<&str>, Vec<&Value>)>::new();
            for w in list(&a["windows"]) {
                let id = identity(&agent, plan, w["windowKey"].as_str().unwrap_or(""));
                let provider = if agent == "zcode" {
                    w["provider"].as_str()
                } else {
                    None
                };
                if let Some(p) = parts.iter_mut().find(|p| p.0 == id && p.1 == provider) {
                    p.2.push(w)
                } else {
                    parts.push((id, provider, vec![w]))
                }
            }
            if parts.is_empty() {
                parts.push((None, None, vec![]))
            }
            for (id, provider, windows) in parts {
                let label = if let Some(p) = provider
                    && plan.contains(" / ")
                {
                    plan.split(" / ")
                        .find(|s| *s == p || s.starts_with(&format!("{p} ")))
                        .unwrap_or(p)
                } else {
                    plan
                };
                let sample = Sample {
                    group: index,
                    at: observed(&a["observedAt"]),
                    agent: agent.clone(),
                    plan: label,
                    status: a["status"].as_str().unwrap_or("unknown"),
                    windows,
                };
                if let Some(id) = id {
                    if !accounts.contains_key(&id) {
                        order.push(id.clone())
                    }
                    accounts.entry(id).or_default().push(sample)
                } else {
                    direct.push(sample.snapshot(now))
                }
            }
        }
        rows.push(direct);
    }
    for id in order {
        let Some(samples) = accounts.get_mut(&id) else {
            continue;
        };
        samples.sort_by(|a, b| {
            b.valid_time(now).cmp(&a.valid_time(now)).then_with(|| {
                groups[a.group]["installationId"]
                    .as_str()
                    .cmp(&groups[b.group]["installationId"].as_str())
            })
        });
        let Some(newest) = samples.first() else {
            continue;
        };
        let n = samples
            .iter()
            .take_while(|s| s.valid_time(now) > now - MAX_AGE)
            .count()
            .max(1);
        let sources = &samples[..n];
        let Some(target) = sources
            .iter()
            .find(|s| installation.is_none_or(|i| groups[s.group]["installationId"] == i))
        else {
            continue;
        };
        // Choose one whole sample before dropping reset windows; otherwise an old
        // device can resurrect a five-hour window absent from the latest report.
        let mut row = newest.snapshot(now);
        row["accountId"] = json!(&hash(&json!([owner.subject, id]).to_string())[..24]);
        let mut seen = HashSet::new();
        row["sources"] = Value::Array(
            sources
                .iter()
                .map(|s| &groups[s.group])
                .filter(|g| seen.insert(g["installationId"].as_str()))
                .map(|g| fields(g, &["installationId", "deviceId", "deviceName"]))
                .collect(),
        );
        rows[target.group].push(row)
    }
    groups
        .into_iter()
        .zip(rows)
        .filter_map(|(mut g, a)| {
            if a.is_empty() || installation.is_some_and(|i| g["installationId"] != i) {
                return None;
            }
            g["agents"] = Value::Array(a);
            Some(g)
        })
        .collect()
}

#[test]
fn observed_accepts_epoch_and_rfc3339_without_losing_milliseconds() {
    assert_eq!(observed(&json!(1_700_000_000)), Some(1_700_000_000_000));
    assert_eq!(
        observed(&json!(1_700_000_000_123_i64)),
        Some(1_700_000_000_123)
    );
    assert_eq!(
        observed(&json!("2023-11-15T06:13:20.123+08:00")),
        Some(1_700_000_000_123)
    );
    assert_eq!(observed(&json!("invalid")), None);
    assert_eq!(observed(&Value::Null), None);
}

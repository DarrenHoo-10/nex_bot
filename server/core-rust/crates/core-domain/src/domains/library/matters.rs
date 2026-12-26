use super::{content::plain, feed::headline, shelf::number, wiki::*, *};
use crate::legacy_digest::hash;
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::json;
use std::{collections::HashSet, sync::LazyLock};

pub fn date(at: i64) -> Result<String> {
    Ok(DateTime::<Utc>::from_timestamp_millis(at)
        .ok_or(CoreError::Invalid)?
        .with_timezone(&chrono_tz::Asia::Shanghai)
        .format("%m-%d")
        .to_string())
}
fn clean(t: &str) -> &str {
    static SUFFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:\[T\d+(?:[,，\s]+T\d+)*\]|[（(]\s*(?:(?:性质[：:]\s*)?(?:用户定|用户同意|查明|实现|推测|建议，用户未定|记录)(?:[，,、·\s]+\d{2}-\d{2})?|\d{2}-\d{2})\s*[）)])\s*$").unwrap()
    });
    let mut s = t.trim();
    while let Some(m) = SUFFIX.find(s) {
        s = s[..m.start()].trim_end()
    }
    s
}
pub fn identity(t: &str) -> String {
    hash(clean(t))
}
pub fn checked<'a>(input: &'a Value, policy: &dyn Policy) -> Result<&'a str> {
    let raw = text(input, 3000)?;
    if plain(raw, &[]).trim().is_empty() {
        return Err(error(400, "请写一句话"));
    }
    if policy.looks_secret(raw) {
        return Err(error(400, "可能含密码或密钥，没有保存"));
    }
    if raw.lines().any(|s| policy.permission_memory(s)) {
        return Err(error(400, "权限请在设置里改，没有保存"));
    }
    Ok(raw)
}
fn unsafe_text(t: &str, policy: &dyn Policy) -> bool {
    t.contains(['\r', '\n', '\0']) || policy.looks_secret(t) || policy.permission_memory(t)
}
fn first(t: &str) -> String {
    if units(t) > 120 {
        format!("{}…", clip(t, 119))
    } else {
        t.into()
    }
}
pub fn manual(raw: &str, old: Option<&Page>, replace: bool, at: i64) -> Result<Value> {
    let day = date(at)?;
    let mut body = vec![];
    let mut facts = vec![];
    for line in raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if line.starts_with('#') {
            body.push(line.to_owned());
            continue;
        }
        let fact = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .unwrap_or(line)
            .trim();
        if fact.is_empty() {
            continue;
        }
        if body.is_empty() {
            body.push("## 已定的".into())
        }
        body.push(format!("- {fact}（用户定 {day}）"));
        facts.push(fact)
    }
    let title = plain(facts.first().ok_or_else(|| error(400, "请写一句话"))?, &[]);
    let mut title = title.trim().to_owned();
    let mut conclusion = first(&title);
    title = headline(&title);
    let mut meta = old.and_then(|p| p.matter.clone()).unwrap_or_else(
        || json!({"aliases":[],"turns":[],"absorbed":[],"open":"","ongoing":false,"edits":{}}),
    );
    let mut removed = array(&meta["edits"]["deleted"])
        .iter()
        .map(|v| string(v).to_owned())
        .collect::<HashSet<_>>();
    if let Some(p) = old {
        let lines = p
            .content
            .lines()
            .filter(|l| l.starts_with("- "))
            .collect::<Vec<_>>();
        let single = lines.len() == 1 && headline(clean(&lines[0][2..])) == p.title;
        if !single {
            title = p.title.clone();
            if !replace {
                let mut prior = p.content.lines().map(String::from).collect::<Vec<_>>();
                prior.push("## 改过的主意".into());
                prior.extend(body.into_iter().filter(|s| s.starts_with("- ")));
                body = prior;
            } else if p.summary != conclusion && body.iter().any(|l| l.contains(&p.summary)) {
                conclusion = p.summary.clone()
            }
        }
        removed.extend(p.content.lines().filter(|s| !s.is_empty()).map(identity));
        meta["edits"]["fixedAt"] = json!(at)
    }
    let kept = body.iter().map(|l| identity(l)).collect::<Vec<_>>();
    for key in &kept {
        removed.remove(key);
    }
    meta["edits"]["kept"] = json!(kept);
    meta["edits"]["deleted"] = json!(removed);
    let content = body.join("\n");
    if units(&content) > 3000 {
        return Err(error(400, "内容太长，请写成资料"));
    }
    meta["concluded_at"] = json!(at);
    Ok(
        json!({"title":title,"content":content,"summary":conclusion,"slug":slug(&title,"item"),"meta":meta}),
    )
}
/// D25 returns the already-authorized speaker text, without team reports,
/// tool messages, quoted assistant output or hidden/deleted turns.
pub fn validate(
    change: &Value,
    old: Option<&Page>,
    turns: &[Value],
    policy: &dyn Policy,
) -> Result<Value> {
    let invalid = || error(400, "页面字段无效");
    if change["action"] != if old.is_some() { "update" } else { "create" } {
        return Err(invalid());
    }
    let key = slug(text(&change["slug"], 200)?, "item");
    let title = change["title"]
        .as_str()
        .or_else(|| old.map(|p| p.title.as_str()))
        .ok_or_else(invalid)?
        .trim();
    let mut summary = change["conclusion"]
        .as_str()
        .or_else(|| old.map(|p| p.summary.as_str()))
        .ok_or_else(invalid)?
        .trim();
    let mut meta = old
        .and_then(|p| p.matter.clone())
        .unwrap_or_else(|| json!({"turns":[],"absorbed":[],"edits":{},"concluded_at":0}));
    let open = change["open"]
        .as_str()
        .or_else(|| meta["open"].as_str())
        .ok_or_else(invalid)?
        .trim()
        .to_owned();
    let ongoing = change["ongoing"]
        .as_bool()
        .or_else(|| meta["ongoing"].as_bool())
        .ok_or_else(invalid)?;
    let aliases = change
        .get("aliases")
        .unwrap_or(&meta["aliases"])
        .as_array()
        .ok_or_else(invalid)?
        .clone();
    if key == "index"
        || old.is_some_and(|p| p.slug != key)
        || !(1..=40).contains(&units(title))
        || !(1..=120).contains(&units(summary))
        || aliases.len() > 8
        || aliases
            .iter()
            .any(|s| !s.is_string() || unsafe_text(string(s), policy))
        || [&key, title, summary, &open]
            .iter()
            .any(|s| unsafe_text(s, policy))
    {
        return Err(invalid());
    }
    let mut body = old.map_or_else(Vec::new, |p| {
        p.content.lines().map(String::from).collect::<Vec<_>>()
    });
    let kept = array(&meta["edits"]["kept"]);
    let deleted = array(&meta["edits"]["deleted"]);
    let mut cited = array(&meta["turns"]).to_vec();
    let entries = if old.is_none() {
        change["facts"].as_array().ok_or_else(invalid)?.as_slice()
    } else if change.get("edits").is_none() && change.get("body").is_none() {
        &[]
    } else {
        change["edits"].as_array().ok_or_else(invalid)?.as_slice()
    };
    let mut removed = HashSet::new();
    let mut additions = vec![];
    let mut changed = HashSet::new();
    let mut latest = 0;
    for e in entries {
        let op = if old.is_none() {
            "add"
        } else {
            string(&e["op"])
        };
        let index = if matches!(op, "replace" | "remove") {
            let Some(i) = string(&e["at"])
                .strip_prefix('L')
                .and_then(|s| s.parse::<usize>().ok())
                .and_then(|i| i.checked_sub(1))
            else {
                continue;
            };
            if i >= body.len()
                || changed.contains(&i)
                || string(&e["reason"]).trim().is_empty()
                || kept.contains(&json!(identity(&body[i])))
                || old.is_some_and(|p| p.version > number(&meta["auto_version"]))
            {
                continue;
            }
            if op == "remove" {
                removed.insert(i);
                changed.insert(i);
                continue;
            }
            Some(i)
        } else if op == "add" {
            None
        } else {
            continue;
        };
        let fact = clean(string(&e["text"]).trim_start_matches("- "));
        if fact.is_empty() || units(fact) > 160 || unsafe_text(fact, policy) {
            continue;
        }
        let sources = array(&e["turns"])
            .iter()
            .filter_map(|r| {
                let n = string(r)
                    .strip_prefix('T')?
                    .parse::<usize>()
                    .ok()?
                    .checked_sub(1)?;
                turns.get(n)
            })
            .collect::<Vec<_>>();
        let Some(at) = sources.iter().map(|v| number(&v["at"])).max() else {
            continue;
        };
        let compact = |s: &str| s.split_whitespace().collect::<String>();
        let quote = compact(string(&e["quote"]));
        let label = match string(&e["label"]) {
            t @ ("用户定" | "用户同意")
                if !quote.is_empty()
                    && sources.iter().any(|s| {
                        s["speaker"] == "user" && compact(string(&s["prompt"])).contains(&quote)
                    }) =>
            {
                if quote.chars().count() < 4 {
                    "用户同意"
                } else {
                    t
                }
            }
            t @ ("查明" | "实现" | "推测" | "建议，用户未定") => t,
            _ => "记录",
        };
        let line = format!("- {fact}（{label} {}）", date(at)?);
        let fingerprint = json!(identity(&line));
        if kept.contains(&fingerprint) || deleted.contains(&fingerprint) {
            continue;
        }
        if let Some(i) = index {
            body[i] = line;
            changed.insert(i);
        } else {
            let section = match string(&e["section"]) {
                t @ ("已定的" | "查明的" | "注意" | "没定的" | "改过的主意" | "放弃的方案") => {
                    t
                }
                _ => "查明的",
            };
            let section = format!("## {section}");
            if deleted.contains(&json!(identity(&section))) {
                continue;
            }
            additions.push((section, line))
        }
        latest = latest.max(at);
        for s in sources {
            if !cited.iter().any(|v| v["ref"] == s["ref"]) {
                cited.push(json!({"ref":s["ref"],"at":s["at"]}))
            }
        }
    }
    let mut body = body
        .into_iter()
        .enumerate()
        .filter_map(|(i, l)| (!removed.contains(&i)).then_some(l))
        .collect::<Vec<_>>();
    for (section, line) in additions {
        if let Some(i) = body.iter().position(|s| s == &section) {
            let at = body
                .iter()
                .enumerate()
                .skip(i + 1)
                .find(|(_, s)| s.starts_with("## "))
                .map_or(body.len(), |(i, _)| i);
            body.insert(at, line)
        } else {
            body.push(section);
            body.push(line)
        }
    }
    let body = body.join("\n");
    if body.trim().is_empty() || units(&body) > 3000 || body.lines().any(|s| unsafe_text(s, policy))
    {
        return Err(invalid());
    }
    if let Some(p) = old
        && (deleted.contains(&json!(identity(&format!("- {summary}"))))
            || meta["edits"]["fixedAt"].is_number() && latest <= number(&meta["edits"]["fixedAt"]))
    {
        summary = &p.summary
    }
    let open = if deleted.contains(&json!(identity(&format!("- {open}")))) {
        string(&meta["open"]).to_owned()
    } else {
        open
    };
    meta["aliases"] = json!(aliases);
    meta["turns"] = json!(cited);
    meta["concluded_at"] = json!(latest.max(number(&meta["concluded_at"])));
    meta["open"] = json!(open);
    meta["ongoing"] = json!(ongoing);
    Ok(json!({"title":title,"slug":key,"summary":summary,"content":body,"meta":meta}))
}
pub fn format_date(at: i64) -> String {
    if at == 0 {
        return String::new();
    }
    DateTime::<Utc>::from_timestamp_millis(at)
        .map(|t| {
            t.with_timezone(&chrono_tz::Asia::Shanghai)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

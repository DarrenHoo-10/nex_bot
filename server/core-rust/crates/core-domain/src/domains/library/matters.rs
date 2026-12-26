use super::{content::plain, feed::headline, shelf::number, wiki::*, *};
use crate::legacy_digest::hash;
use crate::zone::Zone;
use regex::Regex;
use serde_json::json;
use std::{collections::HashSet, sync::LazyLock};

// Matter annotations, turn prompts and the CLI shelf share the Shanghai
// calendar. A single bundled zone covers all rows, including historical DST.
static SHANGHAI: LazyLock<Zone> =
    LazyLock::new(|| Zone::parse("Asia/Shanghai").expect("bundled Shanghai zone"));

pub fn date(at: i64) -> Result<String> {
    let d = SHANGHAI.local_date(at)?;
    Ok(format!("{:02}-{:02}", d.month(), d.day()))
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
    static MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[T\d+\]|（\d\d-\d\d）").unwrap());
    hash(clean(&MARK.replace_all(t, "")))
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
fn append_section(body: &mut Vec<String>, heading: &str, line: String) {
    if let Some(mut after) = body.iter().position(|l| l.trim() == heading) {
        for (i, s) in body.iter().enumerate().skip(after + 1) {
            let s = s.trim_start();
            if s.starts_with("# ") || s.starts_with("## ") {
                break;
            }
            if s.starts_with("- ") {
                after = i
            }
        }
        body.insert(after + 1, line)
    } else {
        if body.last().is_some_and(|s| !s.trim().is_empty()) {
            body.push(String::new())
        }
        body.push(heading.into());
        body.push(line)
    }
}
fn hashes(v: &Value) -> indexmap::IndexSet<String> {
    array(v).iter().map(|v| string(v).to_owned()).collect()
}
/// Snapshot the owner's delta before numbering lines. Never expose version
/// history to the organizer, even when the current edit removed a fact.
pub fn protect(page: &mut Page, automatic: Option<&str>) -> Result<()> {
    let Some(meta) = page.matter.as_mut() else {
        return Ok(());
    };
    let version = number(&meta["auto_version"]);
    if page.version <= version {
        return Ok(());
    }
    if version > 0 && automatic.is_none() {
        return Err(error(409, "缺少历史版本"));
    }
    let base = automatic.unwrap_or_default().lines().collect::<Vec<_>>();
    let current = page.content.lines().collect::<Vec<_>>();
    let edits = &mut meta["edits"];
    let mut kept = hashes(&edits["kept"]);
    let mut deleted = hashes(&edits["deleted"]);
    for s in &base {
        if !s.trim().is_empty() && !current.contains(s) {
            deleted.insert(identity(s));
            kept.shift_remove(&identity(s));
        }
    }
    for s in &current {
        if !s.trim().is_empty() && !base.contains(s) {
            kept.insert(identity(s));
            deleted.shift_remove(&identity(s));
        }
    }
    edits["kept"] = json!(kept.into_iter().collect::<Vec<_>>());
    edits["deleted"] = json!(deleted.into_iter().collect::<Vec<_>>());
    Ok(())
}
fn unbullet(s: &str) -> &str {
    let s = s.trim();
    clean(
        s.strip_prefix("- ")
            .or_else(|| s.strip_prefix("* "))
            .unwrap_or(s),
    )
}
const SECTIONS: [&str; 6] = [
    "已定的",
    "查明的",
    "注意",
    "没定的",
    "改过的主意",
    "放弃的方案",
];
pub fn manual(raw: &str, old: Option<&Page>, replace: bool, at: i64) -> Result<Value> {
    let day = date(at)?;
    let mut meta = old.and_then(|p| p.matter.clone()).unwrap_or_else(
        || json!({"aliases":[],"turns":[],"absorbed":[],"open":"","ongoing":false,"edits":{}}),
    );
    let mut kept = hashes(&meta["edits"]["kept"]);
    let mut deleted = hashes(&meta["edits"]["deleted"]);
    let previous = old
        .map_or("", |p| p.content.as_str())
        .lines()
        .collect::<Vec<_>>();
    let facts = previous
        .iter()
        .copied()
        .filter(|s| !s.trim().is_empty() && !s.trim_start().starts_with('#'))
        .collect::<Vec<_>>();
    let single = old.is_none_or(|p| facts.len() == 1 && headline(unbullet(facts[0])) == p.title);
    let items = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .map(unbullet)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>();
    let first_item = plain(items.first().ok_or_else(|| error(400, "请写一句话"))?, &[]);
    let title = if single {
        headline(&first_item)
    } else {
        old.unwrap().title.clone()
    };
    let mut conclusion = first(&first_item);
    let mut body = vec![];
    let format_line = |s: &str| format!("- {s}（用户定 {day}）");
    if let Some(p) = old {
        meta["edits"]["fixedAt"] = json!(at);
        if !single && replace {
            let headings = previous
                .iter()
                .filter_map(|s| s.trim().strip_prefix("## "))
                .collect::<HashSet<_>>();
            let default = if headings.len() == 1 {
                *headings.iter().next().unwrap()
            } else {
                "已定的"
            };
            let mut sections = indexmap::IndexMap::<&str, Vec<String>>::new();
            let mut section = default;
            let mut seen = HashSet::new();
            let mut changed = None;
            let mut retained = HashSet::new();
            for line in raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
                if line.starts_with('#') {
                    let h = line.trim_start_matches('#').trim();
                    section = if headings.contains(h) || SECTIONS.contains(&h) {
                        h
                    } else {
                        default
                    };
                    continue;
                }
                let item = unbullet(line);
                let key = identity(&format!("- {item}"));
                if item.is_empty() || !seen.insert(key.clone()) {
                    continue;
                }
                let text = if let Some(&s) = facts
                    .iter()
                    .find(|s| identity(&format!("- {}", unbullet(s))) == key)
                {
                    retained.insert(identity(s));
                    s.to_owned()
                } else {
                    changed.get_or_insert(item);
                    kept.insert(key.clone());
                    format_line(item)
                };
                deleted.shift_remove(&identity(&text));
                sections.entry(section).or_default().push(text);
            }
            for (h, lines) in sections {
                let heading = format!("## {h}");
                deleted.shift_remove(&identity(&heading));
                if !body.is_empty() {
                    body.push(String::new())
                }
                body.push(heading);
                body.extend(lines)
            }
            for s in &facts {
                if !retained.contains(&identity(s)) {
                    deleted.insert(identity(s));
                    kept.shift_remove(&identity(s));
                }
            }
            if let Some(v) = changed {
                conclusion = first(&plain(v, &[]))
            } else if retained.len() == facts.len()
                || retained.contains(&identity(&format!("- {}", p.summary)))
            {
                conclusion = p.summary.clone()
            }
            if deleted.contains(&identity(&format!("- {}", string(&meta["open"])))) {
                meta["open"] = json!("");
                meta["ongoing"] = json!(false);
            }
        }
    }
    if single || !replace {
        for s in previous {
            if single || identity(s) == identity(&format!("- {}", old.unwrap().summary)) {
                if !s.trim().is_empty() {
                    deleted.insert(identity(s));
                    kept.shift_remove(&identity(s));
                }
            } else {
                body.push(s.to_owned())
            }
        }
        for s in items {
            let l = format_line(s);
            for key in [identity("## 已定的"), identity(&l)] {
                deleted.shift_remove(&key);
                kept.insert(key);
            }
            append_section(&mut body, "## 已定的", l)
        }
    }
    meta["edits"]["kept"] = json!(kept.into_iter().collect::<Vec<_>>());
    meta["edits"]["deleted"] = json!(deleted.into_iter().collect::<Vec<_>>());
    let content = body.join("\n");
    if units(&content) > 3000 {
        return Err(error(400, "这条记忆太长了，请在编辑里精简"));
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
    let mut ongoing = change["ongoing"]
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
        p.content
            .replace("\r\n", "\n")
            .split('\n')
            .map(String::from)
            .collect::<Vec<_>>()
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
                || unsafe_text(&body[i], policy)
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
        static PREFIX: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)^(?:L\d+\s*[:：]\s*|-(?:\s+|$))+").unwrap());
        let raw = string(&e["text"]);
        if unsafe_text(raw, policy) {
            continue;
        }
        let stripped = PREFIX.replace(raw.trim_start(), "");
        let fact = clean(&stripped);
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
        append_section(&mut body, &section, line)
    }
    let body = body.join(if old.is_some_and(|p| p.content.contains("\r\n")) {
        "\r\n"
    } else {
        "\n"
    });
    if body.trim().is_empty() || units(&body) > 3000 || body.lines().any(|s| unsafe_text(s, policy))
    {
        return Err(invalid());
    }
    let title = old
        .filter(|_| {
            meta["edits"]["fixedAt"].is_number() && latest <= number(&meta["edits"]["fixedAt"])
        })
        .map_or(title, |p| p.title.as_str());
    if let Some(p) = old
        && (deleted.contains(&json!(identity(&format!("- {summary}"))))
            || meta["edits"]["fixedAt"].is_number() && latest <= number(&meta["edits"]["fixedAt"]))
    {
        summary = &p.summary
    }
    let open = if deleted.contains(&json!(identity(&format!("- {open}")))) {
        if string(&meta["open"]).is_empty() {
            ongoing = meta["ongoing"] == true;
        }
        string(&meta["open"]).to_owned()
    } else {
        open
    };
    if old.is_some_and(|p| summary != p.summary) {
        if latest > number(&meta["edits"]["fixedAt"])
            && let Some(m) = meta["edits"].as_object_mut()
        {
            m.remove("fixedAt");
        }
        if latest <= number(&meta["concluded_at"]) {
            latest = turns
                .iter()
                .map(|t| number(&t["at"]))
                .max()
                .unwrap_or(latest)
        }
    }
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
    SHANGHAI
        .wall(at)
        .map(|t| format!("{} {:02}:{:02}", t.date(), t.hour(), t.minute()))
        .unwrap_or_default()
}

/// Numbered edits can address only the actual lines sent to the model.
pub fn check<'a>(
    change: &Value,
    batch: &work::Batch,
    available: &'a std::collections::HashMap<String, (Page, bool)>,
    policy: &dyn Policy,
) -> Result<(Option<&'a Page>, Value)> {
    let old = if batch.project.is_empty() && change["action"] == "create" {
        None
    } else {
        available.get(&slug(string(&change["slug"]), "item"))
    };
    let mut item = change.clone();
    if matches!(old, Some((_, false)))
        && let Some(edits) = item["edits"].as_array_mut()
    {
        edits.retain(|e| e["op"] == "add")
    }
    let page = old.map(|v| &v.0);
    Ok((page, validate(&item, page, &batch.turns, policy)?))
}

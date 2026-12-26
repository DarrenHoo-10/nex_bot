//! Compute reminders from current, authorized originals. Never use generated
//! passages, deleted sources, notification history or stale document summaries.
use super::{
    reminders::{Inputs, mentions, norm},
    shelf::{Inventory, Shelf, number},
    wiki::*,
    *,
};
use crate::legacy_digest::hash;
use indexmap::IndexMap;
use regex::Regex;
use serde_json::json;
use std::{collections::HashSet, sync::LazyLock};
const DAY: i64 = 86400000;
fn fields(text: &str) -> IndexMap<String, (String, String)> {
    static PAIR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^ {0,3}(?:[-*] )?([\p{L}\p{N} ._-]{0,28}(?:版本号?|截止日期|发布日期|生效日期|保留天数|超时时间))\s*[:：]\s*(v?[0-9]+(?:[./-][0-9]+){0,3}(?:\s*(?:天|秒|分钟|小时|ms|s))?)\s*$").unwrap()
    });
    let mut out = IndexMap::<String, (String, String)>::new();
    let mut open = None;
    for line in text.lines() {
        if let Some(mark) = fence(line) {
            match open {
                None => open = Some(mark),
                Some(f) if mark.starts_with(f) => open = None,
                _ => {}
            }
            continue;
        }
        if open.is_some() || units(line) > 128 {
            continue;
        }
        let Some(m) = PAIR.captures(line) else {
            continue;
        };
        let key = norm(&m[1]);
        let mut value = norm(&m[2]).trim_start_matches('v').replace(' ', "");
        if key.ends_with("日期") {
            let parts = value.split(['.', '/', '-']).collect::<Vec<_>>();
            if parts.len() == 3 && parts[0].len() == 4 {
                value = format!("{}-{:0>2}-{:0>2}", parts[0], parts[1], parts[2])
            }
        }
        if out.get(&key).is_some_and(|v| v.0 != value) {
            value.clear()
        }
        out.insert(key, (value, line.trim().to_owned()));
    }
    out
}
struct Source {
    id: String,
    book: String,
    doc: String,
    revision: String,
    title: String,
    text: String,
    at: i64,
    saved: bool,
    seen: bool,
    topic: bool,
    links: Vec<String>,
}
impl Source {
    fn edition(&self) -> [&str; 2] {
        [&self.id, &self.revision]
    }
    fn excerpt(&self, label: &str, text: &str) -> Value {
        let excerpt = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(140)
            .collect::<String>();
        json!({"label":label,"title":self.title,"updatedAt":self.at,"excerpt":excerpt})
    }
}
fn review(docs: &[Source], input: &mut Inputs, at: i64) {
    let mut index = IndexMap::new();
    for doc in docs.iter().filter(|d| !d.topic) {
        for (key, (value, line)) in fields(&doc.text) {
            if !value.is_empty() {
                index
                    .entry((&doc.book, key))
                    .or_insert_with(Vec::new)
                    .push((doc, value, line))
            }
        }
    }
    for ((_, field), entries) in index {
        let Some((left, value, a)) = entries.iter().find(|v| v.0.saved) else {
            continue;
        };
        let Some((right, _, b)) = entries.iter().find(|v| &v.1 != value) else {
            continue;
        };
        input
            .disputed
            .extend(entries.iter().map(|v| v.0.id.clone()));
        let mut editions = [left.edition(), right.edition()];
        editions.sort();
        input.findings.push(json!({"key":hash(&json!(["conflict",field,editions]).to_string()),"title":left.title,
            "updatedAt":left.at.max(right.at),"high":false,"muted":false,"rank":42,"kind":"audit",
            "reason":format!("同一本书的「{field}」有不同记录"),"insight":{"kind":"conflict","advice":"请对照适用范围和生效日期，确认是否需要修订原文。",
            "sources":[left.excerpt("收藏章节",a),right.excerpt("对照章节",b)]}}));
    }
    for d in docs
        .iter()
        .filter(|d| d.saved && !input.disputed.contains(&d.id) && at - d.at >= 90 * DAY)
    {
        input.findings.push(json!({"key":hash(&json!(["stale",d.edition()]).to_string()),"title":d.title,"updatedAt":d.at,"high":false,
            "muted":false,"rank":22,"kind":"audit","reason":format!("收藏资料已有 {} 天未更新",(at-d.at)/DAY),
            "insight":{"kind":"stale","advice":"请核对是否仍然适用。时间久并不表示内容有误。","sources":[d.excerpt("收藏章节",&d.text)]}}))
    }
}
pub fn evaluate(
    inv: &Inventory,
    shelf: &Shelf,
    input: &mut Inputs,
    options: &Value,
    policy: &dyn Policy,
    at: i64,
) {
    let enabled = |flag: &str, kind: &str| {
        options[flag] == true && !array(&options["mutedKinds"]).contains(&json!(kind))
    };
    let audit = enabled("audit", "audit");
    let discover = enabled("discover", "connection");
    if !inv.initialized
        || !inv.source.enabled
        || options["enabled"] != true
        || !input.can_read
        || !audit && !discover
    {
        return;
    }
    let safe = |s: &str| {
        !policy.looks_secret(s) && !s.contains("{{secret:") && policy.sensitive_words(s).is_empty()
    };
    let mut docs = vec![];
    for t in &input.pinned {
        if options["useTopics"] != true || !safe(string(&t["text"])) || !safe(string(&t["title"])) {
            continue;
        }
        docs.push(Source {
            id: string(&t["id"]).into(),
            book: String::new(),
            doc: String::new(),
            revision: string(&t["revision"]).into(),
            title: string(&t["title"]).into(),
            text: string(&t["text"]).into(),
            at: number(&t["updatedAt"]),
            saved: false,
            seen: true,
            topic: true,
            links: vec![],
        })
    }
    for v in &shelf.views {
        let book = &v["book"];
        let title = string(&book["title"]);
        if book["scope"] != "workspace" || !safe(title) {
            continue;
        }
        for c in array(&book["chapters"]) {
            let Some(ch) = shelf.chapters.iter().find(|ch| ch.id == c["id"]) else {
                continue;
            };
            let m = &ch.material;
            if !m["documentId"].is_string()
                || m["item"]["scope"] != "workspace"
                || m["projectDecision"] == true
                || c["isIndex"] == true
                || !safe(&ch.title)
                || !safe(string(&m["item"]["title"]))
            {
                continue;
            }
            let Some(text) = ch
                .sources
                .first()
                .and_then(|s| s["content"].as_str())
                .filter(|s| !s.is_empty() && safe(s))
            else {
                continue;
            };
            let r = inv.readings.get(&ch.id).unwrap_or(&Value::Null);
            let links = array(&c["outLinks"])
                .iter()
                .filter_map(|l| {
                    array(&book["chapters"])
                        .iter()
                        .find(|c| c["id"] == l["chapterId"])
                        .map(|c| string(&c["documentId"]).to_owned())
                })
                .collect();
            docs.push(Source {
                id: ch.id.clone(),
                book: string(&book["id"]).into(),
                doc: string(&m["documentId"]).into(),
                revision: string(&c["revision"]).into(),
                title: if title == ch.title {
                    title.into()
                } else {
                    format!("{title} · {}", ch.title)
                },
                text: text.into(),
                at: number(&c["updatedAt"]),
                saved: c["saved"] == true && r["seen_revision"].is_string(),
                seen: c["unread"] != true,
                topic: false,
                links,
            })
        }
    }
    let mute = string(&options["muted"])
        .split('，')
        .filter(|t| !t.is_empty())
        .map(norm)
        .collect::<Vec<_>>();
    docs.retain(|d| d.at > 0 && d.at <= at && !mute.iter().any(|t| norm(&d.title).contains(t)));
    docs.sort_by(|a, b| b.at.cmp(&a.at).then(a.id.cmp(&b.id)));
    if audit {
        review(&docs, input, at)
    }
    if !discover {
        return;
    }
    let focus = string(&options["focus"])
        .split('，')
        .filter(|s| !s.is_empty())
        .map(norm)
        .collect::<Vec<_>>();
    let prior = docs
        .iter()
        .filter(|d| {
            (d.saved || d.topic) && at - d.at >= 14 * DAY && !input.disputed.contains(&d.id)
        })
        .collect::<Vec<_>>();
    let mut used = docs
        .iter()
        .filter(|d| d.saved)
        .map(|d| &d.doc)
        .collect::<HashSet<_>>();
    for d in &docs {
        if d.topic
            || d.seen
            || used.contains(&d.doc)
            || input.disputed.contains(&d.id)
            || at - d.at > 7 * DAY
        {
            continue;
        }
        let title = norm(&d.title);
        let linked = d
            .links
            .iter()
            .find_map(|id| prior.iter().find(|p| &p.doc == id));
        let pinned = prior
            .iter()
            .find(|p| p.topic && mentions(&title, &norm(&p.title)));
        let matched = prior.iter().find(|p| {
            p.saved
                && focus
                    .iter()
                    .any(|k| mentions(&title, k) && mentions(&norm(&p.title), k))
        });
        let Some(previous) = linked.or(pinned).or(matched) else {
            continue;
        };
        let focused = focus.iter().any(|k| {
            mentions(&title, k)
                && (linked.is_some() || pinned.is_none_or(|p| !mentions(&norm(&p.title), k)))
        });
        let high = if linked.is_some() {
            focused || pinned.is_some()
        } else {
            pinned.is_some() && focused
        };
        let mut reason = vec![if linked.is_some() {
            "引用了早先收藏的资料"
        } else if pinned.is_some() {
            "与早先的常驻主题相关"
        } else {
            "与早先的收藏命中同一重点词"
        }];
        if linked.is_some() && pinned.is_some() {
            reason.push("匹配常驻主题")
        }
        if focused && (linked.is_some() || pinned.is_some()) {
            reason.push("匹配重点关键词")
        }
        input.findings.push(json!({"key":hash(&json!(["connection",d.edition()]).to_string()),"title":d.title,"updatedAt":d.at,"kind":"connection","high":high,"muted":false,"rank":if high{101}else{32},"reason":reason.join(" · "),"insight":{"kind":"connection","advice":"建议对照这两份资料，看看新内容是否会改变原有方案。","sources":[previous.excerpt(if previous.topic{"常驻主题"}else{"早先收藏"},&previous.text),d.excerpt("近期未读资料",&d.text)]}}));
        used.insert(&d.doc);
    }
}

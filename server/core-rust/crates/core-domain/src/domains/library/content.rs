//! Wire-stable reading anchors. The insertion order of properties is significant.
use super::{wiki::*, *};
use crate::legacy_digest::{hash, json_stringify};
use regex::Regex;
use serde_json::json;
use std::{collections::HashMap, sync::LazyLock};
use unicode_normalization::UnicodeNormalization;

pub fn anchor(parts: Value) -> String {
    let js = serde_json::from_value(parts).expect("JSON parts");
    hash(&json_stringify(&js).expect("defined parts"))[..32].to_owned()
}
pub fn normalize(s: &str) -> String {
    s.nfkc().collect::<String>().trim().to_lowercase()
}
pub fn block_text(b: &Value) -> String {
    std::iter::once(string(&b["text"]))
        .chain(array(&b["rows"]).iter().flat_map(array).map(string))
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_owned()
}
pub fn semantic(b: &Value) -> String {
    if matches!(string(&b["kind"]), "code" | "template") {
        return string(&b["text"]).to_owned();
    }
    block_text(b)
        .replace("**", "")
        .replace('`', "")
        .nfkc()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['。', '；', '，'])
        .to_owned()
}
pub fn identify(id: &str, mut blocks: Vec<Value>) -> Vec<Value> {
    let mut counts = HashMap::new();
    for b in &mut blocks {
        let key = semantic(b);
        let nth = counts.entry(key.clone()).or_insert(0usize);
        b["id"] = json!(anchor(json!([id, key, *nth])));
        *nth += 1;
    }
    blocks
}
pub fn revision(id: &str, scope: &str, blocks: &[Value]) -> String {
    anchor(json!([
        id,
        scope,
        blocks.iter().map(semantic).collect::<Vec<_>>()
    ]))
}
pub fn blocks(content: &str, sources: &[String]) -> Vec<Value> {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^#{1,6}\s+").unwrap());
    static LIST: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*([-*+]|[0-9]+[.)、])\s+").unwrap());
    static NOTE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^\[!(NOTE|IMPORTANT|TIP)\]\s*").unwrap());
    static SEP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^:?-{3,}:?$").unwrap());
    fn cells(line: &str) -> Vec<&str> {
        let line = line.trim();
        let line = line.strip_prefix('|').unwrap_or(line);
        line.strip_suffix('|')
            .unwrap_or(line)
            .split('|')
            .map(str::trim)
            .collect()
    }
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<_> = normalized.split('\n').collect();
    let table = |i: usize| {
        lines[i].contains('|')
            && lines
                .get(i + 1)
                .is_some_and(|s| s.contains('|') && cells(s).iter().all(|v| SEP.is_match(v)))
    };
    let mut out = vec![];
    let mut i = 0;
    while i < lines.len() {
        let s = lines[i];
        if s.trim().is_empty() {
            i += 1;
            continue;
        }
        let mut rows = None;
        let (kind, text) = if let Some(mark) = fence(s) {
            let start = i + 1;
            i = start;
            while i < lines.len() && !lines[i].trim_start().starts_with(mark) {
                i += 1
            }
            let lang = s.trim_start()[mark.len()..].trim().to_lowercase();
            let body = lines[start..i].join("\n");
            i += 1;
            (
                if matches!(lang.as_str(), "template" | "模板") {
                    "template"
                } else {
                    "code"
                },
                body,
            )
        } else if let Some(m) = HEADER.find(s) {
            i += 1;
            ("heading", s[m.end()..].trim().to_owned())
        } else if table(i) {
            let mut data = vec![cells(s)];
            i += 2;
            while i < lines.len()
                && lines[i].contains('|')
                && cells(lines[i]).len() == data[0].len()
            {
                data.push(cells(lines[i]));
                i += 1
            }
            rows = Some(json!(data));
            ("table", String::new())
        } else if let Some(first) = LIST.captures(s) {
            let numbered = first[1].len() > 1;
            let mut items = vec![];
            while let Some(m) = lines.get(i).and_then(|line| LIST.captures(line)) {
                if (m[1].len() > 1) != numbered {
                    break;
                }
                items.push(&lines[i][m.get(0).unwrap().end()..]);
                i += 1
            }
            let check = items.iter().all(|s| {
                s.strip_prefix("[ ]")
                    .is_some_and(|t| t.starts_with(char::is_whitespace))
            });
            rows = Some(json!(
                items
                    .iter()
                    .map(|v| [if check { v[3..].trim() } else { *v }])
                    .collect::<Vec<_>>()
            ));
            (
                if check {
                    "checklist"
                } else if numbered {
                    "ordered"
                } else {
                    "list"
                },
                String::new(),
            )
        } else if s.starts_with('>') {
            let mut parts = vec![];
            while let Some(t) = lines.get(i).and_then(|v| v.strip_prefix('>')) {
                parts.push(t.strip_prefix(char::is_whitespace).unwrap_or(t));
                i += 1
            }
            let text = parts.join("\n");
            (
                if NOTE.is_match(&text) {
                    "callout"
                } else {
                    "quote"
                },
                NOTE.replace(&text, "").into_owned(),
            )
        } else {
            let start = i;
            i += 1;
            while i < lines.len() {
                let next = lines[i];
                if next.trim().is_empty()
                    || HEADER.is_match(next)
                    || next.starts_with('>')
                    || fence(next).is_some()
                    || LIST.is_match(next)
                    || table(i)
                {
                    break;
                }
                i += 1;
            }
            ("paragraph", lines[start..i].join("\n").trim().to_owned())
        };
        if !text.trim().is_empty() || rows.is_some() {
            let mut block = json!({"kind":kind,"text":text,"sourceIds":if kind=="heading"{&[][..]}else{sources}});
            if let Some(v) = rows {
                block["rows"] = v
            }
            out.push(block)
        }
    }
    if !out.is_empty() && out.iter().all(|v| v["kind"] == "heading") {
        return vec![json!({"kind":"paragraph","text":content,"sourceIds":sources})];
    }
    out
}
pub fn parts(id: &str, title: &str, content: &str) -> Vec<(String, String, String)> {
    static HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(#{1,2})\s+(.+)").unwrap());
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<_> = normalized.split('\n').collect();
    let mut headings = vec![];
    let mut open = None;
    for (i, &line) in lines.iter().enumerate() {
        if let Some(mark) = fence(line) {
            match open {
                None => open = Some(mark),
                Some(f) if mark.starts_with(f) => open = None,
                _ => {}
            }
        } else if open.is_none()
            && let Some(m) = HEADING.captures(line)
        {
            headings.push((i, m[1].len(), m[2].trim().to_owned()))
        }
    }
    if headings
        .first()
        .is_some_and(|(i, _, t)| *i == 0 && t == title)
    {
        lines[0] = "";
        headings.remove(0);
    }
    let depth = if headings.iter().any(|h| h.1 == 1) {
        1
    } else {
        2
    };
    let mut start = 0;
    let mut name = "概述".to_owned();
    let mut sections = vec![];
    for (i, _, next) in headings
        .into_iter()
        .filter(|h| h.1 == depth)
        .chain(std::iter::once((lines.len(), 0, String::new())))
    {
        let text = lines[start..i].join("\n").trim().to_owned();
        if start != 0 || !text.is_empty() {
            sections.push((name.clone(), if text.is_empty() { name } else { text }))
        }
        name = next;
        start = i + 1;
    }
    if sections.is_empty() {
        sections.push(("正文".to_owned(), content.to_owned()))
    }
    let mut counts = HashMap::new();
    sections
        .into_iter()
        .map(|(title, text)| {
            let key = normalize(&title);
            let n = counts.entry(key.clone()).or_insert(0);
            let chapter = anchor(json!([id, key, *n]));
            *n += 1;
            (chapter, title, text)
        })
        .collect()
}
pub fn plain(text: &str, pages: &[Value]) -> String {
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"`[^`\n]+`|\[\[([^\[\]\r\n]+)\]\]").unwrap());
    let mut open = None;
    text.split('\n')
        .map(|line| {
            if let Some(mark) = fence(line) {
                match open {
                    None => open = Some(mark),
                    Some(f) if mark.starts_with(f) => open = None,
                    _ => {}
                }
                return line.to_owned();
            }
            if open.is_some() {
                return line.to_owned();
            }
            LINK.replace_all(line, |m: &regex::Captures<'_>| {
                let Some(inner) = m.get(1) else {
                    return m[0].to_owned();
                };
                let (target, label) = inner
                    .as_str()
                    .split_once('|')
                    .unwrap_or((inner.as_str(), ""));
                if !label.trim().is_empty() {
                    return label.trim().to_owned();
                }
                let key = target.trim().to_lowercase();
                let mut by_title = pages
                    .iter()
                    .filter(|p| string(&p["title"]).trim().to_lowercase() == key);
                pages
                    .iter()
                    .find(|p| p["documentId"] == target.trim())
                    .or_else(|| {
                        pages
                            .iter()
                            .find(|p| string(&p["pageSlug"]).to_lowercase() == key)
                    })
                    .or_else(|| {
                        let first = by_title.next();
                        if by_title.next().is_none() {
                            first
                        } else {
                            None
                        }
                    })
                    .map_or(target.trim(), |p| string(&p["title"]))
                    .to_owned()
            })
            .into_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
        .replace("**", "")
        .replace('`', "")
}

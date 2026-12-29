use super::*;
use crate::legacy_digest::hash;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};
use unicode_normalization::UnicodeNormalization;

pub fn units(t: &str) -> usize {
    t.encode_utf16().count()
}
pub fn clip(s: &str, n: usize) -> &str {
    let mut count = 0;
    for (i, c) in s.char_indices() {
        count += c.len_utf16();
        if count > n {
            return &s[..i];
        }
    }
    s
}
pub fn text(v: &Value, n: usize) -> Result<&str> {
    v.as_str()
        .filter(|s| units(s) <= n && !s.trim().is_empty() && !s.contains('\0'))
        .map(str::trim)
        .ok_or_else(|| error(400, "请输入有效内容（长度超出限制或为空）"))
}
pub fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
pub fn array(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
pub fn slug(s: &str, prefix: &str) -> String {
    static INVALID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}_]+").expect("slug"));
    let norm = s.nfkc().collect::<String>().to_lowercase();
    let safe = INVALID.replace_all(norm.trim(), "-");
    let key = clip(safe.trim_matches('-'), 64);
    if key.is_empty() {
        format!("{}-{}", prefix, &hash(s)[..8])
    } else {
        key.to_owned()
    }
}
pub fn cover_valid(s: &str) -> bool {
    matches!(
        s,
        "me" | "nex" | "invest" | "work" | "tech" | "travel" | "read" | "notes"
    )
}
pub fn cover(title: &str, key: &str) -> &'static str {
    let title = title.to_lowercase();
    for (tag, terms) in [
        ("me", "关于我|个人偏好"),
        ("nex", "nexbot|nexagent|nex_bot"),
        ("invest", "投资|财报|金融|市场|研究"),
        ("work", "工作|计划|日程|日常|周报|会议"),
        ("tech", "技术|工程|开发|项目|环境|部署|代码"),
        ("travel", "旅行|出行|行程|出游"),
        ("read", "阅读|读书|摘录|写作"),
    ] {
        if terms.split('|').any(|t| title.contains(t)) {
            return tag;
        }
    }
    ["notes", "work", "tech", "read", "travel", "invest"]
        [usize::from_str_radix(key.get(..4).unwrap_or(""), 16).unwrap_or_default() % 6]
}

pub fn fence(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let c = line.chars().next()?;
    if !matches!(c, '`' | '~') {
        return None;
    }
    let len = line.len() - line.trim_start_matches(c).len();
    (len >= 3).then_some(&line[..len])
}
pub fn wiki_links(markdown: &str) -> Vec<(String, String)> {
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[\[([^\[\]\r\n]+)\]\]").expect("wiki"));
    static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new("`[^`]*`").expect("code"));
    static PATH: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:/|[A-Za-z]:\\|workspace/)").expect("path"));
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut open = None;
    let normalized = markdown.replace("\r\n", "\n").replace('\r', "\n");
    for line in normalized.lines() {
        if let Some(mark) = fence(line) {
            match open {
                None => open = Some(mark),
                Some(prev) if mark.starts_with(prev) => open = None,
                _ => (),
            }
            continue;
        }
        if open.is_some() {
            continue;
        }
        for m in LINK.captures_iter(&CODE.replace_all(line, "")) {
            let inner = m[1].trim();
            let (target, label) = inner.split_once('|').unwrap_or((inner, inner));
            let (target, label) = (target.trim(), label.trim());
            if !target.is_empty()
                && !PATH.is_match(target)
                && seen.insert((target.to_lowercase(), label.to_owned()))
            {
                out.push((target.to_owned(), label.to_owned()));
            }
        }
    }
    out
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Page {
    pub id: String,
    pub title: String,
    pub slug: String,
    pub summary: String,
    pub content: String,
    #[serde(skip)]
    pub catalog: Option<Box<PageIndex>>,
    pub legacy_seq: i64,
    pub access_level: String,
    pub version: i64,
    pub page_order: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub source: Value,
    pub matter: Option<Value>,
    pub writer: Option<String>,
}
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    pub created_at: i64,
    pub id: String,
    pub title: String,
    pub slug: String,
    pub description: String,
    pub scope: String,
    pub bot_id: Option<String>,
    pub bot_name: Option<String>,
    pub cover: Option<String>,
    pub index_document_id: Option<String>,
    pub version: i64,
    pub project_key: Option<String>,
    pub legacy: bool,
    pub pages: Vec<Page>,
}
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct PageIndex {
    pub chars: usize,
    pub units: usize,
    pub links: Vec<(String, String)>,
    pub chapters: Vec<Value>,
}
pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub label: String,
    pub kind: &'static str,
}
#[derive(Default)]
pub struct Graph {
    pub links: Vec<Edge>,
    pub broken: Vec<Value>,
}
impl Book {
    pub fn is_index(&self, p: &Page) -> bool {
        self.legacy || self.index_document_id.as_deref() == Some(&p.id)
    }
    pub fn summary(&self) -> Value {
        let mut v = json!({"id":self.id,"slug":self.slug,"title":self.title,"description":self.description,
            "scope":self.scope,"cover":self.cover.as_deref().filter(|s|cover_valid(s)),"pageCount":self.pages.len(),
            "totalChars":self.pages.iter().map(|p|p.catalog.as_ref().map_or_else(||p.content.chars().count(),|c|c.chars)).sum::<usize>(),"version":self.version,
            "updatedAt":self.pages.iter().map(|p|p.updated_at).max().unwrap_or_default()});
        if self.legacy {
            v["legacyDocumentId"] = json!(self.id)
        }
        v
    }
    pub fn resolve(&self, raw: &str, strict: bool) -> Result<usize> {
        let raw = raw.trim();
        if raw.is_empty() {
            return self
                .pages
                .iter()
                .position(|p| self.is_index(p))
                .or_else(|| (!self.pages.is_empty()).then_some(0))
                .ok_or(CoreError::NotFound);
        }
        if let Some(i) = self.pages.iter().position(|p| p.id == raw) {
            return Ok(i);
        }
        if strict {
            return Err(error(409, "页面已变化或已删除，请刷新后重试"));
        }
        let lower = raw.to_lowercase();
        if self.legacy && (lower == "index" || lower == self.slug) {
            return Ok(0);
        }
        if let Some(i) = self
            .pages
            .iter()
            .position(|p| p.slug.to_lowercase() == lower)
        {
            return Ok(i);
        }
        let mut found = self
            .pages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.title.trim().to_lowercase() == lower);
        let (i, _) = found.next().ok_or_else(|| {
            error(
                400,
                format!("知识库「{}」中未找到页面「{}」", self.title, raw),
            )
        })?;
        if found.next().is_some() {
            return Err(error(
                400,
                format!(
                    "知识库「{}」中存在多个同名页面「{}」，请改用页标识或 ID",
                    self.title, raw
                ),
            ));
        }
        Ok(i)
    }
    /// Resolve only against this visibility snapshot. A hidden target cannot
    /// contribute title, label, backlink count or orphan status.
    pub fn graph(&self) -> Graph {
        let mut g = Graph::default();
        if self.legacy {
            return g;
        }
        let mut ids = HashMap::new();
        let mut slugs = HashMap::new();
        let mut titles = HashMap::new();
        for (i, p) in self.pages.iter().enumerate() {
            ids.insert(p.id.as_str(), i);
            slugs.insert(p.slug.to_lowercase(), i);
            titles
                .entry(p.title.trim().to_lowercase())
                .and_modify(|v| *v = None)
                .or_insert(Some(i));
        }
        for (from, p) in self.pages.iter().enumerate() {
            let mut seen = HashSet::new();
            for (target, label) in p
                .catalog
                .as_ref()
                .map_or_else(|| wiki_links(&p.content), |c| c.links.clone())
            {
                let key = target.to_lowercase();
                if let Some(&to) = ids
                    .get(target.as_str())
                    .or_else(|| slugs.get(&key))
                    .or_else(|| titles.get(&key).and_then(Option::as_ref))
                {
                    if from != to && seen.insert(to) {
                        g.links.push(Edge {
                            from,
                            to,
                            label,
                            kind: if self.is_index(p) { "index" } else { "ref" },
                        })
                    }
                } else {
                    g.broken.push(json!({"fromSlug":p.slug,"target":target}))
                }
            }
        }
        g
    }
    fn page_summary(&self, i: usize, out: usize, back: usize) -> Value {
        let p = &self.pages[i];
        json!({"id":p.id,"bookId":self.id,"slug":p.slug,"title":p.title,"summary":p.summary,"order":p.page_order,
            "isIndex":self.is_index(p),"chars":p.catalog.as_ref().map_or_else(||units(&p.content),|c|c.units),"version":p.version,"updatedAt":p.updated_at,
            "outLinkCount":out,"backLinkCount":back})
    }
    pub fn toc(&self) -> Value {
        let g = self.graph();
        let mut counts = vec![(0usize, 0usize); self.pages.len()];
        for e in &g.links {
            counts[e.from].0 += 1;
            counts[e.to].1 += 1;
        }
        let mut pages: Vec<_> = counts
            .into_iter()
            .enumerate()
            .map(|(i, (out, back))| self.page_summary(i, out, back))
            .collect();
        pages.sort_by_key(|p| p["isIndex"] != true);
        let orphans = pages
            .iter()
            .filter(|p| p["isIndex"] != true && p["backLinkCount"] == 0)
            .map(|p| &p["slug"])
            .collect::<Vec<_>>();
        json!({"book":self.summary(),"indexPage":pages.first(),"pages":pages,"brokenLinks":g.broken,"orphanSlugs":orphans})
    }
    pub fn detail(&self, i: usize) -> Value {
        let g = self.graph();
        let mut v = self.page_summary(
            i,
            g.links.iter().filter(|e| e.from == i).count(),
            g.links.iter().filter(|e| e.to == i).count(),
        );
        let p = &self.pages[i];
        let link = |e: &Edge, j: usize| {
            let t = &self.pages[j];
            json!({"documentId":t.id,"bookSlug":self.slug,"pageSlug":t.slug,"title":t.title,
                "linkText":if e.label.is_empty(){&t.title}else{&e.label},"kind":e.kind})
        };
        v["bookSlug"] = json!(self.slug);
        v["bookTitle"] = json!(self.title);
        v["content"] = json!(p.content);
        v["outLinks"] = g
            .links
            .iter()
            .filter(|e| e.from == i)
            .map(|e| link(e, e.to))
            .collect();
        v["backLinks"] = g
            .links
            .iter()
            .filter(|e| e.to == i)
            .map(|e| link(e, e.from))
            .collect();
        v["brokenLinks"] = g
            .broken
            .iter()
            .filter(|v| v["fromSlug"] == p.slug)
            .map(|v| v["target"].clone())
            .collect();
        v
    }
    pub fn warnings(&self, i: usize) -> Vec<String> {
        let p = &self.pages[i];
        let mut out = vec![];
        let n = units(&p.content);
        if n > 12000 {
            out.push(format!("当前页正文已达 {n} 字符（建议每页 2,000–6,000 字符），推荐按 LLM Wiki 思路拆分为多个专题页并用 [[页标识]] 互相索引。"))
        }
        let g = self.graph();
        let broken = g
            .broken
            .iter()
            .filter(|v| v["fromSlug"] == p.slug)
            .map(|v| string(&v["target"]))
            .collect::<Vec<_>>();
        if !broken.is_empty() {
            let mut msg = format!(
                "检测到未解析的双链目标：{}",
                broken[..broken.len().min(12)].join("、")
            );
            if broken.len() > 12 {
                msg.push_str(&format!(" 等 {} 处", broken.len()))
            }
            out.push(msg);
        }
        out
    }
}
pub fn find_book<'a>(books: &'a [Book], key: &str, kind: &str) -> Result<Option<&'a Book>> {
    let key = key.trim();
    for legacy in [false, true] {
        if kind == "book" && legacy || kind == "legacy_doc" && !legacy {
            continue;
        }
        let all = || books.iter().filter(|b| b.legacy == legacy);
        if let Some(b) = all().find(|b| b.id == key) {
            return Ok(Some(b));
        }
        if matches!(kind, "book" | "legacy_doc") {
            return Err(error(
                409,
                if legacy {
                    "文档已变化或已升级，请刷新后重试"
                } else {
                    "知识库已变化，请刷新后重试"
                },
            ));
        }
        let lower = key.to_lowercase();
        for by_title in [legacy, !legacy] {
            let mut found = all().filter(|b| {
                if by_title {
                    b.title.to_lowercase() == lower
                } else {
                    b.slug.to_lowercase() == lower
                }
            });
            if let Some(b) = found.next() {
                if found.next().is_some() {
                    return Err(error(
                        400,
                        format!("存在多个同名知识库「{key}」，请改用唯一 slug 或 ID 指定"),
                    ));
                }
                return Ok(Some(b));
            }
        }
    }
    Ok(None)
}

use super::{content::*, edit::stale, wiki::*, *};
use icu_collator::{Collator, CollatorBorrowed};
use icu_locale_core::locale;
use indexmap::IndexMap;
use regex::Regex;
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

static ZH: LazyLock<CollatorBorrowed<'static>> = LazyLock::new(|| {
    Collator::try_new(locale!("zh-CN").into(), Default::default()).expect("zh-CN")
});
pub(super) static EN: LazyLock<CollatorBorrowed<'static>> = LazyLock::new(|| {
    Collator::try_new(locale!("en-US").into(), Default::default()).expect("en-US")
});

#[derive(Default)]
pub struct Inventory {
    pub merged: HashMap<String, Vec<Value>>,
    pub source: Snapshot,
    pub books: Vec<Book>,
    pub readings: HashMap<String, Value>,
    pub initialized: bool,
    pub compose: bool,
    pub settings_version: i64,
    pub drafts: HashMap<String, (String, Value)>,
}
pub struct Shelf {
    pub snapshot: Value,
    pub shelf: Value,
    pub collected: Value,
    pub views: Vec<Value>,
    pub loose: Vec<Value>,
    pub entries: Vec<Value>,
    pub chapters: Vec<Chapter>,
    pub saved_changes: Vec<Value>,
}
pub struct Chapter {
    pub id: String,
    pub title: String,
    pub sources: Vec<Value>,
    pub material: Value,
    pub paragraphs: Vec<Value>,
    pub fingerprint: String,
    pub meta: Value,
}
fn source(m: &Value, id: &str, part: &str, content: &str) -> Value {
    let item = &m["item"];
    let mut v = json!({"id":anchor(json!(["source",item["id"],part])),"chapterId":id,"origin":item["origin"],"title":item["title"]});
    if !m["contributor"].is_null() {
        v["contributor"] = m["contributor"].clone()
    }
    v["updatedAt"] = item["updatedAt"].clone();
    v["content"] = json!(content);
    v
}
fn chapter(
    m: &Value,
    id: String,
    title: &str,
    sources: Vec<Value>,
    body: &str,
    meta: Value,
) -> Chapter {
    let refs = sources
        .iter()
        .map(|s| string(&s["id"]).to_owned())
        .collect::<Vec<_>>();
    let paragraphs = blocks(body, &refs);
    with_paragraphs(m, id, title, sources, paragraphs, meta)
}
fn with_paragraphs(
    m: &Value,
    id: String,
    title: &str,
    sources: Vec<Value>,
    paragraphs: Vec<Value>,
    meta: Value,
) -> Chapter {
    let fingerprint = anchor(json!([
        "library-edition-1",
        id,
        title,
        m["item"]["scope"],
        m["botId"],
        m["item"]["assistants"],
        sources
            .iter()
            .map(|s| json!([s["id"], s["content"], s["origin"]]))
            .collect::<Vec<_>>(),
        paragraphs
    ]));
    Chapter {
        id,
        title: title.into(),
        sources,
        material: m.clone(),
        paragraphs,
        fingerprint,
        meta,
    }
}
fn chapters(m: &Value, heading: &str) -> Vec<Chapter> {
    let item = &m["item"];
    let content = string(&item["content"]);
    if let Some(w) = m.get("wiki") {
        let id = anchor(json!(["wiki-page", w["bookId"], m["documentId"]]));
        let refs = vec![source(m, &id, string(&w["pageSlug"]), content)];
        let mut meta = json!({"documentId":m["documentId"],"pageSlug":w["pageSlug"],"version":m["version"],"rawContent":content});
        if !string(&m["summary"]).is_empty() {
            meta["summary"] = m["summary"].clone()
        }
        if w["isIndex"] == true {
            meta["isIndex"] = json!(true)
        }
        return vec![chapter(m, id, heading, refs, content, meta)];
    }
    if item["origin"] == "nexagent" {
        let groups = decision_chapters(m);
        if !groups.is_empty() {
            return groups;
        }
    }
    if item["kind"] == "document" {
        return parts(string(&item["id"]),string(&item["title"]),content).into_iter().enumerate().map(|(i,(id,title,text))|{
            let refs=vec![source(m,&id,&id,&text)];
            let mut meta=json!({});
            if i==0{meta=json!({"documentId":m["documentId"],"version":m["version"],"rawContent":content});if !string(&m["summary"]).is_empty(){meta["summary"]=m["summary"].clone()}}
            chapter(m,id,&title,refs,&text,meta)
        }).collect();
    }
    let id = anchor(json!(["chapter", item["id"]]));
    let mut evidence = array(&m["evidence"]);
    if evidence.is_empty() {
        evidence = std::slice::from_ref(m)
    }
    let refs = evidence
        .iter()
        .map(|e| source(e, &id, "", string(&e["item"]["content"])))
        .collect();
    let length = content.lines().count();
    let prose = if m["profile"] == true {
        content
            .lines()
            .enumerate()
            .map(|(i, s)| {
                if i + 1 < length
                    && !s.ends_with(['.', '!', '?', '。', '！', '？', '；', ';', '：', ':'])
                {
                    format!("{s}。")
                } else {
                    s.to_owned()
                }
            })
            .collect()
    } else {
        content.to_owned()
    };
    vec![chapter(m, id, heading, refs, &prose, json!({}))]
}
pub fn boundary(m: &Value) -> String {
    let item = &m["item"];
    match string(&item["scope"]) {
        "restricted" => string(&item["id"]).into(),
        "bot" => format!("bot:{}", string(&m["botId"])),
        _ => "workspace".into(),
    }
}
fn extend(dest: &mut Value, src: &Value) {
    if let (Some(d), Some(s)) = (dest.as_object_mut(), src.as_object()) {
        d.extend(s.clone())
    }
}
pub fn number(v: &Value) -> i64 {
    v.as_i64().unwrap_or_default()
}
fn title_cmp(a: &Value, b: &Value) -> std::cmp::Ordering {
    let (x, y) = (string(&a["title"]), string(&b["title"]));
    (y == "关于我")
        .cmp(&(x == "关于我"))
        .then_with(|| ZH.compare(x, y))
        .then_with(|| EN.compare(string(&a["id"]), string(&b["id"])))
}
fn documents(books: &[Book]) -> Vec<Value> {
    let mut out = vec![];
    for b in books {
        for p in &b.pages {
            let generated = p.source["generatedBy"] == "nexagent-decisions";
            let manual = p.source["actor"] == "owner";
            let mut item = json!({"id":format!("document:{}",p.id),"kind":"document","title":p.title,"content":p.content,"updatedAt":p.updated_at,"scope":b.scope,"assistants":b.bot_name.iter().collect::<Vec<_>>(),"evidence":[],"origin":if generated{"nexagent"}else if manual{"manual"}else{"assistant"}});
            if generated && let Some((_, last)) = p.content.rsplit_once("\n- ") {
                item["preview"] = json!(last.trim())
            }
            let mut m = json!({"item":item,"botId":b.bot_id.as_deref().unwrap_or_default(),"createdAt":p.created_at,"version":p.version,"refs":[],"evidence":[],"documentId":p.id,"summary":p.summary,"projectDecision":generated||p.source["origin"]=="nexagent-decisions","matter":p.matter,"project":b.project_key});
            if generated {
                m["contributor"] = json!("NexAgent")
            } else if !manual {
                m["contributor"] = json!(p.writer.as_ref().or(b.bot_name.as_ref()))
            }
            if !b.legacy {
                m["wiki"] = json!({"bookId":b.id,"bookSlug":b.slug,"bookTitle":b.title,"pageSlug":p.slug,"pageOrder":p.page_order,"isIndex":b.is_index(p),"cover":b.cover});
            }
            out.push(m)
        }
    }
    out
}
struct Group {
    info: Value,
    chapters: Vec<Chapter>,
    boundary: String,
}
fn arrange(materials: &[Value]) -> (Vec<Group>, HashSet<String>) {
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([^。！？\n]{2,60}?)(?:\s+[·|｜/]\s+|：\s*|:\s*)(\S.*)$").unwrap()
    });
    let mut ordered = materials.iter().collect::<Vec<_>>();
    ordered.sort_by(|a, b| {
        number(&a["createdAt"])
            .cmp(&number(&b["createdAt"]))
            .then_with(|| EN.compare(string(&a["item"]["id"]), string(&b["item"]["id"])))
    });
    let mut groups: IndexMap<String, Group> = IndexMap::new();
    let mut pending = HashSet::new();
    let mut peers: HashMap<String, HashSet<String>> = HashMap::new();
    let mut projects: HashMap<String, Option<&Value>> = HashMap::new();
    let key = |m: &Value, t: &str| anchor(json!([boundary(m), normalize(t)]));
    for m in &ordered {
        let item = &m["item"];
        let title = string(&item["title"]);
        if item["origin"] == "nexagent" {
            projects
                .entry(key(m, title.trim_start_matches("NexAgent 决定 · ")))
                .and_modify(|v| *v = None)
                .or_insert(Some(m));
        }
        if item["kind"] == "topic"
            && let Some(c) = PREFIX.captures(title.trim())
        {
            peers
                .entry(key(m, &c[1]))
                .or_default()
                .insert(normalize(title));
        }
    }
    for m in ordered {
        let item = &m["item"];
        let w = &m["wiki"];
        let bound = boundary(m);
        let mut title = string(&item["title"]).to_owned();
        let mut heading = title.clone();
        let mut group = string(&item["id"]).to_owned();
        let editable = item["kind"] == "document" && item["origin"] != "nexagent";
        if !w.is_null() {
            title = string(&w["bookTitle"]).into()
        } else if item["kind"] == "document" {
            title = title.trim_start_matches("NexAgent 决定 · ").to_owned()
        } else if m["profile"] == true {
            group = "profile".into();
            heading = "概况".into()
        } else if item["kind"] == "topic" {
            let evidence = array(&m["evidence"]);
            if let Some(c) = PREFIX.captures(title.trim())
                && let k = key(m, &c[1])
                && (peers.get(&k).is_some_and(|s| s.len() > 1)
                    || projects.get(&k).is_some_and(Option::is_some))
            {
                heading = c[2].to_owned();
                if let Some(Some(project)) = projects.get(&k) {
                    group = string(&project["item"]["id"]).into();
                    title = string(&project["item"]["title"])
                        .trim_start_matches("NexAgent 决定 · ")
                        .into()
                } else {
                    group = k;
                    title = c[1].to_owned()
                }
            } else if item["scope"] == "workspace"
                && !evidence.is_empty()
                && evidence.iter().all(|e| e["aboutUser"] == true)
            {
                group = "profile".into();
                title = "关于我".into()
            } else if evidence.len() > 1
                || string(&item["content"]).contains('\n')
                || units(string(&item["content"])) >= 80
                || item["scope"] == "restricted"
            {
                heading = "概述".into()
            } else {
                pending.insert(group);
                continue;
            }
        } else {
            pending.insert(group);
            continue;
        }
        let id = w["bookId"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| anchor(json!(["book", bound, group])));
        let g=groups.entry(id.clone()).or_insert_with(||{
            let mut info=json!({"id":id,"title":title,"cover":w["cover"].as_str().filter(|s|cover_valid(s)).unwrap_or_else(||cover(&title,&id)),"scope":item["scope"]});
            if !w.is_null(){info["bookSlug"]=w["bookSlug"].clone();info["wikiBook"]=json!(true)}
            Group{info,chapters:vec![],boundary:bound}
        });
        if editable || !w.is_null() {
            g.info["editable"] = json!(true)
        }
        g.chapters.extend(chapters(m, &heading))
    }
    let mut groups = groups.into_values().collect::<Vec<_>>();
    for g in &mut groups {
        g.chapters.sort_by_key(|c| {
            (
                c.meta["isIndex"] != true,
                number(&c.material["wiki"]["pageOrder"]),
                c.material["profile"] != true,
                number(&c.material["createdAt"]),
            )
        });
    }
    groups.sort_by(|a, b| title_cmp(&a.info, &b.info));
    (groups, pending)
}
impl Inventory {
    pub fn render(&self, policy: &dyn Policy) -> Shelf {
        let mut materials = self.source.materials.clone();
        let mut docs = documents(&self.books);
        if let Some(bot) = &self.source.compose_bot {
            for m in &mut docs {
                if m["item"]["origin"] == "nexagent" && m["item"]["scope"] == "workspace" {
                    m["composeBot"] = json!(bot)
                }
            }
        }
        materials.extend(docs);
        materials.sort_by(|a, b| {
            number(&b["item"]["updatedAt"])
                .cmp(&number(&a["item"]["updatedAt"]))
                .then_with(|| EN.compare(string(&a["item"]["id"]), string(&b["item"]["id"])))
        });
        let (groups, pending) = arrange(&materials);
        let mut items = vec![];
        let mut loose = vec![];
        let mut collected = vec![];
        for m in &materials {
            let mut item = m["item"].clone();
            if pending.contains(string(&item["id"])) {
                item["pending"] = json!(true);
                loose.push(m.clone())
            }
            if matches!(string(&item["kind"]), "topic" | "fact" | "experience")
                || !m["matter"].is_null()
            {
                collected.push(json!({"id":item["id"],"title":if item["scope"]=="restricted"{json!("受限内容")}else{item["title"].clone()},"source":if item["kind"]=="document"{json!("编程会话")}else{m["contributor"].clone()},"updatedAt":item["updatedAt"]}))
            }
            items.push(item)
        }
        let enabled = self.source.enabled;
        let mut result = Shelf {
            snapshot: json!({"enabled":enabled,"items":items,"canDeleteMemory":true}),
            collected: json!({"total":collected.len(),"items":collected.iter().take(3).collect::<Vec<_>>()}),
            loose,
            views: vec![],
            shelf: Value::Null,
            entries: super::feed::entries(self, &materials),
            chapters: vec![],
            saved_changes: vec![],
        };
        let mut summaries = vec![];
        for g in &groups {
            let mut book = g.info.clone();
            let id = string(&g.info["id"]);
            let mut sources = IndexMap::new();
            let mut docs = HashSet::new();
            let mut mem = HashSet::new();
            let mut chapters = vec![];
            let mut short = vec![];
            let mut opened = -1;
            let wiki = self.books.iter().find(|b| b.id == id && !b.legacy);
            let graph = wiki.map(Book::graph).unwrap_or_default();
            let document = wiki.is_none_or(|b| b.project_key.is_none())
                && g.chapters.iter().all(|c| {
                    c.material["item"]["kind"] == "document"
                        && c.material["projectDecision"] != true
                });
            for c in &g.chapters {
                let m = &c.material;
                let item = &m["item"];
                let mut names = vec![];
                for s in &c.sources {
                    let key = string(&s["id"]);
                    sources.entry(key).or_insert(s);
                    if let Some(name) = s["contributor"].as_str()
                        && !names.contains(&name)
                    {
                        names.push(name)
                    }
                    if item["kind"] == "document" {
                        docs.insert(string(&item["id"]));
                    } else {
                        mem.insert(key);
                    }
                }
                let read = self.readings.get(&c.id).unwrap_or(&Value::Null);
                let rev = revision(&c.id, string(&item["scope"]), &c.paragraphs);
                let unread = self.initialized && read["seen_revision"] != rev;
                let mut brief = json!({"id":c.id,"title":c.title,"updatedAt":item["updatedAt"],"revision":rev,"saved":read["saved"]==true,"unread":unread,"contributors":names});
                for k in ["documentId", "pageSlug", "version", "summary", "isIndex"] {
                    if let Some(v) = c.meta.get(k) {
                        brief[k] = v.clone()
                    }
                }
                short.push(brief.clone());
                let mut ch = brief;
                extend(&mut ch, &c.meta);
                let edition = self
                    .drafts
                    .get(&c.id)
                    .filter(|(f, _)| self.compose && f == &c.fingerprint)
                    .and_then(|(_, v)| super::work::edition(c, v, policy));
                let rendered = identify(&c.id, edition.unwrap_or_else(|| c.paragraphs.clone()));
                let previous = array(&read["seen_blocks"]);
                let mut changed: Vec<_> = rendered
                    .iter()
                    .filter(|b| unread && b["kind"] != "heading" && !previous.contains(&b["id"]))
                    .map(|b| &b["id"])
                    .collect();
                if unread
                    && changed.is_empty()
                    && let Some(b) = rendered.first()
                {
                    changed.push(&b["id"])
                }
                ch["changedBlockIds"] = json!(changed);
                if enabled
                    && unread
                    && read["saved"] == true
                    && read["seen_revision"].is_string()
                    && item["scope"] == "workspace"
                    && m["projectDecision"] != true
                {
                    result.saved_changes.push(json!({"id":c.id,"revision":rev,"title":format!("{} · {}",string(&book["title"]),c.title),"updatedAt":item["updatedAt"]}))
                }
                if read["position_block"].is_string() && number(&read["opened_at"]) > opened {
                    opened = number(&read["opened_at"]);
                    let found = rendered.iter().find(|b| b["id"] == read["position_block"]);
                    book["position"] = json!({"chapterId":c.id,"blockId":found.or(rendered.first()).map_or("",|b|string(&b["id"])),"offset":if found.is_some(){read["position_offset"].clone()}else{json!(0)}})
                }
                if let Some(wiki) = wiki {
                    for (name, back) in [("outLinks", false), ("backLinks", true)] {
                        let mut links = vec![];
                        for e in &graph.links {
                            let (from, to) = if back { (e.to, e.from) } else { (e.from, e.to) };
                            if wiki.pages[from].id != m["documentId"] {
                                continue;
                            }
                            let p = &wiki.pages[to];
                            links.push(json!({"bookId":id,"bookSlug":wiki.slug,"chapterId":anchor(json!(["wiki-page",id,p.id])),"pageSlug":p.slug,"title":p.title,"linkText":if e.label.is_empty(){&p.title}else{&e.label}}))
                        }
                        if !links.is_empty() {
                            ch[name] = json!(links)
                        }
                    }
                }
                ch["blocks"] = json!(rendered);
                chapters.push(ch)
            }
            let block_ids = chapters
                .iter()
                .map(|c| {
                    array(&c["blocks"])
                        .iter()
                        .map(|b| json!([b["id"], b["sourceIds"]]))
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            let rev = anchor(json!([
                id,
                book["title"],
                g.chapters
                    .iter()
                    .map(|c| &c.fingerprint)
                    .collect::<Vec<_>>(),
                block_ids,
                sources.values().collect::<Vec<_>>()
            ]));
            let updated = chapters
                .iter()
                .map(|c| number(&c["updatedAt"]))
                .max()
                .unwrap_or_default();
            let mut summary = json!({"id":id,"title":book["title"],"cover":book["cover"],"scope":book["scope"],"revision":rev,"updatedAt":updated});
            if let Some(p) = book.get("position") {
                summary["position"] = p.clone()
            }
            summary["chapters"] = json!(short);
            for k in ["bookSlug", "wikiBook", "editable"] {
                if let Some(v) = book.get(k) {
                    summary[k] = v.clone()
                }
            }
            summary["kind"] = json!(if document { "document" } else { "memory" });
            if document && chapters.len() == 1 {
                let first = array(&chapters[0]["blocks"])
                    .iter()
                    .filter(|b| b["kind"] != "heading")
                    .map(block_text)
                    .collect::<Vec<_>>()
                    .join(" ");
                if !first.is_empty() {
                    summary["preview"] = json!(clip(
                        &plain(&first, &[])
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" "),
                        120
                    ))
                }
            }
            summaries.push(summary);
            let content = chapters
                .iter()
                .flat_map(|c| array(&c["blocks"]))
                .map(block_text)
                .collect::<Vec<_>>()
                .join("\n");
            let related = groups
                .iter()
                .filter(|other| {
                    g.info["scope"] != "restricted"
                        && other.info["id"] != id
                        && other.boundary == g.boundary
                        && units(string(&other.info["title"])) >= 2
                        && content.contains(&format!("《{}》", string(&other.info["title"])))
                })
                .take(5)
                .map(|o| {
                    let target = o
                        .chapters
                        .iter()
                        .find(|c| {
                            content.contains(&format!("{}》{}", string(&o.info["title"]), c.title))
                        })
                        .unwrap_or(&o.chapters[0]);
                    json!({"bookId":o.info["id"],"chapterId":target.id,"title":o.info["title"]})
                })
                .collect::<Vec<_>>();
            let mut citations = indexmap::IndexSet::new();
            for c in &chapters {
                for b in array(&c["blocks"]) {
                    for sid in array(&b["sourceIds"]) {
                        citations.insert(string(sid));
                    }
                }
            }
            citations.extend(sources.keys().copied());
            let mut cited = vec![];
            for &key in &citations {
                if let Some(s) = sources.get(key) {
                    let mut src = (*s).clone();
                    if book["scope"] != "restricted"
                        && src["origin"] == "user"
                        && let Some(v) = g
                            .chapters
                            .iter()
                            .flat_map(|c| {
                                std::iter::once(&c.material).chain(array(&c.material["evidence"]))
                            })
                            .find(|m| anchor(json!(["source", m["item"]["id"], ""])) == key)
                        && v["quote"].is_string()
                    {
                        src["quote"] = v["quote"].clone()
                    }
                    cited.push(src)
                }
            }
            extend(
                &mut book,
                &json!({"revision":rev,"updatedAt":updated,"chapters":chapters,"memoryCount":mem.len(),"documentCount":docs.len(),"sourceIds":citations.iter().collect::<Vec<_>>(),"related":related}),
            );
            result.views.push(json!({"book":book,"sources":cited}));
        }
        let revision = anchor(json!([
            enabled,
            self.compose,
            summaries,
            result
                .loose
                .iter()
                .map(|m| json!([m["item"]["id"], m["version"], m["item"]["updatedAt"]]))
                .collect::<Vec<_>>()
        ]));
        result.shelf = json!({"enabled":enabled,"remindersAvailable":true,"composeEnabled":self.compose,"books":summaries,"pendingCount":pending.len(),"revision":revision});
        if !self.initialized && !groups.is_empty() {
            result.shelf["needsBaseline"] = json!(true)
        }
        result.chapters = groups.into_iter().flat_map(|g| g.chapters).collect();
        result
    }
}
impl Shelf {
    pub fn book(&self, key: &Value) -> Result<&Value> {
        self.views
            .iter()
            .find(|v| v["book"]["id"] == *key)
            .ok_or_else(|| error(404, "这本书已不在书架上"))
    }
    pub fn sources(&self, body: &Value) -> Result<Value> {
        let v = self.book(&body["bookId"])?;
        if v["book"]["revision"] != body["revision"] {
            return Err(stale());
        }
        Ok(json!({"sources":v["sources"]}))
    }
    pub fn reading<'a>(&'a self, body: &Value) -> Result<&'a Value> {
        let v = self.book(&body["bookId"])?;
        let c = array(&v["book"]["chapters"])
            .iter()
            .find(|c| c["id"] == body["chapterId"] && c["revision"] == body["revision"])
            .ok_or_else(stale)?;
        if body.get("saved").is_some_and(|v| !v.is_boolean())
            || body.get("seen").is_some_and(|v| v != true)
            || ["position", "saved", "seen"]
                .iter()
                .all(|k| body.get(k).is_none())
        {
            return Err(error(400, "阅读状态无效"));
        }
        if let Some(p) = body.get("position") {
            if !p["blockId"].is_string()
                || !p["offset"]
                    .as_f64()
                    .is_some_and(|n| (0.0..=1.0).contains(&n))
            {
                return Err(error(400, "阅读位置无效"));
            }
            if !array(&c["blocks"]).iter().any(|b| b["id"] == p["blockId"]) {
                return Err(stale());
            }
        }
        Ok(c)
    }
}

fn decision_chapters(m: &Value) -> Vec<Chapter> {
    static LINE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^- ([0-9]{4}-[0-9]{2}-[0-9]{2}) · (.+)$").unwrap());
    static TAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new("（[^（）]+）$").unwrap());
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([^。！？\n]{2,16}?)(?:\s+[·|｜/]\s+|：\s*|:\s*)\S").unwrap()
    });
    let mut groups: IndexMap<String, IndexMap<String, String>> = IndexMap::new();
    let item = &m["item"];
    for raw in string(&item["content"]).lines() {
        let Some(c) = LINE.captures(raw.trim()) else {
            continue;
        };
        let trimmed = TAIL.replace(&c[2], "");
        let text = if trimmed.trim().is_empty() {
            &c[2]
        } else {
            trimmed.trim()
        };
        let has = |words: &str| words.split('|').any(|w| text.contains(w));
        let section = if ["这次", "本次", "这轮", "此次", "临时", "仅今天"]
            .iter()
            .any(|p| text.starts_with(p))
        {
            "当次安排".into()
        } else if let Some(p) = PREFIX.captures(text) {
            p[1].to_owned()
        } else if has("提交|推送|构建|打包|发布|发版|部署")
            && has("检查|验证|测试|分支|版本|平台|打包|构建|发布|部署")
        {
            "提交与发布".into()
        } else if has("界面|页面|布局|按钮|侧栏|书架|导航|标题|交互|阅读|UI")
            && has("显示|隐藏|展示|点击|切换|滚动|打开|收起|样式|入口|布局|模式")
        {
            "界面与交互".into()
        } else if has("权限|访问|授权|凭据|隐私") && has("允许|禁止|可见|只能|不可|需要|隔离")
        {
            "权限与范围".into()
        } else {
            "项目约定".into()
        };
        let text = if section == "当次安排" {
            format!("{}：{text}", &c[1])
        } else {
            text.into()
        };
        groups
            .entry(section)
            .or_default()
            .insert(text, raw.chars().skip(2).collect());
    }
    groups.into_iter().map(|(name,entries)|{
        let id=anchor(json!([item["id"],normalize(&name)]));
        let sources=entries.iter().map(|(text,line)|source(m,&id,text,line)).collect::<Vec<_>>();
        let sentences=entries.keys().collect::<Vec<_>>();
        let paragraphs=sentences.chunks(3).zip(sources.chunks(3)).map(|(lines,refs)|{
            let text=lines.iter().enumerate().map(|(i,s)|if i+1<lines.len()&&!s.ends_with(['.','!','?','。','！','？','；',';','：',':']){format!("{s}。")}else{s.to_string()}).collect::<String>();
            json!({"kind":"paragraph","text":text,"sourceIds":refs.iter().map(|v|&v["id"]).collect::<Vec<_>>()})
        }).collect();
        with_paragraphs(m,id,&name,sources,paragraphs,json!({}))
    }).collect()
}

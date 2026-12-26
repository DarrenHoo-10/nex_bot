use super::{content::*, shelf::Shelf, wiki::*, *};
use regex::Regex;
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};
static SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\s\p{P}]+").unwrap());
fn snippet(value: &str, needle: &str, words: &[&str]) -> String {
    let lower = value.to_lowercase();
    let index = lower
        .find(needle)
        .or_else(|| words.iter().find_map(|w| lower.find(w)))
        .unwrap_or(0);
    let pos = units(&lower[..index]).saturating_sub(24);
    let start = clip(value, pos).len();
    let result = clip(&value[start..], 180);
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        result,
        if start + result.len() < value.len() {
            "…"
        } else {
            ""
        }
    )
}
impl Shelf {
    pub fn search(&self, query: &str, semantic: &[String]) -> Vec<Value> {
        let needle = query.to_lowercase();
        let words = SPLIT
            .split(&needle)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        let rank = |fields: &[String]| {
            let has = |s: &str| fields.iter().any(|f| f.to_lowercase().contains(s));
            if has(&needle) {
                0
            } else if !words.is_empty() && words.iter().all(|w| has(w)) {
                1
            } else {
                2
            }
        };
        let mut hits = [vec![], vec![]];
        let mut extras = HashMap::new();
        let mut matched = HashSet::new();
        let mut seen = HashSet::new();
        let chapters = self
            .chapters
            .iter()
            .map(|c| (&*c.id, c))
            .collect::<HashMap<_, _>>();
        let mut tag = |m: &Value, target: &mut Value| {
            let item = &m["item"];
            if let Some(e) = self.entries.iter().find(|e| {
                e["id"] == item["id"]
                    || e["material"] == item["id"] && rank(&[string(&e["body"]).into()]) < 2
            }) {
                target["memoryId"] = e["id"].clone();
                seen.insert(string(&e["id"]));
                true
            } else {
                item["kind"] == "document" && m["project"].is_null() && m["projectDecision"] != true
            }
        };
        for view in &self.views {
            let b = &view["book"];
            let pages = array(&b["chapters"]);
            for c in pages {
                let Some(input) = chapters.get(string(&c["id"])) else {
                    continue;
                };
                let m = &input.material;
                if c["isIndex"] == true && m["project"].is_string() {
                    continue;
                }
                let mut hit = json!({"bookId":b["id"],"chapterId":c["id"],"title":format!("{} · {}",string(&b["title"]),string(&c["title"]))});
                let blocks = array(&c["blocks"]);
                let texts = blocks
                    .iter()
                    .map(|v| {
                        if matches!(string(&v["kind"]), "code" | "template") {
                            block_text(v)
                        } else {
                            plain(&block_text(v), pages)
                        }
                    })
                    .collect::<Vec<_>>();
                let mut fields = vec![string(&b["title"]).into(), string(&c["title"]).into()];
                fields.extend(texts.iter().cloned());
                let sources = input
                    .sources
                    .iter()
                    .map(|s| {
                        [
                            plain(string(&s["content"]), pages),
                            string(&s["title"]).into(),
                            string(&s["contributor"]).into(),
                        ]
                    })
                    .collect::<Vec<_>>();
                fields.extend(sources.iter().flatten().cloned());
                let r = rank(&fields);
                let doc = string(&m["documentId"]);
                let first = texts
                    .get(
                        blocks
                            .iter()
                            .position(|b| b["kind"] != "heading")
                            .unwrap_or(0),
                    )
                    .map_or(string(&c["title"]), String::as_str);
                if r == 2 {
                    if semantic.iter().any(|id| id == doc)
                        && !extras.contains_key(doc)
                        && tag(m, &mut hit)
                    {
                        hit["snippet"] = json!(snippet(first, &needle, &words));
                        extras.insert(doc, hit);
                    }
                    continue;
                }
                if !tag(m, &mut hit) {
                    continue;
                }
                matched.insert(doc);
                let has = |s: &String| {
                    if r == 0 {
                        s.to_lowercase().contains(&needle)
                    } else {
                        words.iter().any(|w| s.to_lowercase().contains(w))
                    }
                };
                let text = if let Some(i) = texts.iter().position(has) {
                    hit["blockId"] = blocks[i]["id"].clone();
                    &texts[i]
                } else if !has(&fields[0])
                    && !has(&fields[1])
                    && let Some(i) = sources.iter().position(|v| v.iter().any(has))
                {
                    hit["sourceId"] = input.sources[i]["id"].clone();
                    &sources[i][0]
                } else {
                    first
                };
                hit["snippet"] = json!(snippet(text, &needle, &words));
                hits[r].push(hit)
            }
        }
        for m in &self.loose {
            let fields = std::iter::once(m)
                .chain(array(&m["evidence"]))
                .flat_map(|v| {
                    [
                        plain(string(&v["item"]["content"]), &[]),
                        string(&v["item"]["title"]).into(),
                        string(&v["contributor"]).into(),
                    ]
                })
                .collect::<Vec<_>>();
            let r = rank(&fields);
            if r == 2 {
                continue;
            }
            let mut hit = json!({"itemId":m["item"]["id"],"title":m["item"]["title"],"snippet":snippet(&fields[0],&needle,&words)});
            if tag(m, &mut hit) {
                hits[r].push(hit)
            }
        }
        let mut found = hits.into_iter().flatten().collect::<Vec<_>>();
        for id in semantic {
            if !matched.contains(id.as_str())
                && let Some(v) = extras.remove(id.as_str())
            {
                found.push(v)
            }
        }
        let mut loose = vec![];
        for e in &self.entries {
            if e["loose"] != true || seen.contains(string(&e["id"])) {
                continue;
            }
            let body = plain(string(&e["body"]), &[]);
            let r = rank(&[format!("{}\n{body}", string(&e["title"]))]);
            if r < 2 {
                loose.push((r,json!({"memoryId":e["id"],"title":e["title"],"snippet":snippet(&body,&needle,&words)})))
            }
        }
        loose.sort_by_key(|p| p.0);
        found.extend(loose.into_iter().take(30).map(|p| p.1));
        found
    }
}
pub struct PageVector {
    pub id: String,
    pub model: String,
    pub dims: usize,
    pub digest: String,
    pub bytes: Vec<u8>,
}
pub fn document_digest(title: &str, content: &str) -> String {
    // JS slice(0, 3000) counts UTF-16 units, including a split surrogate.
    let s = String::from_utf16_lossy(
        &title
            .encode_utf16()
            .chain([10])
            .chain(content.encode_utf16())
            .take(3000)
            .collect::<Vec<_>>(),
    );
    crate::legacy_digest::hash(&s)
}
/// Keep the global first 50, then verify against live content, then take
/// 40 for fusion. Invalidated vectors must not be replaced by rank 51.
#[derive(Default)]
pub struct PageScan(Vec<(String, String, f64)>);
impl PageScan {
    pub fn batch(
        &mut self,
        ids: &[String],
        rows: Vec<PageVector>,
        vec: &Vector,
        retrieval: &dyn Retrieval,
    ) {
        for row in rows {
            if !ids.contains(&row.id)
                || row.model != vec.model
                || row.dims != vec.values.len()
                || row.bytes.len() != row.dims * 4
            {
                continue;
            }
            if let Some(score) = retrieval
                .similarity(vec, &row.bytes)
                .filter(|v| v.is_finite())
            {
                self.0.push((row.id, row.digest, score))
            }
        }
        self.0.sort_by(|a, b| b.2.total_cmp(&a.2));
        self.0.truncate(50)
    }
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|v| v.0.as_str())
    }
    pub fn verified(self, docs: &[&Page]) -> Vec<(String, f64)> {
        self.0
            .into_iter()
            .filter_map(|(id, digest, score)| {
                let p = docs.iter().find(|p| p.id == id)?;
                (document_digest(&p.title, &p.content) == digest).then_some((id, score))
            })
            .take(40)
            .collect()
    }
}
pub struct Hit {
    pub value: Value,
    pub score: f64,
    pub similarity: Option<f64>,
    pub rerank: String,
    pub hash: String,
}
pub fn candidates(
    books: &[Book],
    query: &str,
    retrieval: &dyn Retrieval,
    dense: &HashMap<(String, i64), f64>,
    lexical: &[String],
) -> Vec<Hit> {
    let docs = books
        .iter()
        .flat_map(|b| b.pages.iter().map(move |p| (b, p)))
        .collect::<Vec<_>>();
    let mut best = HashMap::<&str, f64>::new();
    for ((id, _), &score) in dense {
        if score.is_finite() {
            best.entry(id)
                .and_modify(|v| *v = v.max(score))
                .or_insert(score);
        }
    }
    let mut vectors = docs
        .iter()
        .enumerate()
        .filter_map(|(i, (_, p))| best.get(p.id.as_str()).map(|v| (i, *v)))
        .collect::<Vec<_>>();
    vectors.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut out = vec![];
    for (i, (b, p)) in docs.iter().enumerate() {
        let lex = lexical.iter().take(40).position(|k| *k == p.id);
        let vec = vectors.iter().take(40).position(|v| v.0 == i);
        if lex.is_none() && vec.is_none() {
            continue;
        }
        let score = [lex, vec]
            .into_iter()
            .flatten()
            .map(|r| 1.0 / (61 + r) as f64)
            .sum();
        let mut stages = vec![];
        if lex.is_some() {
            stages.push("bm25")
        }
        if vec.is_some() {
            stages.push("vector")
        }
        let chunks = chunks::chunks(&p.content);
        let fields = chunks
            .iter()
            .map(|c| (c.heading.as_str(), c.content.as_str()))
            .collect::<Vec<_>>();
        let best = retrieval
            .lexical(query, &fields, 2)
            .first()
            .copied()
            .or_else(|| {
                (0..chunks.len())
                    .filter_map(|k| {
                        dense
                            .get(&(p.id.clone(), k as i64))
                            .filter(|s| **s >= 0.6)
                            .map(|s| (k, s))
                    })
                    .max_by(|a, b| a.1.total_cmp(b.1))
                    .map(|t| t.0)
            })
            .and_then(|k| chunks.get(k));
        let excerpt = best.map_or_else(
            || snippet(&p.content, &query.to_lowercase(), &[]),
            |c| c.content.clone(),
        );
        let value = json!({"bookId":b.id,"bookSlug":b.slug,"bookTitle":b.title,"documentId":p.id,"pageSlug":p.slug,"pageTitle":p.title,"summary":p.summary,"snippet":excerpt,"version":p.version,"updatedAt":p.updated_at,"stages":stages});
        let rerank = best.map_or_else(
            || format!("{}\n{}", p.title, p.content),
            |c| {
                if c.heading.is_empty() {
                    format!("{}\n{}", p.title, c.content)
                } else {
                    format!("{}\n{}\n{}", p.title, c.heading, c.content)
                }
            },
        );
        out.push(Hit {
            value,
            score,
            similarity: vec.map(|v| vectors[v].1),
            rerank: prompts::clip_tokens(&rerank, 512).into(),
            hash: stamp(b, p),
        })
    }
    // JS Map insertion order breaks ties in lexical, then vector, rank order.
    out.sort_by_key(|h| {
        lexical
            .iter()
            .position(|id| h.value["documentId"] == *id)
            .unwrap_or_else(|| {
                40 + vectors
                    .iter()
                    .position(|v| h.value["documentId"] == docs[v.0].1.id)
                    .unwrap_or(40)
            })
    });
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out.truncate(20);
    out
}
pub fn stamp(b: &Book, p: &Page) -> String {
    anchor(json!([
        b.id,
        b.version,
        b.scope,
        b.bot_id,
        b.title,
        p.id,
        p.version,
        p.access_level,
        p.content,
        p.summary,
        p.title
    ]))
}
pub fn finish(
    mut hits: Vec<Hit>,
    scores: Option<Vec<f64>>,
    vector: bool,
    limit: usize,
    degraded: Vec<&str>,
) -> Value {
    let scores = scores.filter(|v| v.len() == hits.len() && v.iter().all(|s| s.is_finite()));
    if let Some(scores) = &scores {
        for (hit, s) in hits.iter_mut().zip(scores) {
            hit.score = *s;
            hit.value["stages"]
                .as_array_mut()
                .unwrap()
                .push(json!("rerank"))
        }
        hits.retain(|h| h.score >= 0.3);
        hits.sort_by(|a, b| b.score.total_cmp(&a.score))
    } else {
        hits.retain(|h| {
            array(&h.value["stages"]).contains(&json!("bm25"))
                || h.similarity.is_some_and(|s| s >= 0.6)
        })
    }
    let hits = hits
        .into_iter()
        .take(limit.clamp(1, 30))
        .map(|mut h| {
            h.value["score"] = json!((h.score * 10000.0).round() / 10000.0);
            h.value
        })
        .collect::<Vec<_>>();
    json!({"hits":hits,"vector":vector,"reranked":scores.is_some(),"degraded":degraded})
}

use super::{
    content::*,
    shelf::{Inventory, Shelf, number},
    wiki::*,
    *,
};
use crate::legacy_digest::hash;
use indexmap::IndexMap;
use regex::Regex;
use serde_json::json;
use std::{collections::HashSet, sync::LazyLock};

pub fn project(key: &str) -> &str {
    match key {
        "me" => "@me",
        "" => "日常",
        x => x,
    }
}
fn clean(s: &str) -> String {
    plain(s, &[])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn shortened(s: &str, n: usize) -> String {
    if units(s) > n {
        format!("{}…", clip(s, n - 1))
    } else {
        s.to_owned()
    }
}
pub fn headline(s: &str) -> String {
    if units(s) <= 40 {
        return s.into();
    }
    let head = clip(s, 40);
    if let Some(i) = head.rfind(['，', '。', '；', '！', '？', ',', ';', '!', '?'])
        && units(&head[..i]) >= 6
    {
        return head[..i].into();
    }
    shortened(s, 40)
}
pub fn entries(inv: &Inventory, materials: &[Value]) -> Vec<Value> {
    let mut out = vec![];
    let mut absorbed = HashSet::new();
    for m in materials {
        let item = &m["item"];
        let id = string(&item["id"]);
        let title = clean(string(&item["title"]).trim_start_matches("NexAgent 决定 · "));
        let matter = &m["matter"];
        let content = string(&item["content"]);
        if m["profile"] == true {
            for line in content.lines() {
                let key = format!("core:{}#{}", string(&m["botId"]), &hash(line)[..24]);
                out.push(json!({"id":key,"project":"me","title":clean(line),"conclusion":"","open":"","updatedAt":item["updatedAt"],"scope":item["scope"],"assistants":item["assistants"],"can":["fix","delete"],"body":line,"chapter":key,"loose":true,"material":id}));
            }
            continue;
        }
        if item["kind"] == "document" && m["projectDecision"] != true && matter.is_null() {
            continue;
        }
        let evidence = array(&m["evidence"]);
        let mine = m["aboutUser"] == true
            || !evidence.is_empty() && evidence.iter().all(|e| e["aboutUser"] == true);
        let topic = title.split_once(" · ").map(|p| p.0).unwrap_or(&title);
        let named = inv
            .books
            .iter()
            .find(|b| {
                b.project_key.is_some()
                    && normalize(b.title.trim_start_matches("事项 · ")) == normalize(topic)
            })
            .and_then(|b| b.project_key.as_deref())
            .unwrap_or_default();
        let key = if mine {
            "me"
        } else {
            project(matter["project_key"].as_str().unwrap_or(named))
        };
        let first = shortened(
            &clean(
                item["preview"]
                    .as_str()
                    .unwrap_or(content)
                    .lines()
                    .find(|l| !l.is_empty() && !l.starts_with('#'))
                    .unwrap_or(content),
            ),
            120,
        );
        let conclusion = if matter.is_null() {
            first
        } else {
            clean(string(&m["summary"]))
        };
        let chapter = if matter.is_null() {
            anchor(json!(["chapter", id]))
        } else {
            anchor(json!(["wiki-page", m["wiki"]["bookId"], m["documentId"]]))
        };
        let can = if !matter.is_null() {
            json!(["fix", "move", "delete"])
        } else if m["projectDecision"] == true || m["special"] == true {
            json!([])
        } else if item["kind"] == "topic" {
            json!(["delete"])
        } else {
            json!(["fix", "delete"])
        };
        absorbed.extend(array(&matter["absorbed"]).iter().map(string));
        let mut origins = m["origins"].clone();
        if origins.is_null() {
            origins = json!([]);
            if m["contributor"].is_string() && m["documentId"].is_null() {
                let refs = if evidence.is_empty() {
                    std::slice::from_ref(m)
                } else {
                    evidence
                };
                origins=json!(refs.iter().take(8).map(|e|json!({"title":shortened(&clean(e["quote"].as_str().unwrap_or(string(&e["contributor"]))),80),"at":e["item"]["updatedAt"]})).collect::<Vec<_>>())
            }
        }
        out.push(json!({"id":id,"project":key,"title":title,"conclusion":if normalize(&conclusion)==normalize(&title){""}else{&conclusion},"open":clean(string(&matter["open"])),"updatedAt":matter["concluded_at"].as_i64().unwrap_or(number(&item["updatedAt"])),"scope":item["scope"],"assistants":item["assistants"],"can":can,"body":content,"chapter":chapter,"documentId":m["documentId"],"matter":!matter.is_null(),"origins":origins}));
    }
    for n in &inv.source.notes {
        if n["scope"] == "bot" || absorbed.contains(string(&n["id"])) {
            continue;
        }
        let id = format!("note:{}", string(&n["id"]));
        let first = shortened(
            &clean(string(&n["content"]).lines().next().unwrap_or_default()),
            120,
        );
        let mut title = clean(string(&n["title"]));
        if title.is_empty() {
            title = headline(&first)
        }
        out.push(json!({"id":id,"project":project(string(&n["project_key"])),"title":title,"conclusion":if title==first{""}else{&first},"open":"","updatedAt":n["updated_at"],"scope":if n["sensitivity"]=="restricted"{"restricted"}else{"workspace"},"assistants":[],"can":["fix","move","delete"],"body":n["content"],"chapter":id,"loose":true,"origins":array(&n["origins"])}))
    }
    for e in &mut out {
        e["saved"] = json!(
            inv.readings
                .get(string(&e["chapter"]))
                .is_some_and(|r| r["saved"] == true)
        )
    }
    out.sort_by(|a, b| {
        number(&b["updatedAt"])
            .cmp(&number(&a["updatedAt"]))
            .then_with(|| string(&a["id"]).cmp(string(&b["id"])))
    });
    out
}
fn wire(e: &Value) -> Value {
    let mut v = json!({});
    for k in [
        "id",
        "project",
        "title",
        "conclusion",
        "open",
        "updatedAt",
        "saved",
        "scope",
        "assistants",
        "can",
    ] {
        v[k] = e[k].clone()
    }
    v
}
impl Shelf {
    pub fn feed(&self, inv: &Inventory) -> Value {
        let items = self.entries.iter().map(wire).collect::<Vec<_>>();
        let mut counts = IndexMap::new();
        counts.insert("me", 0);
        for i in &items {
            *counts.entry(string(&i["project"])).or_insert(0) += 1
        }
        let mut projects = counts
            .into_iter()
            .map(|(key, count)| {
                let internal = if key == "@me" { "me" } else { key };
                let book = inv
                    .books
                    .iter()
                    .find(|b| b.project_key.as_deref() == Some(internal));
                let name = book.map_or(internal, |b| b.title.trim_start_matches("事项 · "));
                let (kind, name, cover) = match key {
                    "me" => ("me", "关于我", "me"),
                    "日常" => ("daily", "日常", "notes"),
                    _ => (
                        "project",
                        name,
                        book.and_then(|b| b.cover.as_deref())
                            .unwrap_or_else(|| cover(name, &hash(internal))),
                    ),
                };
                let mut p = json!({"key":key,"kind":kind,"name":name,"cover":cover,"count":count});
                if let Some(merged) = inv.merged.get(internal) {
                    p["merged"] = json!(merged)
                }
                p
            })
            .collect::<Vec<_>>();
        projects.sort_by_key(|p| p["kind"] == "daily");
        let enabled = inv.source.enabled;
        json!({"enabled":enabled,"revision":anchor(json!([enabled,projects,items])),"projects":projects,"items":items})
    }
    pub fn entry(&self, id: &Value) -> Result<&Value> {
        self.entries
            .iter()
            .find(|e| e["id"] == *id)
            .ok_or_else(|| error(404, "记忆不存在或已删除"))
    }
    pub fn detail(&self, id: &Value) -> Result<Value> {
        static TAIL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"\s*[（(]\s*(?:性质[：:]\s*)?(用户定|用户同意|查明|实现|推测|建议，用户未定|记录)?[，,、·\s]*(?:(\d\d)-(\d\d))?\s*[）)]\s*$").unwrap()
        });
        let e = self.entry(id)?;
        let mut v = wire(e);
        let body = string(&e["body"]);
        let mut sections = vec![];
        let mut editable = vec![];
        let mut structured = e["matter"] == true;
        if structured {
            for raw in body.lines().map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(title) = raw.trim_start_matches('#').strip_prefix(' ')
                    && raw.starts_with('#')
                {
                    sections.push(json!({"title":clean(title),"lines":[]}));
                    editable.push(format!("## {title}"));
                    continue;
                }
                let Some(line) = raw.strip_prefix("- ").or_else(|| raw.strip_prefix("* ")) else {
                    structured = false;
                    break;
                };
                let text = TAIL.replace(line, "").into_owned();
                let mut mine = false;
                let mut label = String::new();
                if let Some(c) = TAIL.captures(line) {
                    let tag = c.get(1).map_or("", |v| v.as_str());
                    mine = matches!(tag, "用户定" | "用户同意");
                    label = match tag {
                        "用户定" => "你定的",
                        "用户同意" => "你同意的",
                        "记录" => "",
                        "建议，用户未定" => "建议",
                        other => other,
                    }
                    .into();
                    if !mine && let (Some(m), Some(d)) = (c.get(2), c.get(3)) {
                        label = format!(
                            "{} {}/{}",
                            label,
                            m.as_str().trim_start_matches('0'),
                            d.as_str().trim_start_matches('0')
                        )
                        .trim()
                        .into()
                    }
                }
                if sections.is_empty() {
                    sections.push(json!({"title":"要点","lines":[]}))
                }
                sections.last_mut().unwrap()["lines"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"text":clean(&text),"label":label,"mine":mine}));
                editable.push(format!("- {text}"))
            }
        }
        sections.retain(|s| !array(&s["lines"]).is_empty());
        v["sections"] = json!([]);
        v["blocks"] = json!([]);
        v["origins"] = json!(array(&e["origins"]));
        let said = |s: &str| {
            [&e["title"], &e["conclusion"]]
                .iter()
                .any(|t| normalize(string(t)) == normalize(s))
        };
        if structured {
            let lines = sections
                .iter()
                .flat_map(|s| array(&s["lines"]))
                .collect::<Vec<_>>();
            if lines.len() == 1 && said(string(&lines[0]["text"])) {
                editable = vec![string(&lines[0]["text"]).into()]
            } else {
                v["sections"] = json!(sections)
            }
        } else if !said(&clean(body)) {
            v["blocks"] = json!(identify(string(&e["chapter"]), blocks(body, &[])))
        }
        if array(&e["can"]).contains(&json!("fix")) {
            v["editableText"] = json!(if structured && !editable.is_empty() {
                editable.join("\n")
            } else {
                body.into()
            })
        }
        if e["documentId"].is_string() {
            for view in &self.views {
                if let Some(ch) = array(&view["book"]["chapters"])
                    .iter()
                    .find(|c| c["documentId"] == e["documentId"])
                {
                    v["page"] = json!({"bookId":view["book"]["id"],"chapterId":ch["id"],"documentId":e["documentId"]});
                    break;
                }
            }
        }
        Ok(v)
    }
}

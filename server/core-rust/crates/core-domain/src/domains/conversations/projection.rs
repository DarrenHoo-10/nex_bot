//! Public task cards, derived from already sanitized local call records.
use super::*;
use std::{collections::HashSet, sync::LazyLock};

const REFERENCE_MAX_CARDS: usize = 8;
const REFERENCE_MAX_EXCERPT: usize = 140;
const REFERENCE_MAX_TITLE: usize = 48;

fn clip(v: &Value, max: usize) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| prefix(s, max))
}

fn clip_ellipsis(value: &str, max: usize) -> String {
    if value.encode_utf16().count() > max {
        format!("{}…", prefix(value, max.saturating_sub(1)).trim_end())
    } else {
        value.to_owned()
    }
}

fn words(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

fn non_empty(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}

fn id_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) if n.as_f64().is_some_and(|v| v != 0.0) => Some(n.to_string()),
        _ => None,
    }
}

fn positive_ms(value: &Value) -> Option<i64> {
    value.as_i64().filter(|&n| n > 0).or_else(|| {
        value
            .as_f64()
            .filter(|n| n.is_finite() && *n > 0.0)
            .map(|n| n as i64)
    })
}

fn parse_date_ms(value: &Value) -> Option<i64> {
    let raw = words(value).trim();
    let bytes = raw.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
    {
        return None;
    }
    let date = chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok()?;
    let ms = date.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis() - 8 * 3_600_000;
    (ms > 0).then_some(ms)
}

/// Card text: markdown markers dropped, whitespace folded to single spaces.
pub fn plain_text(value: &str) -> String {
    static HEADING: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?m)^\s{0,3}#{1,6}\s+").expect("constant"));
    static MARKERS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\*\*|__|`+").expect("constant"));
    static SPACE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\s+").expect("constant"));
    let stripped = HEADING.replace_all(value, "");
    let cleaned = MARKERS.replace_all(&stripped, "");
    SPACE.replace_all(&cleaned, " ").trim().to_owned()
}

/// The first sentence, for pieces with no title of their own.
fn opening(text: &str) -> &str {
    for (idx, ch) in text.char_indices() {
        if ch == '\n' {
            return text[..idx].trim();
        }
        if matches!(ch, '。' | '！' | '？' | '!' | '?' | '；' | ';') {
            return text[..idx + ch.len_utf8()].trim();
        }
    }
    text.trim()
}

fn host(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| h.strip_prefix("www.").unwrap_or(h).to_owned())
        })
        .unwrap_or_default()
}

fn memory_item(reference: &Value) -> Option<String> {
    reference
        .as_str()
        .and_then(|s| s.strip_prefix("personal:"))
        .map(|id| format!("memory:{id}"))
}

fn card(
    kind: &str,
    title: &Value,
    body: &Value,
    source: &str,
    target: Option<&str>,
    at: Option<i64>,
) -> Option<Value> {
    let raw = words(body);
    let text = plain_text(raw);
    if text.is_empty() {
        return None;
    }
    let clean_title = plain_text(words(title));
    let chosen_title = if !clean_title.is_empty() {
        clean_title.as_str()
    } else {
        let lead = opening(&text);
        if !lead.is_empty() { lead } else { &text }
    };
    let mut item = json!({
        "kind": kind,
        "title": clip_ellipsis(chosen_title, REFERENCE_MAX_TITLE),
        "excerpt": clip_ellipsis(&text, REFERENCE_MAX_EXCERPT),
        "chars": raw.encode_utf16().count(),
        "source": source,
    });
    if let Some(target) = target.filter(|s| !s.is_empty()) {
        item["target"] = json!(target);
    }
    if let Some(at) = at.filter(|&n| n > 0) {
        item["at"] = json!(at);
    }
    Some(item)
}

fn from_search_hit(hit: &Value) -> Option<(Option<String>, Value)> {
    let reference = words(&hit["ref"]);
    let source = words(&hit["source"]);
    let body = if !words(&hit["conclusion"]).is_empty() {
        &hit["conclusion"]
    } else {
        &hit["title"]
    };
    let at = positive_ms(&hit["updatedAt"]).or_else(|| parse_date_ms(&hit["date"]));
    if reference.starts_with("episode:") || source == "对话档案" {
        let dedup = reference
            .starts_with("episode:")
            .then(|| format!("episode|{reference}"));
        return card(
            "episode",
            &hit["title"],
            body,
            non_empty(source).unwrap_or("对话档案"),
            None,
            at,
        )
        .map(|item| (dedup, item));
    }
    if source == "笔记" {
        let dedup = reference
            .strip_prefix("memory:")
            .or_else(|| reference.strip_prefix("note:"))
            .filter(|s| !s.is_empty())
            .map(|id| format!("memory|note:{id}"));
        return card("memory", &hit["title"], body, "笔记", None, at).map(|item| (dedup, item));
    }
    if source.ends_with("的记忆") || source == "助手记忆" {
        let target = reference.starts_with("memory:").then_some(reference);
        return card("memory", &hit["title"], body, source, target, at).map(|item| (None, item));
    }
    let doc_target = reference
        .strip_prefix("memory:")
        .map(|id| format!("document:{id}"));
    card(
        "document",
        &hit["title"],
        body,
        non_empty(source).unwrap_or("知识库"),
        doc_target.as_deref(),
        at,
    )
    .map(|item| (None, item))
}

fn objects(value: &Value) -> impl Iterator<Item = &Value> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry.is_object())
}

fn references_from_call(call: &Value, since: i64) -> Vec<(Option<String>, Value)> {
    static WEB_HEADING: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?m)^\s{0,3}#{1,2}\s+(.+)$").expect("constant"));
    if call["status"] != "succeeded" {
        return Vec::new();
    }
    let result = &call["result"];
    if !result.is_object() {
        return Vec::new();
    }
    let args = &call["args"];
    let mut out = Vec::new();
    match call["tool_name"].as_str().unwrap_or_default() {
        "memory.search" | "memory.find" | "memory.source" => {
            for hit in objects(&result["hits"]) {
                if let Some(item) = from_search_hit(hit) {
                    out.push(item);
                }
            }
            if let Some(project) = result.get("project").filter(|v| v.is_object()) {
                for hit in objects(&project["items"]) {
                    if let Some(item) = from_search_hit(hit) {
                        out.push(item);
                    }
                }
            }
            if let Some(semantic) = result.get("semantic").filter(|v| v.is_object()) {
                for fact in objects(&semantic["facts"]) {
                    let target = memory_item(&fact["ref"]);
                    if let Some(item) = card(
                        "memory",
                        &Value::Null,
                        &fact["text"],
                        "长期记忆",
                        target.as_deref(),
                        positive_ms(&fact["updatedAt"]),
                    ) {
                        out.push((None, item));
                    }
                }
            }
            for doc in objects(&result["documents"]) {
                let doc_source = words(&doc["source"]);
                let item = if doc_source == "笔记" {
                    let dedup = id_string(&doc["id"]).map(|id| format!("memory|note:{id}"));
                    card("memory", &doc["title"], &doc["content"], "笔记", None, None)
                        .map(|item| (dedup, item))
                } else {
                    let target = id_string(&doc["id"]).map(|id| format!("document:{id}"));
                    card(
                        "document",
                        &doc["title"],
                        &doc["content"],
                        non_empty(doc_source).unwrap_or("知识库"),
                        target.as_deref(),
                        None,
                    )
                    .map(|item| (None, item))
                };
                if let Some(item) = item {
                    out.push(item);
                }
            }
            for episode in objects(&result["episodes"]) {
                if let Some(item) = card(
                    "episode",
                    &episode["title"],
                    &episode["content"],
                    "会话归档",
                    None,
                    positive_ms(&episode["endedAt"]),
                ) {
                    out.push((None, item));
                }
            }
            // What was said in this very turn is the question, not material.
            for message in objects(&result["messages"]) {
                let created_at = positive_ms(&message["created_at"]);
                if created_at.unwrap_or(0) >= since || words(&message["content"]) == "[已遗忘]" {
                    continue;
                }
                let title = if message["role"] == "user" {
                    json!("你说过")
                } else {
                    json!("之前的回复")
                };
                if let Some(item) = card(
                    "message",
                    &title,
                    &message["content"],
                    "聊天记录",
                    None,
                    created_at,
                ) {
                    out.push((None, item));
                }
            }
        }
        "memory.read" | "memory.open" => {
            let reference = non_empty(words(&result["ref"]))
                .or_else(|| non_empty(words(&args["ref"])))
                .unwrap_or("");
            let item_id = non_empty(words(&result["documentId"]))
                .or_else(|| non_empty(words(&result["id"])))
                .or_else(|| non_empty(words(&args["documentId"])))
                .or_else(|| {
                    let id = reference
                        .strip_prefix("memory:")
                        .or_else(|| reference.strip_prefix("personal:"))
                        .or_else(|| reference.strip_prefix("note:"))
                        .or_else(|| reference.strip_prefix("episode:"))
                        .unwrap_or(reference);
                    non_empty(id)
                });
            let source = words(&result["source"]);
            let kind = words(&result["kind"]);
            let has_document_marker = non_empty(words(&result["documentId"])).is_some()
                || non_empty(words(&args["documentId"])).is_some()
                || non_empty(words(&result["accessLevel"])).is_some()
                || non_empty(words(&result["access_level"])).is_some();
            let is_episode =
                reference.starts_with("episode:") || source == "对话档案" || kind == "episode";
            let is_note = source == "笔记"
                || kind == "note"
                || (source.is_empty()
                    && !has_document_marker
                    && !result["refs"].is_array()
                    && (result.get("projectKey").is_some()
                        || (non_empty(words(&result["scope"])).is_some() && !kind.is_empty())));
            let is_assistant_memory = source.ends_with("的记忆")
                || source == "助手记忆"
                || kind == "memory"
                || (source.is_empty() && !has_document_marker && result["refs"].is_array());
            let item = if is_episode {
                let at =
                    positive_ms(&result["endedAt"]).or_else(|| positive_ms(&result["updatedAt"]));
                let dedup = item_id.map(|id| format!("episode|episode:{id}"));
                card(
                    "episode",
                    &result["title"],
                    &result["content"],
                    non_empty(source).unwrap_or("对话档案"),
                    None,
                    at,
                )
                .map(|item| (dedup, item))
            } else if is_note {
                let dedup = item_id.map(|id| format!("memory|note:{id}"));
                card(
                    "memory",
                    &result["title"],
                    &result["content"],
                    "笔记",
                    None,
                    positive_ms(&result["updatedAt"]),
                )
                .map(|item| (dedup, item))
            } else if is_assistant_memory {
                let target = item_id.map(|id| format!("memory:{id}"));
                card(
                    "memory",
                    &result["title"],
                    &result["content"],
                    non_empty(source).unwrap_or("助手记忆"),
                    target.as_deref(),
                    positive_ms(&result["updatedAt"]),
                )
                .map(|item| (None, item))
            } else {
                let target = item_id.map(|id| format!("document:{id}"));
                card(
                    "document",
                    &result["title"],
                    &result["content"],
                    non_empty(source).unwrap_or("知识库"),
                    target.as_deref(),
                    None,
                )
                .map(|item| (None, item))
            };
            if let Some(item) = item {
                out.push(item);
            }
        }
        "attachment.read" => {
            let name = non_empty(words(&result["name"])).unwrap_or("附件");
            let target =
                non_empty(words(&args["attachmentId"])).map(|id| format!("attachment:{id}"));
            if let Some(item) = card(
                "attachment",
                &json!(name),
                &result["text"],
                name,
                target.as_deref(),
                None,
            ) {
                out.push((None, item));
            }
        }
        "web.fetch" => {
            if result["ok"] == false {
                return Vec::new();
            }
            let url = non_empty(words(&result["url"]))
                .or_else(|| non_empty(words(&args["url"])))
                .unwrap_or("");
            let site = host(url);
            let heading = WEB_HEADING
                .captures(words(&result["text"]))
                .and_then(|caps| caps.get(1))
                .map(|m| m.as_str().trim_end_matches('\r'));
            let title = heading.filter(|s| !s.is_empty()).unwrap_or(&site);
            let source = non_empty(&site).unwrap_or("网页");
            let target = (url.starts_with("http://") || url.starts_with("https://")).then_some(url);
            if let Some(item) = card("web", &json!(title), &result["text"], source, target, None) {
                out.push((None, item));
            }
        }
        _ => {}
    }
    out
}

/// Distinct pieces from the task's calls, first lookups first. Messages from `since` on (the turn
/// that started the task) are left out.
pub fn references(calls: &[Value], since: i64) -> Option<Value> {
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for call in calls {
        for (dedup_key, item) in references_from_call(call, since) {
            let kind = words(&item["kind"]);
            let key = dedup_key.unwrap_or_else(|| match non_empty(words(&item["target"])) {
                Some(target) => format!("{kind}|{target}"),
                None => format!(
                    "{kind}|{}|{}",
                    words(&item["title"]),
                    words(&item["excerpt"])
                ),
            });
            if seen.insert(key) {
                items.push(item);
            }
        }
    }
    if items.is_empty() {
        return None;
    }
    let total = items.len();
    items.truncate(REFERENCE_MAX_CARDS);
    Some(json!({ "items": items, "total": total }))
}
pub fn ask(call: &Value) -> Option<Value> {
    if call["status"] != "succeeded" {
        return None;
    }
    let args = &call["args"];
    let note = clip(&args["note"], 300);
    match call["tool_name"].as_str()? {
        "ask.choice" => {
            let options = args["fields"]
                .as_array()?
                .iter()
                .filter_map(|opt| {
                    let mut item = json!({"label":clip(&opt["label"],40)?});
                    if let Some(detail) = clip(&opt["detail"], 160) {
                        item["detail"] = json!(detail);
                    }
                    Some(item)
                })
                .take(4)
                .collect::<Vec<_>>();
            if options.len() < 2 {
                return None;
            }
            let mut card = json!({"id":call["id"],"kind":"choice","title":clip(&args["title"],120)?,"options":options});
            if let Some(note) = note {
                card["note"] = json!(note)
            }
            Some(card)
        }
        "ask.connect" => {
            let sources: Vec<_> = args["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| clip(v, 200))
                .take(4)
                .collect();
            Some(
                json!({"id":call["id"],"kind":"connect","tool":clip(&args["tool"],40)?,"note":note?,"sources":sources}),
            )
        }
        _ => None,
    }
}
fn computer(args: &Value) -> String {
    let op = args["operation"].as_str().unwrap_or_default();
    let label = match op {
        "tools" => "查询界面能力",
        "check_permissions" => "检查系统权限",
        "list_apps" => "列出应用",
        "list_windows" => "列出窗口",
        "launch_app" => "启动应用",
        "get_window_state" => "观察窗口",
        "get_desktop_state" => "观察桌面",
        "get_screen_size" => "读取屏幕尺寸",
        "get_cursor_position" => "读取鼠标位置",
        "zoom" => "放大观察区域",
        "verify_state" => "验证界面状态",
        "bring_to_front" => "恢复窗口",
        "set_window_frame" => "调整窗口位置",
        "click" => "点击",
        "double_click" => "双击",
        "right_click" => "右键点击",
        "move_cursor" => "移动鼠标",
        "type_text" => "输入文本",
        "set_value" => "设置控件值",
        "press_key" => "按键",
        "hotkey" => "快捷键",
        "scroll" => "滚动",
        "drag" => "拖拽",
        "invoke_menu" => "调用菜单",
        "clipboard_read" => "读取剪贴板",
        "clipboard_write" => "写入剪贴板",
        "run_steps" => "批量操作",
        other => other,
    };
    let p = &args["parameters"];
    let detail = match op {
        "launch_app" => ["name", "bundle_id", "aumid", "path"]
            .iter()
            .find_map(|k| p[k].as_str())
            .or_else(|| p["urls"][0].as_str())
            .map(String::from),
        "run_steps" => p["steps"]
            .as_array()
            .map(|list| format!("{} 步", list.len())),
        "type_text" | "set_value" => {
            return format!(
                "{label}「{}」",
                clip(&p[if op == "type_text" { "text" } else { "value" }], 28).unwrap_or_default()
            );
        }
        "press_key" => clip(&p["key"], 60),
        "hotkey" | "invoke_menu" => p[if op == "hotkey" { "keys" } else { "path" }]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(if op == "hotkey" { "+" } else { " > " })
            }),
        "get_window_state" if p["query"].is_string() => {
            clip(&p["query"], 60).map(|s| format!("· {s}"))
        }
        _ => clip(&p["element_token"], 60).or_else(|| {
            Some(format!(
                "({}, {})",
                p["x"].as_f64()?.round(),
                p["y"].as_f64()?.round()
            ))
        }),
    };
    prefix(
        &detail.map_or_else(|| label.into(), |d| format!("{label} {d}")),
        60,
    )
}
pub fn step(call: &Value) -> Value {
    let name = call["tool_name"].as_str().unwrap_or_default();
    let a = &call["args"];
    let first = |keys: &[&str], limit| keys.iter().find_map(|key| clip(&a[*key], limit));
    let summary = match name {
        "memory.write" if a["scope"] == "context" => Some("工作笔记".into()),
        "memory.write" | "memory.search" | "memory.reflect" => first(&["title", "query"], 80),
        "memory.core.update" => Some("核心记忆".into()),
        "memory.topic" => Some(prefix(
            &format!("主题{}", a["op"].as_str().unwrap_or_default()),
            40,
        )),
        "device.read" | "device.list" => Some(clip(&a["path"], 120).unwrap_or_else(|| ".".into())),
        "device.exec" => clip(&a["command"], 80),
        "device.computer" => Some(computer(a)),
        "agent.create" => clip(&a["name"], 80),
        _ if name.starts_with("routine.") => first(&["name", "routineId"], 80),
        _ if name.starts_with("skill.") => first(&["title", "skillId"], 120),
        _ => None,
    }
    .unwrap_or_else(|| call["target_id"].as_str().unwrap_or_default().into());
    let mut result = call["result"].clone();
    let screen = matches!(name, "device.phone" | "device.computer")
        && result["images"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|v| v["mimeType"].is_string() && v["data"].is_string())
        });
    if let Some(o) = result.as_object_mut() {
        o.remove("images");
        if o.get("command")
            .and_then(|c| c.get("sealedLinuxInstallation"))
            .is_some_and(Value::is_string)
        {
            o.insert("command".into(), json!("[一次性安装命令已隐藏]"));
        }
    }
    let preview = if call["status"] == "failed" {
        "操作未能完成，请稍后再试。".into()
    } else if result.is_null() || name == "device.phone" {
        String::new()
    } else {
        prefix(
            &serde_json::to_string_pretty(&result).unwrap_or_default(),
            1600,
        )
    };
    let mut view = json!({"id":call["id"],"tool_name":name,"status":call["status"],"summary":summary,"preview":preview,"created_at":call["created_at"]});
    if screen {
        view["screen"] = json!(true)
    }
    view
}

#[test]
fn never_render_images_or_errors_as_text() {
    let mut record = json!({"tool_name":"device.computer","status":"succeeded","args":{"operation":"click","parameters":{"x":3,"y":5}},"result":{"images":[{"mimeType":"image/png","data":"raw-screen"}]}});
    let view = step(&record);
    assert_eq!(view["summary"], "点击 (3, 5)");
    assert_eq!(view["screen"], true);
    assert!(!view.to_string().contains("raw-screen"));
    record["status"] = json!("failed");
    record["result"] = json!("private error");
    assert!(!step(&record).to_string().contains("private error"));
}

#[cfg(test)]
mod reference_tests {
    use super::*;

    fn call(tool_name: &str, result: Value, args: Value, status: &str) -> Value {
        json!({
            "tool_name": tool_name,
            "status": status,
            "result": result,
            "args": args,
        })
    }

    #[test]
    fn cards_memories_documents_archives_and_earlier_messages_from_search() {
        let refs = references(
            &[call(
                "memory.search",
                json!({
                    "semantic": { "facts": [{ "ref": "personal:m1", "text": "评审会定在周五下午。之后改到下周一。", "updatedAt": 5 }] },
                    "documents": [{ "id": "d1", "title": "## 评审清单", "content": "# 评审清单\n\n- **截图**\n- 交互说明" }],
                    "episodes": [{ "title": "上周的评审", "content": "讨论了深色模式。", "endedAt": 7 }],
                    "messages": [
                        { "role": "user", "content": "评审会别太晚", "created_at": 10 },
                        { "role": "user", "content": "上次评审会定了什么？", "created_at": 100 },
                        { "role": "user", "content": "[已遗忘]", "created_at": 5 }
                    ]
                }),
                json!({}),
                "succeeded",
            )],
            50,
        )
        .unwrap();
        assert_eq!(refs["total"], 4);
        let items = refs["items"].as_array().unwrap();
        let summary: Vec<_> = items
            .iter()
            .map(|i| {
                (
                    i["kind"].as_str(),
                    i["title"].as_str(),
                    i["source"].as_str(),
                    i.get("target").and_then(Value::as_str),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    Some("memory"),
                    Some("评审会定在周五下午。"),
                    Some("长期记忆"),
                    Some("memory:m1")
                ),
                (
                    Some("document"),
                    Some("评审清单"),
                    Some("知识库"),
                    Some("document:d1")
                ),
                (Some("episode"), Some("上周的评审"), Some("会话归档"), None),
                (Some("message"), Some("你说过"), Some("聊天记录"), None),
            ]
        );
        assert_eq!(items[1]["excerpt"], "评审清单 - 截图 - 交互说明");
        assert_eq!(
            items[1]["chars"],
            "# 评审清单\n\n- **截图**\n- 交互说明"
                .encode_utf16()
                .count()
        );
    }

    #[test]
    fn cards_read_document_attachment_and_web_page_and_skips_failures() {
        let refs = references(
            &[
                call(
                    "memory.read",
                    json!({ "id": "d2", "title": "供应商规则", "content": "新奶源要先验冷链证书。" }),
                    json!({}),
                    "succeeded",
                ),
                call(
                    "attachment.read",
                    json!({ "name": "销量.csv", "text": "口味,周销量\n开心果,120" }),
                    json!({ "attachmentId": "a1" }),
                    "succeeded",
                ),
                call(
                    "web.fetch",
                    json!({ "url": "https://www.example.com/post", "ok": true, "text": "# 冷链标准\n正文" }),
                    json!({}),
                    "succeeded",
                ),
                call(
                    "web.fetch",
                    json!({ "url": "https://example.com/404", "ok": false, "text": "Not found" }),
                    json!({}),
                    "succeeded",
                ),
                call(
                    "attachment.read",
                    json!({ "name": "图.png", "images": [] }),
                    json!({ "attachmentId": "a2" }),
                    "succeeded",
                ),
                call(
                    "memory.read",
                    json!({ "id": "d3", "title": "失败", "content": "x" }),
                    json!({}),
                    "failed",
                ),
            ],
            i64::MAX,
        )
        .unwrap();
        let items = refs["items"].as_array().unwrap();
        let summary: Vec<_> = items
            .iter()
            .map(|i| {
                (
                    i["kind"].as_str(),
                    i["title"].as_str(),
                    i["source"].as_str(),
                    i.get("target").and_then(Value::as_str),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    Some("document"),
                    Some("供应商规则"),
                    Some("知识库"),
                    Some("document:d2")
                ),
                (
                    Some("attachment"),
                    Some("销量.csv"),
                    Some("销量.csv"),
                    Some("attachment:a1")
                ),
                (
                    Some("web"),
                    Some("冷链标准"),
                    Some("example.com"),
                    Some("https://www.example.com/post")
                ),
            ]
        );
    }

    #[test]
    fn counts_distinct_items_caps_at_eight_and_clips_plain_text() {
        let documents: Vec<_> = (0..10)
            .map(|i| json!({ "id": format!("d{i}"), "title": format!("文档 {i}"), "content": "内容" }))
            .collect();
        let refs = references(
            &[
                call(
                    "memory.search",
                    json!({ "documents": documents }),
                    json!({}),
                    "succeeded",
                ),
                call(
                    "memory.read",
                    json!({ "id": "d0", "title": "文档 0", "content": "内容" }),
                    json!({}),
                    "succeeded",
                ),
            ],
            i64::MAX,
        )
        .unwrap();
        assert_eq!(refs["total"], 10);
        assert_eq!(refs["items"].as_array().unwrap().len(), 8);
        assert!(
            references(
                &[call(
                    "memory.search",
                    json!({ "documents": [] }),
                    json!({}),
                    "succeeded"
                )],
                i64::MAX
            )
            .is_none()
        );

        let long = references(
            &[call(
                "memory.read",
                json!({ "id": "d", "title": "长文", "content": "字".repeat(300) }),
                json!({}),
                "succeeded",
            )],
            i64::MAX,
        )
        .unwrap();
        let excerpt = long["items"][0]["excerpt"].as_str().unwrap();
        assert_eq!(excerpt.encode_utf16().count(), 140);
        assert!(excerpt.ends_with('…'));
        assert_eq!(plain_text("### 标题\n**粗体** `代码`"), "标题 粗体 代码");
    }

    #[test]
    fn cards_unified_memory_find_open_source_and_folds_duplicates() {
        let refs = references(
            &[
                call(
                    "memory.find",
                    json!({
                        "hits": [
                            { "ref": "memory:p1", "title": "迁移预演", "date": "2026-12-24", "source": "nex_bot", "conclusion": "发布前先在副本上演练。" },
                            { "ref": "memory:n1", "title": "发版笔记", "date": "2026-12-24", "source": "笔记", "conclusion": "优先使用 release 分支。" },
                            { "ref": "memory:d1", "title": "架构手册", "date": "2026-12-24", "source": "知识库", "conclusion": "Core 只监听回环地址。" },
                            { "ref": "memory:m1", "title": "沟通偏好", "date": "2026-12-24", "source": "小助手的记忆", "conclusion": "回复保持简短。" },
                            { "ref": "episode:e1", "title": "上周复盘", "date": "2026-12-23", "source": "对话档案", "conclusion": "决定拆成两步上线。" }
                        ],
                        "messages": [{ "role": "user", "content": "之前约定的发布流程是什么？", "created_at": 20 }],
                        "hint": "看正文：memory.open"
                    }),
                    json!({ "query": "发布流程" }),
                    "succeeded",
                ),
                call(
                    "memory.open",
                    json!({ "id": "m1", "ref": "memory:m1", "kind": "memory", "title": "沟通偏好", "content": "回复保持简短，直接给结论。", "updatedAt": 10 }),
                    json!({ "ref": "memory:m1" }),
                    "succeeded",
                ),
                call(
                    "memory.open",
                    json!({ "id": "n2", "ref": "memory:n2", "kind": "note", "title": "补充笔记", "content": "禁止直推 main。", "updatedAt": 12 }),
                    json!({ "ref": "memory:n2" }),
                    "succeeded",
                ),
                call(
                    "memory.open",
                    json!({ "id": "e2", "ref": "episode:e2", "kind": "episode", "title": "另一段复盘", "content": "结论内容", "updatedAt": 15 }),
                    json!({ "ref": "episode:e2" }),
                    "succeeded",
                ),
            ],
            50,
        )
        .unwrap();
        assert_eq!(refs["total"], 8);
        let summary: Vec<_> = refs["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                (
                    i["kind"].as_str(),
                    i["title"].as_str(),
                    i["source"].as_str(),
                    i.get("target").and_then(Value::as_str),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    Some("document"),
                    Some("迁移预演"),
                    Some("nex_bot"),
                    Some("document:p1")
                ),
                (Some("memory"), Some("发版笔记"), Some("笔记"), None),
                (
                    Some("document"),
                    Some("架构手册"),
                    Some("知识库"),
                    Some("document:d1")
                ),
                (
                    Some("memory"),
                    Some("沟通偏好"),
                    Some("小助手的记忆"),
                    Some("memory:m1")
                ),
                (Some("episode"), Some("上周复盘"), Some("对话档案"), None),
                (Some("message"), Some("你说过"), Some("聊天记录"), None),
                (Some("memory"), Some("补充笔记"), Some("笔记"), None),
                (Some("episode"), Some("另一段复盘"), Some("对话档案"), None),
            ]
        );
    }

    #[test]
    fn cards_real_memory_open_receipts_with_and_without_source_without_duplicate_count() {
        let refs = references(
            &[
                call(
                    "memory.find",
                    json!({
                        "hits": [
                            { "ref": "memory:m1", "title": "沟通偏好", "date": "2026-12-24", "source": "助手记忆", "conclusion": "回复保持简短。" },
                            { "ref": "memory:n1", "title": "发版笔记", "date": "2026-12-24", "source": "笔记", "conclusion": "优先使用 release 分支。" },
                            { "ref": "memory:d1", "title": "架构手册", "date": "2026-12-24", "source": "文档", "conclusion": "Core 只监听回环地址。" },
                            { "ref": "episode:e1", "title": "上周复盘", "date": "2026-12-23", "source": "对话档案", "conclusion": "决定拆成两步上线。" }
                        ],
                        "messages": [],
                        "hint": "用 memory.open(ref) 打开正文，memory.source(ref) 查看原文。"
                    }),
                    json!({ "query": "发布" }),
                    "succeeded",
                ),
                // Legacy memory.open receipts (no `source` field, business `kind` values)
                call(
                    "memory.open",
                    json!({
                        "id": "m1",
                        "ref": "memory:m1",
                        "kind": "fact",
                        "title": "沟通偏好",
                        "content": "回复保持简短，先给结论再展开细节。",
                        "version": 1,
                        "updatedAt": 10,
                        "refs": ["message:msg1"]
                    }),
                    json!({ "ref": "memory:m1" }),
                    "succeeded",
                ),
                call(
                    "memory.open",
                    json!({
                        "id": "n1",
                        "ref": "memory:n1",
                        "kind": "decision",
                        "scope": "workspace",
                        "projectKey": null,
                        "title": "发版笔记",
                        "content": "优先使用 release 分支。\n上线前先完成静态检查。",
                        "version": 1,
                        "updatedAt": 12
                    }),
                    json!({ "ref": "memory:n1" }),
                    "succeeded",
                ),
                call(
                    "memory.open",
                    json!({
                        "id": "d1",
                        "ref": "memory:d1",
                        "documentId": "d1",
                        "scope": "workspace",
                        "accessLevel": "L1",
                        "title": "架构手册",
                        "content": "Core 只监听回环地址，对外经由隧道转发。",
                        "version": 1,
                        "updatedAt": 14
                    }),
                    json!({ "ref": "memory:d1" }),
                    "succeeded",
                ),
                call(
                    "memory.open",
                    json!({
                        "id": "e1",
                        "ref": "episode:e1",
                        "title": "上周复盘",
                        "content": "完整复盘正文：决定拆成两步上线。",
                        "version": 1,
                        "updatedAt": 15
                    }),
                    json!({ "ref": "episode:e1" }),
                    "succeeded",
                ),
                // Direct legacy memory.open without prior find
                call(
                    "memory.open",
                    json!({
                        "id": "m2",
                        "ref": "memory:m2",
                        "kind": "experience",
                        "title": "迁移经验",
                        "content": "先在副本演练再切流。",
                        "version": 1,
                        "updatedAt": 16,
                        "refs": ["episode:e1"]
                    }),
                    json!({ "ref": "memory:m2" }),
                    "succeeded",
                ),
                call(
                    "memory.open",
                    json!({
                        "id": "n2",
                        "ref": "memory:n2",
                        "kind": "fact",
                        "scope": "project",
                        "projectKey": "nex_bot",
                        "title": "项目笔记",
                        "content": "不要直接推送 main 分支。",
                        "version": 1,
                        "updatedAt": 17
                    }),
                    json!({ "ref": "memory:n2" }),
                    "succeeded",
                ),
                // New memory.open receipt with explicit `source`
                call(
                    "memory.open",
                    json!({
                        "id": "d2",
                        "ref": "memory:d2",
                        "documentId": "d2",
                        "source": "文档",
                        "scope": "workspace",
                        "accessLevel": "L1",
                        "title": "运维手册",
                        "content": "发版前备份配置与数据库。",
                        "version": 1,
                        "updatedAt": 18
                    }),
                    json!({ "ref": "memory:d2" }),
                    "succeeded",
                ),
                // Legacy Node memory.read document carrying scope + access_level (no documentId)
                call(
                    "memory.read",
                    json!({
                        "id": "d3",
                        "scope": "workspace",
                        "access_level": "L1",
                        "title": "旧版文档",
                        "content": "兼容历史文档读取结果。"
                    }),
                    json!({ "ref": "memory:d3" }),
                    "succeeded",
                ),
            ],
            50,
        )
        .unwrap();
        assert_eq!(refs["total"], 8);
        let summary: Vec<_> = refs["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                (
                    i["kind"].as_str(),
                    i["title"].as_str(),
                    i["source"].as_str(),
                    i.get("target").and_then(Value::as_str),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    Some("memory"),
                    Some("沟通偏好"),
                    Some("助手记忆"),
                    Some("memory:m1")
                ),
                (Some("memory"), Some("发版笔记"), Some("笔记"), None),
                (
                    Some("document"),
                    Some("架构手册"),
                    Some("文档"),
                    Some("document:d1")
                ),
                (Some("episode"), Some("上周复盘"), Some("对话档案"), None),
                (
                    Some("memory"),
                    Some("迁移经验"),
                    Some("助手记忆"),
                    Some("memory:m2")
                ),
                (Some("memory"), Some("项目笔记"), Some("笔记"), None),
                (
                    Some("document"),
                    Some("运维手册"),
                    Some("文档"),
                    Some("document:d2")
                ),
                (
                    Some("document"),
                    Some("旧版文档"),
                    Some("知识库"),
                    Some("document:d3")
                ),
            ]
        );
    }

    #[test]
    fn cards_project_memory_find_items_and_folds_duplicates() {
        let refs = references(
            &[
                call(
                    "memory.find",
                    json!({
                        "project": {
                            "name": "nex_bot",
                            "source": "编码代理的项目记忆（只读）",
                            "items": [
                                {
                                    "ref": "memory:p1",
                                    "title": "迁移预演",
                                    "date": "2026-12-24",
                                    "source": "文档",
                                    "conclusion": "发布前先在副本上演练。",
                                    "location": "流程 第 1–8 行",
                                    "excerpt": "发布前先在副本上演练。"
                                },
                                {
                                    "ref": "memory:pn1",
                                    "title": "项目发版笔记",
                                    "date": "2026-12-24",
                                    "source": "笔记",
                                    "conclusion": "仅允许从 main 发版。"
                                }
                            ]
                        }
                    }),
                    json!({ "query": "发布", "project": "nex_bot" }),
                    "succeeded",
                ),
                call(
                    "memory.open",
                    json!({
                        "id": "p1",
                        "ref": "memory:p1",
                        "documentId": "p1",
                        "source": "文档",
                        "scope": "workspace",
                        "accessLevel": "L1",
                        "title": "迁移预演",
                        "content": "发布前先在副本上演练，确认迁移脚本幂等。",
                        "version": 1,
                        "updatedAt": 20
                    }),
                    json!({ "ref": "memory:p1" }),
                    "succeeded",
                ),
                call(
                    "memory.open",
                    json!({
                        "id": "pn1",
                        "ref": "memory:pn1",
                        "source": "笔记",
                        "kind": "decision",
                        "scope": "project",
                        "projectKey": "nex_bot",
                        "title": "项目发版笔记",
                        "content": "仅允许从 main 发版。\n并同步更新首页。",
                        "version": 1,
                        "updatedAt": 21
                    }),
                    json!({ "ref": "memory:pn1" }),
                    "succeeded",
                ),
            ],
            50,
        )
        .unwrap();
        assert_eq!(refs["total"], 2);
        let summary: Vec<_> = refs["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                (
                    i["kind"].as_str(),
                    i["title"].as_str(),
                    i["source"].as_str(),
                    i.get("target").and_then(Value::as_str),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    Some("document"),
                    Some("迁移预演"),
                    Some("文档"),
                    Some("document:p1")
                ),
                (Some("memory"), Some("项目发版笔记"), Some("笔记"), None),
            ]
        );
    }
}

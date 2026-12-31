//! Projection and redaction for `cli.status`, matching legacy
//! `dispatch-status.ts` and `progress-line.ts`.
use super::args::{DISPATCH_TITLE_MAX, REVIEW_QUESTION_MAX, cut_chars};
use core_domain::domains::approvals::sensitive;
use core_store::domains::teams::BotStatusItem;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::LazyLock;

const BUDGET: usize = 2500;

fn looks_secret(value: &str) -> bool {
    static PATTERNS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----|sk-[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AKIA[0-9A-Z]{16}|Bearer\s+[A-Za-z0-9._~+/=-]{16,}|ticket=[A-Za-z0-9._~%-]{8,})")
            .expect("literal")
    });
    sensitive(value) || PATTERNS.is_match(value)
}

fn dispatch_text(value: &str, max: usize) -> String {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if looks_secret(&collapsed) {
        "已隐藏".into()
    } else {
        cut_chars(&collapsed, max)
    }
}

fn plain_line(raw: &str, title: bool) -> String {
    static FENCE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)(```|~~~).*?(?:```|~~~|$)").expect("literal"));
    static INLINE_CODE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"`[^`\n]*(?:`|$)").expect("literal"));
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"!?\[([^\]\n]*)\]\([^)\n]*\)").expect("literal"));
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>\n]+>").expect("literal"));
    static CMD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:git|nex|bash|sh|zsh|cmd|powershell|node|python3?|npm|pnpm|yarn|npx|bun|cargo|go|tsc|vitest|oxlint|make|curl|sudo|cd|ls|cat|rg|grep|rm|echo|ssh|xcodebuild|swift|gradlew)\s+[^，。；！？\n]*").expect("literal")
    });
    static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}(?::(?:claude|codex|agy|zcode|pi):[\w-]+)?").expect("literal")
    });
    if raw.is_empty() {
        return String::new();
    }
    if looks_secret(raw) {
        return "已隐藏".into();
    }
    let slice: String = raw.chars().take(4000).collect();
    let s = FENCE.replace_all(&slice, " ");
    let s = INLINE_CODE.replace_all(&s, " ");
    let s = LINK.replace_all(&s, "$1");
    let s = TAG.replace_all(&s, " ");
    let s = UUID_RE.replace_all(&s, " ");
    let s = CMD.replace_all(&s, " ");
    let no_paths = s
        .split_whitespace()
        .filter(|w| !w.contains(['/', '\\']))
        .collect::<Vec<_>>()
        .join(" ");
    for part in no_paths.split(['。', '！', '？', '\r', '\n']) {
        let line = part
            .chars()
            .filter(|c| {
                !c.is_control() && !matches!(c, '*' | '_' | '~' | '#' | '`' | '>' | '|' | '[' | ']')
            })
            .collect::<String>();
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let clipped = cut_chars(trimmed, 60);
        let clipped =
            clipped.trim_end_matches(|c: char| c.is_whitespace() || c.is_ascii_punctuation());
        let alnum = clipped.chars().filter(|c| c.is_alphanumeric()).count();
        if alnum >= if title { 1 } else { 3 } {
            return clipped.to_owned();
        }
    }
    String::new()
}

fn line(value: &str) -> String {
    if looks_secret(value) {
        return "已隐藏".into();
    }
    let cleaned = plain_line(value, true);
    if cleaned.is_empty() {
        "未知".into()
    } else {
        cleaned
    }
}

fn activity(member: &Value) -> Option<String> {
    let raw = member["activity"].as_str().unwrap_or("");
    let cleaned = line(raw);
    (cleaned != "未知").then_some(cleaned)
}

fn ended(card: &Value) -> bool {
    !card["endedAt"].is_null()
        || matches!(
            card["status"].as_str(),
            Some("completed" | "failed" | "cancelled" | "accepted" | "reviewing")
        )
}

fn priority(card: &Value) -> u8 {
    if ended(card) {
        return 3;
    }
    let members = card["members"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let has_waiting = members
        .iter()
        .any(|m| m["replaced"] != true && m["status"] == "waiting");
    let has_requests = card["requests"].as_array().is_some_and(|r| !r.is_empty());
    if card["question"].as_str().is_some_and(|q| !q.is_empty()) || has_requests || has_waiting {
        return 0;
    }
    if members
        .iter()
        .any(|m| m["replaced"] != true && m["status"] == "failed")
    {
        return 1;
    }
    2
}

fn ago(member: &Value, at: i64) -> String {
    let Some(seen) = member["seenAt"].as_i64().filter(|s| *s > 0 && *s <= at) else {
        return "没有最近动静".into();
    };
    let seconds = (at - seen) / 1000;
    if seconds < 60 {
        format!("{seconds}秒前")
    } else if seconds < 3600 {
        format!("{}分钟前", seconds / 60)
    } else {
        format!("{}小时前", seconds / 3600)
    }
}

fn status_label(card: &Value) -> &'static str {
    match card["status"].as_str().unwrap_or("") {
        "completed" | "accepted" => "已完成",
        "failed" => "执行失败",
        "cancelled" => "已取消",
        // Older cards encode the turn outcome on the lead member.
        "reviewing" => match card["members"][0]["status"].as_str() {
            Some("failed") => "执行失败",
            Some("stopped") => "已取消",
            _ => "已完成",
        },
        _ if card["answer"]["pending"] == true => "用户已答，等继续",
        "needs_user" => "等用户",
        _ => "进行中",
    }
}

fn role_label(status: &str) -> &'static str {
    match status {
        "starting" => "待启动",
        "running" => "执行中",
        "waiting" => "等待",
        "reported" => "已汇报",
        "failed" => "失败",
        "stopped" => "已停",
        _ => "执行中",
    }
}

fn current_member(card: &Value) -> Option<&Value> {
    let members = card["members"].as_array()?;
    let lead = members.first()?;
    if ended(card) || card["question"].as_str().is_some_and(|q| !q.is_empty()) {
        return Some(lead);
    }
    let active: Vec<&Value> = members.iter().filter(|m| m["replaced"] != true).collect();
    if let Some(step) = card["steps"].as_array().and_then(|steps| {
        steps.iter().rev().find(|s| {
            matches!(s["state"].as_str(), Some("active" | "waiting"))
                && active.iter().any(|m| m["name"] == s["member"])
        })
    }) && let Some(found) = active.iter().find(|m| m["name"] == step["member"])
    {
        return Some(*found);
    }
    active
        .iter()
        .find(|m| m["status"] == "failed")
        .copied()
        .or(Some(lead))
}

fn is_offline(member: &Value, live: &Value) -> bool {
    let Some(device) = member["sessionKey"]
        .as_str()
        .and_then(|k| k.split_once(':').map(|(d, _)| d))
    else {
        return false;
    };
    !live["devices"]
        .as_array()
        .is_some_and(|ds| ds.iter().any(|d| d["id"] == device && d["online"] == true))
}

fn format_member(m: &Value, live: &Value, at: i64) -> Value {
    let mut obj = Map::new();
    obj.insert("name".into(), json!(line(m["name"].as_str().unwrap_or(""))));
    obj.insert("role".into(), json!(line(m["role"].as_str().unwrap_or(""))));
    obj.insert("engine".into(), m["engine"].clone());
    obj.insert(
        "status".into(),
        json!(role_label(m["status"].as_str().unwrap_or(""))),
    );
    obj.insert("round".into(), m["round"].clone());
    if let Some(recent) = activity(m) {
        obj.insert("activity".into(), json!(recent));
    }
    obj.insert("seen".into(), json!(ago(m, at)));
    if is_offline(m, live) {
        obj.insert("offline".into(), json!(true));
    }
    if m["phase"].is_string() {
        obj.insert("reviewPhase".into(), m["phase"].clone());
        obj.insert("reviewRound".into(), m["reviewRound"].clone());
        obj.insert("reviewRounds".into(), m["reviewRounds"].clone());
    }
    if !m["findings"].is_null() {
        obj.insert("lastReportedFindings".into(), m["findings"].clone());
    }
    Value::Object(obj)
}

pub fn format_status(mut items: Vec<BotStatusItem>, live: &Value, detail: bool, at: i64) -> Value {
    items.sort_by_key(|item| priority(&item.card));
    let mut truncated = items.len() > 5;
    let mut dispatches: Vec<Value> = Vec::new();
    for item in items.into_iter().take(5) {
        let card = &item.card;
        let all_members = card["members"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let Some(lead) = all_members.first() else {
            continue;
        };
        let chosen: Vec<&Value> = if detail {
            all_members.iter().take(8).collect()
        } else {
            current_member(card).into_iter().collect()
        };
        if chosen.len() < all_members.len() {
            truncated = true;
        }
        let mut req_counts = BTreeMap::<String, i64>::new();
        for r in card["requests"].as_array().into_iter().flatten() {
            if let Some(kind) = r["kind"].as_str() {
                *req_counts.entry(kind.to_owned()).or_default() += 1;
            }
        }
        let mut entry = Map::new();
        entry.insert("dispatchId".into(), card["id"].clone());
        entry.insert("key".into(), lead["sessionKey"].clone());
        entry.insert(
            "title".into(),
            json!(dispatch_text(
                card["title"].as_str().unwrap_or(""),
                DISPATCH_TITLE_MAX
            )),
        );
        if !item.source.is_empty() {
            entry.insert("source".into(), json!(item.source));
        }
        entry.insert("status".into(), json!(status_label(card)));
        entry.insert("startedAt".into(), card["createdAt"].clone());
        if is_offline(lead, live) {
            entry.insert("leadOffline".into(), json!(true));
        }
        if let Some(q) = card["question"].as_str().filter(|s| !s.is_empty()) {
            entry.insert(
                "question".into(),
                json!(dispatch_text(q, REVIEW_QUESTION_MAX)),
            );
        }
        if let Some(opts) = card["options"].as_array().filter(|o| !o.is_empty()) {
            entry.insert(
                "options".into(),
                Value::Array(
                    opts.iter()
                        .map(|o| json!(dispatch_text(o["label"].as_str().unwrap_or(""), 40)))
                        .collect(),
                ),
            );
        }
        entry.insert("requests".into(), json!(req_counts));
        if let Some(next) = card["next"].as_str().filter(|s| !s.is_empty()) {
            entry.insert("next".into(), json!(line(next)));
        }
        entry.insert("changes".into(), card["changes"].clone());
        if ended(card)
            && let Some(conclusion) = activity(lead)
        {
            entry.insert("conclusion".into(), json!(conclusion));
        }
        entry.insert("memberCount".into(), json!(all_members.len()));
        entry.insert(
            "members".into(),
            Value::Array(
                chosen
                    .into_iter()
                    .map(|m| format_member(m, live, at))
                    .collect(),
            ),
        );
        dispatches.push(Value::Object(entry));
        while dispatches
            .last()
            .and_then(|d| d["members"].as_array())
            .is_some_and(|m| m.len() > 1)
            && json!({"dispatches": &dispatches, "truncated": truncated})
                .to_string()
                .len()
                > BUDGET
        {
            truncated = true;
            if let Some(members) = dispatches
                .last_mut()
                .and_then(|d| d["members"].as_array_mut())
            {
                members.pop();
            }
        }
        if json!({"dispatches": &dispatches, "truncated": truncated})
            .to_string()
            .len()
            > BUDGET
        {
            let dropped = dispatches.pop();
            if dispatches.is_empty()
                && let Some(d) = dropped
                && d.get("question").is_some()
            {
                let mut slim = Map::new();
                for k in [
                    "dispatchId",
                    "key",
                    "title",
                    "status",
                    "question",
                    "options",
                    "memberCount",
                ] {
                    if let Some(v) = d.get(k) {
                        slim.insert(k.into(), v.clone());
                    }
                }
                slim.insert("members".into(), json!([]));
                dispatches.push(Value::Object(slim));
            }
            truncated = true;
            break;
        }
    }
    json!({"dispatches": dispatches, "truncated": truncated})
}

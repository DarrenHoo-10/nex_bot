use super::*;
use core_domain::legacy_digest::canonical;
use std::collections::HashSet;

pub(super) const FORK_SUMMARY_LIMIT: usize = 8000;
const ITEM_LIMIT: usize = 2000;
const MAX_PAGES: usize = 3;
const MAX_ANCHOR_PAGES: usize = 20;

pub(super) struct ForkIdentity {
    pub source: String,
    pub bot_id: String,
    pub item_id: Option<String>,
    pub actor: String,
    pub fingerprint: String,
    pub explicit_request_id: bool,
}

/// Truncate `value` to at most `max` UTF-16 code units, appending `…` without
/// ever splitting a surrogate pair. Matches Node `cli-agents/fork.ts::cut`.
pub(super) fn cut(value: &str, max: usize) -> String {
    if value.encode_utf16().count() <= max {
        return value.to_owned();
    }
    let budget = max.saturating_sub(1);
    let mut taken = 0usize;
    let mut out = String::new();
    for ch in value.chars() {
        let units = ch.len_utf16();
        if taken + units > budget {
            break;
        }
        taken += units;
        out.push(ch);
    }
    out.push('…');
    out
}

/// Build a newest-first text digest of CLI transcript items up to `limit`
/// UTF-16 code units. Matches Node `cli-agents/fork.ts::summarizeForTopic`.
pub(super) fn summarize_for_topic(items: &[Value], limit: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut tools: Vec<(String, usize)> = Vec::new();
    let flush = |tools: &mut Vec<(String, usize)>, lines: &mut Vec<String>| {
        if tools.is_empty() {
            return;
        }
        let parts = tools
            .drain(..)
            .map(|(name, count)| {
                if count > 1 {
                    format!("{name}×{count}")
                } else {
                    name
                }
            })
            .collect::<Vec<_>>();
        lines.push(format!("工具：{}", parts.join("、")));
    };

    for item in items.iter().rev() {
        match item["kind"].as_str() {
            Some("tool") => {
                let name = item["name"].as_str().unwrap_or("");
                if let Some((_, count)) = tools.iter_mut().find(|(existing, _)| existing == name) {
                    *count += 1;
                } else {
                    tools.push((name.to_owned(), 1));
                }
            }
            Some(kind @ ("user" | "assistant")) => {
                let body = item["text"].as_str().unwrap_or("").trim();
                if body.is_empty() {
                    continue;
                }
                flush(&mut tools, &mut lines);
                let label = if kind == "user" { "用户" } else { "助手" };
                lines.push(format!("{label}：{}", cut(body, ITEM_LIMIT)));
            }
            _ => {}
        }
    }
    flush(&mut tools, &mut lines);

    let mut out = String::new();
    let mut out_units = 0usize;
    for line in &lines {
        let line_units = line.encode_utf16().count();
        let next_units = if out.is_empty() {
            line_units
        } else {
            out_units + 1 + line_units
        };
        if next_units > limit {
            if out.is_empty() {
                out = cut(line, limit);
            }
            break;
        }
        if !out.is_empty() {
            out.push('\n');
            out_units += 1;
        }
        out.push_str(line);
        out_units += line_units;
    }
    out
}

pub(super) fn fork_identity(
    ctx: &WorkspaceContext,
    path: &str,
    key: &str,
    b: &Value,
) -> Result<ForkIdentity> {
    let bot = string(b, "botId")?;
    if bot.encode_utf16().count() > 100 || bot.contains('\0') {
        return Err(CoreError::Invalid);
    }
    let item_id = if path == "fork-message" {
        let id = string(b, "itemId")?;
        if id.encode_utf16().count() > 200 || id.contains('\0') {
            return Err(CoreError::Invalid);
        }
        Some(id.to_owned())
    } else {
        None
    };
    let actor = ctx.session().ok_or(CoreError::Unauthorized)?.id.clone();
    let (source, explicit_request_id) = match b.get("requestId") {
        Some(Value::Null) | None => (ctx.request_id().to_string(), false),
        Some(v) => {
            let id = v
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 128 && !s.contains('\0'))
                .ok_or(CoreError::Invalid)?;
            (format!("user:{path}:{id}"), true)
        }
    };
    let fingerprint = hash(&canonical(&json!([path, key, bot, item_id])));
    Ok(ForkIdentity {
        source,
        bot_id: bot.to_owned(),
        item_id,
        actor,
        fingerprint,
        explicit_request_id,
    })
}

impl Hub {
    async fn fetch_fork_page(
        &self,
        ctx: &WorkspaceContext,
        key: &str,
        before: Option<&str>,
        call: &Call,
    ) -> Result<Option<Value>> {
        let mut q = json!({"key": key});
        if let Some(cursor) = before {
            q["before"] = json!(cursor);
        }
        match self.native_items(ctx, q, call).await {
            Ok(page) => Ok(Some(page)),
            Err(CoreError::Cli {
                code: CliErrorCode::DeviceOffline | CliErrorCode::Unknown,
                ..
            }) if before.is_some() => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub(super) async fn prepare_fork(
        &self,
        ctx: &WorkspaceContext,
        key: &str,
        id: &ForkIdentity,
        call: &Call,
    ) -> Result<Value> {
        let session = self
            .0
            .store
            .read(ctx)
            .await?
            .cli_list(Some(key))
            .await?
            .pop()
            .ok_or(CoreError::NotFound)?;

        let mut items: Vec<Value> = Vec::new();
        let mut before: Option<String> = None;
        let mut anchor_source: Option<&'static str> = None;
        if let Some(item_id) = id.item_id.as_deref() {
            match self
                .0
                .store
                .read(ctx)
                .await?
                .cli_source(key, item_id, &self.0.cipher)
                .await
            {
                Ok(saved) => {
                    if saved["kind"] != "assistant" {
                        return Err(CoreError::NotFound);
                    }
                    items.push(saved);
                    before = Some(item_id.to_owned());
                    anchor_source = Some("db");
                }
                Err(CoreError::NotFound) => {
                    let mut cursors = HashSet::new();
                    let mut cursor: Option<String> = None;
                    for _ in 0..MAX_ANCHOR_PAGES {
                        let Some(page) = self
                            .fetch_fork_page(ctx, key, cursor.as_deref(), call)
                            .await?
                        else {
                            break;
                        };
                        let page_items = page["items"].as_array().cloned().unwrap_or_default();
                        if let Some(index) = page_items
                            .iter()
                            .position(|entry| entry["id"].as_str() == Some(item_id))
                        {
                            if page_items[index]["kind"] != "assistant" {
                                break;
                            }
                            items = page_items[..=index].to_vec();
                            anchor_source = Some("live");
                            break;
                        }
                        let next = page_items
                            .first()
                            .and_then(|entry| entry["id"].as_str())
                            .map(str::to_owned);
                        let Some(next) = next else { break };
                        if page["more"] != true || !cursors.insert(next.clone()) {
                            break;
                        }
                        cursor = Some(next);
                    }
                    if items.is_empty() {
                        return Err(CoreError::NotFound);
                    }
                    before = items
                        .first()
                        .and_then(|entry| entry["id"].as_str())
                        .map(str::to_owned);
                }
                Err(e) => return Err(e),
            }
        }

        for _ in 0..MAX_PAGES {
            let Some(page) = self
                .fetch_fork_page(ctx, key, before.as_deref(), call)
                .await?
            else {
                break;
            };
            let page_items = page["items"].as_array().cloned().unwrap_or_default();
            if page_items.is_empty() {
                break;
            }
            let next = page_items
                .first()
                .and_then(|entry| entry["id"].as_str())
                .map(str::to_owned);
            let mut combined = page_items;
            combined.extend(items);
            items = combined;
            if page["more"] != true
                || summarize_for_topic(&items, FORK_SUMMARY_LIMIT)
                    .encode_utf16()
                    .count()
                    >= FORK_SUMMARY_LIMIT
            {
                break;
            }
            if next.is_none() || next == before {
                break;
            }
            before = next;
        }

        let summary = summarize_for_topic(&items, FORK_SUMMARY_LIMIT);
        if summary.is_empty() {
            return Err(CoreError::NotFound);
        }

        let title_raw = session["title"].as_str().unwrap_or("").trim();
        let cwd = session["cwd"].as_str().unwrap_or("");
        let engine = session["engine"].as_str().unwrap_or("");
        let title = if title_raw.is_empty() { cwd } else { title_raw };
        let clean_title = title.replace('\0', "");
        let clean_cwd = cwd.replace('\0', "");
        let topic_title = cut(&format!("Agent：{clean_title}"), 120);
        let mut source_context = json!({
            "kind": "cli-agent",
            "key": key,
            "engine": engine,
            "title": cut(&clean_title, 200),
            "cwd": cut(&clean_cwd, 1000),
        });
        if let Some(item_id) = id.item_id.as_deref() {
            source_context["itemId"] = json!(item_id);
        }
        let context = format!(
            "这是从 Agent 会话「{}」（{}）分出来的对话摘要，最新的在前。",
            cut(&clean_title, 200),
            cut(&clean_cwd, 1000),
        );
        let mut payload = json!({
            "botId": id.bot_id,
            "actor": id.actor,
            "fingerprint": id.fingerprint,
            "topicTitle": topic_title,
            "sourceContext": source_context,
            "context": context,
            "summary": summary,
        });
        if let Some(item_id) = id.item_id.as_deref() {
            payload["itemId"] = json!(item_id);
        }
        if let Some(anchor_source) = anchor_source {
            payload["anchorSource"] = json!(anchor_source);
        }
        Ok(payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarize_for_topic_matches_node_semantics() {
        let items = vec![
            json!({"id": "1", "kind": "user", "text": "修一下登录超时"}),
            json!({"id": "2", "kind": "thinking", "text": "内部推理不应出现"}),
            json!({"id": "3", "kind": "tool", "name": "Read", "input": "secret-input", "output": "secret-output"}),
            json!({"id": "4", "kind": "tool", "name": "Edit", "input": "patch"}),
            json!({"id": "5", "kind": "tool", "name": "Edit", "input": "patch2"}),
            json!({"id": "6", "kind": "notice", "text": "已切换账号"}),
            json!({"id": "7", "kind": "turn", "phase": "ended"}),
            json!({"id": "8", "kind": "assistant", "text": "  已定位并修复。  "}),
        ];
        let digest = summarize_for_topic(&items, FORK_SUMMARY_LIMIT);
        assert_eq!(
            digest,
            "助手：已定位并修复。\n工具：Edit×2、Read\n用户：修一下登录超时"
        );
        assert!(!digest.contains("内部推理"));
        assert!(!digest.contains("secret-input"));
        assert!(!digest.contains("secret-output"));
    }

    #[test]
    fn summarize_for_topic_drops_oldest_lines_and_keeps_utf16_boundary() {
        let emoji = "😀".repeat(6); // 12 UTF-16 code units
        let truncated = cut(&emoji, 7);
        assert!(truncated.encode_utf16().count() <= 7);
        assert!(truncated.ends_with('…'));

        let items = vec![
            json!({"id": "1", "kind": "user", "text": "最旧的消息"}),
            json!({"id": "2", "kind": "assistant", "text": "最新的回复"}),
        ];
        assert_eq!(summarize_for_topic(&items, 10), "助手：最新的回复");
        assert_eq!(summarize_for_topic(&items, 5), "助手：最…");
    }
}

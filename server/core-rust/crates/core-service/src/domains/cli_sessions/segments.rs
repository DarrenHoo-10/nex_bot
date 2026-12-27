use super::*;
use core_domain::legacy_digest::hash;
use std::collections::VecDeque;

pub(super) type ShortIds = VecDeque<(String, String, String, String)>;

fn tag(raw: &str) -> Result<(i64, Option<i64>, &str)> {
    let (number, id) = raw.split_once(':').ok_or(CoreError::Invalid)?;
    let (seq, epoch) = number
        .split_once('@')
        .map_or((number, None), |(n, e)| (n, Some(e)));
    let positive = |s: &str| {
        s.parse::<i64>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or(CoreError::Invalid)
    };
    Ok((positive(seq)?, epoch.map(positive).transpose()?, id))
}
fn notice(event: &Value) -> Result<Value> {
    let name = event["accountName"].as_str().unwrap_or_default();
    let text = if event["transition"] == "handoff" {
        if event["pending"] == true {
            format!("将在下一条消息切换至「{name}」· 待交接上下文")
        } else {
            format!("已切换至「{name}」· 已交接上下文")
        }
    } else {
        format!("已切换至「{name}」")
    };
    let id = format!("evt:{}", string(event, "id")?);
    Ok(
        json!({"kind":"notice","id":id,"turnId":id,"ts":event["createdAt"],"level":"info","text":text}),
    )
}

impl Hub {
    pub(super) fn segment_id(
        &self,
        board: &str,
        key: &str,
        tag: &str,
        raw: &str,
    ) -> Result<String> {
        let id = format!("{tag}:{raw}");
        if id.encode_utf16().count() <= 200 {
            return Ok(id);
        }
        let short = format!("{tag}:h:{}", &hash(raw)[..16]);
        let mut ids = self.0.segment_ids.lock().map_err(|_| CoreError::Internal)?;
        ids.retain(|(b, k, s, _)| b != board || k != key || *s != short);
        ids.push_back((board.into(), key.into(), short.clone(), raw.into()));
        if ids.len() > 2000 {
            ids.pop_front();
        }
        Ok(short)
    }
    fn resolve_segment(
        &self,
        board: &str,
        segments: &[Value],
        raw: &str,
    ) -> Result<(usize, String, Option<i64>)> {
        let (seq, epoch, id) = tag(raw.strip_prefix('s').ok_or(CoreError::Invalid)?)?;
        let index = segments
            .iter()
            .position(|s| s["seq"] == seq)
            .ok_or(CoreError::Invalid)?;
        let key = string(&segments[index], "sessionKey")?;
        let native = if id
            .strip_prefix("h:")
            .is_some_and(|v| v.len() == 16 && v.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            self.0
                .segment_ids
                .lock()
                .map_err(|_| CoreError::Internal)?
                .iter()
                .find(|(b, k, s, _)| b == board && k == key && s == raw)
                .map(|(_, _, _, id)| id.clone())
                .ok_or(CoreError::Conflict)?
        } else {
            id.to_owned()
        };
        if native.is_empty() || native.encode_utf16().count() > 200 {
            return Err(CoreError::Invalid);
        }
        Ok((index, native, epoch))
    }

    pub(super) async fn resolve_translation(
        &self,
        ctx: &WorkspaceContext,
        b: &mut Value,
    ) -> Result<()> {
        let key = string(b, "key")?;
        let item = string(b, "itemId")?;
        if !item.strip_prefix('s').is_some_and(|s| {
            s.chars().next().is_some_and(|c| c.is_ascii_digit()) && s.contains(':')
        }) {
            return Ok(());
        }
        let mut tx = self.0.store.read(ctx).await?;
        let Some(board) = tx.cli_resolve_board(key).await? else {
            return Ok(());
        };
        let id = string(&board, "id")?;
        let segments = tx.cli_segments(id).await?;
        if segments.len() < 2 {
            return Ok(());
        }
        let (idx, raw, _) = self.resolve_segment(id, &segments, item)?;
        b["key"] = segments[idx]["sessionKey"].clone();
        b["itemId"] = json!(raw);
        Ok(())
    }

    pub(super) async fn segment_page(
        &self,
        ctx: &WorkspaceContext,
        mut q: Value,
        call: &Call,
    ) -> Result<Value> {
        let key = string(&q, "key")?.to_owned();
        split(&key)?;
        let query = |q| self.native_items(ctx, q, call);
        if q["view"] == "activity" {
            return query(q).await;
        }
        let mut tx = self.0.store.read(ctx).await?;
        let Some(board) = tx.cli_resolve_board(&key).await? else {
            drop(tx);
            return query(q).await;
        };
        let id = string(&board, "id")?;
        let segments = tx.cli_segments(id).await?;
        let events = tx.cli_transitions(id).await?;
        drop(tx);
        if segments.len() < 2 && events.is_empty() {
            return query(q).await;
        }
        let mut index = segments.len().saturating_sub(1);
        let detail = q["view"] == "detail";
        let turn = q["turnId"].clone();
        let mut expected = None;
        if segments.len() > 1 {
            if detail {
                let display = string(&q, "turnId")?;
                if display.strip_prefix('s').is_some_and(|s| {
                    s.chars().next().is_some_and(|c| c.is_ascii_digit()) && s.contains(':')
                }) {
                    let (idx, native, epoch) = self.resolve_segment(id, &segments, display)?;
                    index = idx;
                    expected = epoch;
                    q["turnId"] = json!(native);
                }
            } else if let Some(before) = q["before"].as_str().and_then(|s| s.strip_prefix("seg:")) {
                let (seq, epoch, cursor) = tag(before)?;
                index = segments
                    .iter()
                    .position(|s| s["seq"] == seq)
                    .ok_or(CoreError::Invalid)?;
                expected = epoch;
                if cursor.is_empty() {
                    q.as_object_mut()
                        .ok_or(CoreError::Invalid)?
                        .remove("before");
                } else {
                    q["before"] = json!(cursor);
                }
            }
            q["key"] = segments[index]["sessionKey"].clone();
        }
        let older = index + 1 < segments.len();
        if older {
            q.as_object_mut().ok_or(CoreError::Invalid)?.remove("epoch");
        }
        let actual = string(&q, "key")?.to_owned();
        let latest = !older && q.get("before").is_none();
        let conversation = q["view"] == "conversation";
        let mut page = query(q).await?;
        if expected.is_some_and(|e| page["epoch"] != e) {
            return Err(CoreError::Conflict);
        }
        let mut verify = self.0.store.read(ctx).await?;
        if verify
            .cli_resolve_board(&actual)
            .await?
            .is_none_or(|b| b["id"] != id || b["version"] != board["version"])
        {
            return Err(CoreError::Conflict);
        }
        drop(verify);
        let Value::Array(mut items) = page["items"].take() else {
            return Err(CoreError::Invalid);
        };
        if detail {
            page["key"] = json!(key);
            page["turnId"] = turn.clone();
            for item in &mut items {
                if item.get("turnId").is_some() {
                    item["turnId"] = turn.clone();
                }
            }
            page["items"] = Value::Array(items);
            return Ok(page);
        }
        let epoch = page["epoch"]
            .as_i64()
            .map_or_else(String::new, |n| format!("@{n}"));
        let seq = segments
            .get(index)
            .and_then(|v| v["seq"].as_i64())
            .unwrap_or_default();
        if older
            && page["more"] == true
            && let Some(item) = items.first()
        {
            let cursor = if conversation {
                item["turnId"].as_str()
            } else {
                None
            }
            .unwrap_or(string(item, "id")?);
            page["nextBefore"] = json!(format!("seg:{seq}{epoch}:{cursor}"));
        }
        let mut notices = Vec::new();
        for event in events {
            if index > 0
                && page["more"] != true
                && event["transition"] == "handoff"
                && event["afterSessionKey"] == segments[index - 1]["sessionKey"]
            {
                notices.push((0, notice(&event)?));
            } else if event["afterSessionKey"] == actual
                && (!older || event["transition"] == "native")
            {
                let pos = event["afterTurnId"]
                    .as_str()
                    .and_then(|id| {
                        items
                            .iter()
                            .rposition(|item| item["id"] == id || item["turnId"] == id)
                    })
                    .map(|i| i + 1);
                if let Some(i) = pos {
                    notices.push((i, notice(&event)?));
                } else if latest && (event["afterTurnId"].is_null() || event["pending"] == true) {
                    notices.push((items.len(), notice(&event)?));
                }
            }
        }
        if older {
            for item in &mut items {
                item["id"] =
                    json!(self.segment_id(id, &actual, &format!("s{seq}"), string(item, "id")?)?);
                if let Some(t) = item["turnId"].as_str() {
                    item["turnId"] =
                        json!(self.segment_id(id, &actual, &format!("s{seq}{epoch}"), t)?);
                }
            }
        }
        if page["more"] != true && index > 0 {
            page["more"] = json!(true);
            page["nextBefore"] = json!(format!("seg:{}:", segments[index - 1]["seq"]));
        }
        notices.sort_by_key(|(i, _)| *i);
        for (i, n) in notices.into_iter().rev() {
            items.insert(i, n);
        }
        page["items"] = Value::Array(items);
        Ok(page)
    }
}

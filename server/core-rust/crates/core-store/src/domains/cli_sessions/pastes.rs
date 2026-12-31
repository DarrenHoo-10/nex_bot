use super::*;
use core_domain::legacy_digest::hash;

/// Item times come from the device's clock, `sent_at` from Core's.
const DEVICE_CLOCK_BEHIND_MS: i64 = 5 * 60_000;
const PASTES_RECENT_SQL: &str = "SELECT op_id,item_id,sent_at,layout FROM app.cli_agent_pastes WHERE wid=app.current_wid() AND session_key=$1 ORDER BY sent_at DESC,legacy_seq DESC LIMIT 500";
const ITEM_SEEN_SQL: &str = "SELECT EXISTS(SELECT 1 FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 AND item_id=$2 UNION ALL SELECT 1 FROM app.cli_current_conversation WHERE wid=app.current_wid() AND session_key=$1 AND item_id=$2)";

fn normalize_lf(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

/// Strips a leading `<nexbot-memory-context ...>...</nexbot-memory-context>` block
/// matching `LEADING_MEMORY_CONTEXT` in `shared/cli-turn-text.ts`.
fn strip_leading_memory_context(text: &str) -> &str {
    let rest = text.trim_start();
    let Some(after_tag) = rest.strip_prefix("<nexbot-memory-context") else {
        return text;
    };
    if after_tag
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return text;
    }
    let Some(open_end) = after_tag.find('>') else {
        return text;
    };
    let inner = &after_tag[open_end + 1..];
    match inner.find("</nexbot-memory-context>") {
        Some(close_at) => inner[close_at + "</nexbot-memory-context>".len()..].trim_start(),
        None => "",
    }
}

fn eligible_paste_row(bound: bool, id: &str, ts: i64, old: Option<&str>, at: i64) -> bool {
    if bound {
        return old == Some(id);
    }
    if at < ts - 1_800_000 || at > ts + DEVICE_CLOCK_BEHIND_MS {
        return false;
    }
    // AGY echoes a sent message under a temporary id, then under its own `agy:<step>`.
    old.is_none() || (old.is_some_and(|s| !s.starts_with("agy:")) && id.starts_with("agy:"))
}

pub fn paste_layout(text: &str, ranges: &Value) -> Result<Value> {
    let utf = text.encode_utf16().collect::<Vec<_>>();
    let mut offsets = Vec::with_capacity(utf.len() + 1);
    offsets.push(0usize);
    for (i, ch) in utf.iter().enumerate() {
        let crlf = *ch == 10 && i > 0 && utf[i - 1] == 13;
        offsets.push(offsets[i] + usize::from(!crlf));
    }
    let normalized = normalize_lf(text);
    let left = normalized.encode_utf16().count() - normalized.trim_start().encode_utf16().count();
    let right = normalized.trim_end().encode_utf16().count();
    let mut trimmed = vec![];
    let mut last = 0;
    let valid =
        |n: usize| n <= utf.len() && !utf.get(n).is_some_and(|v| (0xdc00..=0xdfff).contains(v));
    let list = ranges
        .as_array()
        .filter(|a| (1..=200).contains(&a.len()))
        .ok_or(CoreError::Invalid)?;
    for r in list {
        let start = counter(&r["start"])? as usize;
        let end = start
            .checked_add(counter(&r["length"])? as usize)
            .ok_or(CoreError::Invalid)?;
        if start < last || start == end || !valid(start) || !valid(end) {
            return Err(CoreError::Invalid);
        }
        let from = offsets[start].max(left);
        trimmed
            .push(json!({"start":from-left,"length":offsets[end].min(right) as i64-from as i64}));
        last = end;
    }
    Ok(
        json!({"exact":hash(text),"normalized":hash(normalized.trim()),"ranges":ranges,"trimmed":trimmed}),
    )
}
fn restore(layout: &Value, text: &str) -> Option<Value> {
    if layout["exact"] == hash(text) {
        paste_layout(text, &layout["ranges"]).ok()?;
        return Some(layout["ranges"].clone());
    }
    let body = strip_leading_memory_context(text).trim();
    let normalized = normalize_lf(body);
    if body.is_empty() || layout["normalized"] != hash(&normalized) {
        return None;
    }
    let ranges = &layout["trimmed"];
    paste_layout(&normalized, ranges).ok()?;
    let base = text
        .trim_end()
        .encode_utf16()
        .count()
        .checked_sub(body.encode_utf16().count())?;
    let mut offsets = vec![base];
    let mut prev = None;
    for (i, ch) in body.encode_utf16().enumerate() {
        if ch == 10 && prev == Some(13) {
            *offsets.last_mut()? = base + i + 1
        } else {
            offsets.push(base + i + 1)
        }
        prev = Some(ch)
    }
    let mut out = vec![];
    for r in ranges.as_array()? {
        let from = r["start"].as_u64()? as usize;
        let to = from + r["length"].as_u64()? as usize;
        out.push(json!({"start":offsets.get(from)?,"length":offsets.get(to)?-offsets.get(from)?}))
    }
    Some(json!(out))
}
impl<M> PgTx<M> {
    /// Read-only fast path for attaching already-bound (or AGY-rebound) `pasteRanges`
    /// on transcript reads. Returns `true` when at least one unbound paste record
    /// matches an unseen user item and needs a short write transaction to bind.
    pub async fn cli_attach_pastes_read(
        &mut self,
        key: &str,
        frame: &mut Value,
        c: &WorkspaceCipher,
        preserve_existing: bool,
    ) -> Result<bool> {
        let Some(items) = frame["items"].as_array_mut() else {
            return Err(CoreError::Invalid);
        };
        if !items.iter().any(|item| {
            item["kind"] == "user" && (!preserve_existing || item.get("pasteRanges").is_none())
        }) {
            return Ok(false);
        }
        let rows: Vec<(String, Option<String>, i64, String)> = sqlx::query_as(PASTES_RECENT_SQL)
            .bind(key)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        let mut used = std::collections::HashSet::new();
        let mut needs_write = false;
        for item in items.iter_mut().filter(|v| v["kind"] == "user") {
            if preserve_existing && item.get("pasteRanges").is_some() {
                continue;
            }
            if let Some(m) = item.as_object_mut() {
                m.remove("pasteRanges");
            }
            if rows.is_empty() {
                continue;
            }
            let ts = counter(&item["ts"])?;
            let id = field(item, "id")?.to_owned();
            let text = field(item, "text")?.to_owned();
            let bound = rows
                .iter()
                .any(|(_, old, _, _)| old.as_deref() == Some(&id));
            let mut seen = None;
            for (op, old, at, layout) in rows.iter().rev() {
                if used.contains(op) || !eligible_paste_row(bound, &id, ts, old.as_deref(), *at) {
                    continue;
                }
                if old.is_none() {
                    let already_seen = match seen {
                        Some(v) => v,
                        None => {
                            let v: bool = sqlx::query_scalar(ITEM_SEEN_SQL)
                                .bind(key)
                                .bind(&id)
                                .fetch_one(self.connection())
                                .await
                                .map_err(db_error)?;
                            seen = Some(v);
                            v
                        }
                    };
                    if already_seen {
                        continue;
                    }
                }
                let Some(ranges) = restore(&c.decrypt_json(layout)?, &text) else {
                    continue;
                };
                if old.is_none() {
                    needs_write = true;
                }
                used.insert(op);
                item["pasteRanges"] = ranges;
                break;
            }
        }
        Ok(needs_write)
    }
}
impl PgWrite {
    pub(super) async fn cli_pastes(
        &mut self,
        key: &str,
        op: &str,
        body: &Value,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        if let Some(p) = body.get("pasteRanges") {
            let layout = paste_layout(field(body, "text")?, p)?;
            sqlx::query("INSERT INTO app.cli_agent_pastes(wid,session_key,op_id,sent_at,layout) VALUES(app.current_wid(),$1,$2,$3,$4)")
 .bind(key).bind(op).bind(now_ms()).bind(c.encrypt_json(&layout)?).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
    pub async fn cli_bind_pastes(
        &mut self,
        key: &str,
        frame: &mut Value,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        self.cli_bind_pastes_mode(key, frame, c, false).await
    }
    pub async fn cli_bind_pastes_mode(
        &mut self,
        key: &str,
        frame: &mut Value,
        c: &WorkspaceCipher,
        preserve_existing: bool,
    ) -> Result<()> {
        let Some(items) = frame["items"].as_array_mut() else {
            return Err(CoreError::Invalid);
        };
        if !items.iter().any(|item| {
            item["kind"] == "user" && (!preserve_existing || item.get("pasteRanges").is_none())
        }) {
            return Ok(());
        }
        let rows: Vec<(String, Option<String>, i64, String)> = sqlx::query_as(PASTES_RECENT_SQL)
            .bind(key)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        let mut used = std::collections::HashSet::new();
        for item in items.iter_mut().filter(|v| v["kind"] == "user") {
            if preserve_existing && item.get("pasteRanges").is_some() {
                continue;
            }
            if let Some(m) = item.as_object_mut() {
                m.remove("pasteRanges");
            }
            if rows.is_empty() {
                continue;
            }
            let ts = counter(&item["ts"])?;
            let id = field(item, "id")?.to_owned();
            let text = field(item, "text")?.to_owned();
            let bound = rows
                .iter()
                .any(|(_, old, _, _)| old.as_deref() == Some(&id));
            for (op, old, at, layout) in rows.iter().rev() {
                if used.contains(op) || !eligible_paste_row(bound, &id, ts, old.as_deref(), *at) {
                    continue;
                }
                let Some(ranges) = restore(&c.decrypt_json(layout)?, &text) else {
                    continue;
                };
                if old.is_none() {
                    let n=sqlx::query("UPDATE app.cli_agent_pastes SET item_id=$2 WHERE wid=app.current_wid() AND session_key=$1 AND op_id=$3 AND item_id IS NULL AND NOT EXISTS (SELECT FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 AND item_id=$2 UNION ALL SELECT FROM app.cli_current_conversation WHERE wid=app.current_wid() AND session_key=$1 AND item_id=$2)")
 .bind(key).bind(&id).bind(op).execute(self.connection()).await.map_err(db_error)?;
                    if n.rows_affected() != 1 {
                        continue;
                    }
                }
                used.insert(op);
                item["pasteRanges"] = ranges;
                break;
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn utf16_boundaries() {
        let s = " a\r\n📝d";
        assert!(paste_layout(s, &json!([{"start":5,"length":1}])).is_err());
        let l = paste_layout(s, &json!([{"start":4,"length":2}])).unwrap();
        assert_eq!(restore(&l, "a\n📝d"), Some(json!([{"start":2,"length":2}])));
    }
    #[test]
    fn strips_leading_memory_context_and_matches_agy_rebind() {
        let original = "prefix\r\nlong pasted text";
        let layout = paste_layout(original, &json!([{"start":8,"length":16}])).unwrap();
        let echoed = "<nexbot-memory-context version=\"1\">recalled</nexbot-memory-context>\n\nprefix\nlong pasted text";
        let expected_start =
            echoed.encode_utf16().count() - "long pasted text".encode_utf16().count();
        assert_eq!(
            restore(&layout, echoed),
            Some(json!([{"start":expected_start,"length":16}]))
        );
        assert!(eligible_paste_row(
            false,
            "agy:5",
            10_000,
            Some("tmp-uuid"),
            10_000 + 120_000
        ));
        assert!(!eligible_paste_row(
            false,
            "codex:5",
            10_000,
            Some("tmp-uuid"),
            10_000
        ));
    }
}

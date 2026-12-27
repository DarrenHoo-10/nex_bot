use super::*;
use core_domain::legacy_digest::hash;

pub fn paste_layout(text: &str, ranges: &Value) -> Result<Value> {
    let utf = text.encode_utf16().collect::<Vec<_>>();
    let mut offsets = Vec::with_capacity(utf.len() + 1);
    offsets.push(0usize);
    for (i, ch) in utf.iter().enumerate() {
        let crlf = *ch == 10 && i > 0 && utf[i - 1] == 13;
        offsets.push(offsets[i] + usize::from(!crlf));
    }
    let normalized = text.replace("\r\n", "\n");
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
    let body = text.trim();
    let normalized = body.replace("\r\n", "\n");
    if body.is_empty() || layout["normalized"] != hash(&normalized) {
        return None;
    }
    let ranges = &layout["trimmed"];
    paste_layout(&normalized, ranges).ok()?;
    let base = text.encode_utf16().count() - text.trim_start().encode_utf16().count();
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
        let Some(items) = frame["items"].as_array_mut() else {
            return Err(CoreError::Invalid);
        };
        if !items.iter().any(|item| item["kind"] == "user") {
            return Ok(());
        }
        let rows:Vec<(String,Option<String>,i64,String)>=sqlx::query_as("SELECT op_id,item_id,sent_at,layout FROM app.cli_agent_pastes WHERE wid=app.current_wid() AND session_key=$1 ORDER BY sent_at DESC,legacy_seq DESC LIMIT 500")
 .bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        let mut used = std::collections::HashSet::new();
        for item in items.iter_mut().filter(|v| v["kind"] == "user") {
            if let Some(m) = item.as_object_mut() {
                m.remove("pasteRanges");
            }
            let ts = counter(&item["ts"])?;
            let id = field(item, "id")?;
            let bound = rows.iter().any(|(_, old, _, _)| old.as_deref() == Some(id));
            for (op, old, at, layout) in rows.iter().rev() {
                if used.contains(op)
                    || if bound {
                        old.as_deref() != Some(id)
                    } else {
                        old.is_some() || *at < ts - 1800000 || *at > ts + 15000
                    }
                {
                    continue;
                }
                let Some(ranges) = restore(&c.decrypt_json(layout)?, field(item, "text")?) else {
                    continue;
                };
                if !bound {
                    let n=sqlx::query("UPDATE app.cli_agent_pastes SET item_id=$2 WHERE wid=app.current_wid() AND session_key=$1 AND op_id=$3 AND item_id IS NULL AND NOT EXISTS (SELECT FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 AND item_id=$2 UNION ALL SELECT FROM app.cli_current_conversation WHERE wid=app.current_wid() AND session_key=$1 AND item_id=$2)")
 .bind(key).bind(id).bind(op).execute(self.connection()).await.map_err(db_error)?;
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
}

use super::*;

// Both projections apply the same erasure, delegation, review and cursor
// predicates. Only the reader needs full text and UTF-16/token accounting.
const CHAT: &str = "SELECT jsonb_build_object('id',m.id,'seq',m.seq,'role',m.role,
    'content',CASE WHEN $6 THEN (SELECT x.content_hash FROM app.message x
      WHERE x.wid=app.current_wid() AND x.id=m.id) ELSE m.content END,
    'conversation',m.conversation_id,'time',m.created_at)";
const EPISODE:&str="FROM app.chat_visible m WHERE m.owner_user_id=$1 AND m.bot_id=$2 AND m.conversation_id=$3
              AND m.seq>$4 AND m.seq<=$5 AND m.content NOT IN ('[已遗忘]','[已替换]')
              AND NOT EXISTS(SELECT FROM app.memory_pending_targets z WHERE z.kind='tasks' AND z.target_id=m.task_id)
              AND NOT EXISTS(SELECT FROM app.topic_delegations d WHERE d.wid=app.current_wid() AND d.task_id=m.task_id
                AND (m.role='peer' OR (m.role='assistant' AND m.created_at>=d.created_at)))
              AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='messages' AND h.id=m.id)
              AND NOT EXISTS(SELECT FROM app.memory_pending_reviews j WHERE j.message_ids::jsonb ? m.id)
            ORDER BY m.seq LIMIT 128";
const RETAIN:&str="FROM app.chat_visible m WHERE m.bot_id=$1 AND m.seq>=$2 AND m.seq<=$3 AND m.role IN ('user','assistant','peer')
             AND (cardinality($5::text[])=0 OR m.id=ANY($5))
             AND m.content<>'[已遗忘]' AND NOT EXISTS(SELECT FROM app.memory_pending_targets z WHERE z.kind='tasks' AND z.target_id=m.task_id) AND m.id NOT IN (SELECT id FROM app.memory_blocked WHERE kind='messages') AND ($4 OR m.source_key NOT LIKE 'stock-history:%')
             AND NOT EXISTS(SELECT FROM app.memory_pending_reviews WHERE message_ids::jsonb ? m.id)
             AND NOT EXISTS(SELECT FROM app.topic_delegations d WHERE d.task_id=m.task_id AND (m.role='peer' OR (m.role='assistant' AND m.created_at>=d.created_at)))
             ORDER BY m.seq LIMIT 20";

// These are raw SQL byte digests. The legacy fragment formatter trims
// text, which would miss whitespace edits and reject untouched messages.
pub(super) fn stamps(rows: &[Value]) -> Vec<Value> {
    rows.iter().map(|row|json!({"id":row["id"],"seq":row["seq"],"role":row["role"],
        "content":hash(row["content"].as_str().unwrap_or_default()),"conversation":row["conversation"],"time":row["time"]})).collect()
}
pub(super) struct EpisodePage {
    pub(super) conversation: String,
    pub(super) request: String,
    pub(super) after: i64,
    pub(super) through: i64,
    pub(super) offset: i64,
    pub(super) part_seq: i64,
    pub(super) part_hash: String,
    pub(super) scanned: i64,
    pub(super) stamp: Vec<Value>,
    pub(super) rows: Vec<Value>,
}

// Only a complete message advances scan_seq. Count escaped JSON, not
// just visible text, and never split UTF-8 or resume within edited content.
fn episode_batch(
    rows: &mut Vec<Value>,
    after: i64,
    through: i64,
    part_seq: i64,
    offset: i64,
    part_hash: &str,
) -> Result<i64> {
    const BUDGET: usize = 11_500;
    let all = std::mem::take(rows);
    let full = all.len() == 128;
    let mut scanned = after;
    let mut left = BUDGET;
    for mut row in all {
        let seq = row["seq"].as_i64().ok_or(CoreError::Internal)?;
        if validate_outbound(&row).is_err() {
            scanned = seq;
            continue;
        }
        let cost = tokens(&canonical(&row)) + 2;
        if cost <= left && !(seq == part_seq && offset > 0) {
            rows.push(row);
            left -= cost;
            scanned = seq;
            continue;
        }
        if !rows.is_empty() {
            return Ok(scanned);
        }
        // Preserve leading/trailing whitespace and newlines. The normal
        // display string helper trims them and would invalidate byte offsets.
        let text = row["content"]
            .as_str()
            .ok_or(CoreError::Internal)?
            .to_owned();
        let digest = hash(&text);
        let start = if seq == part_seq && part_hash == digest {
            usize::try_from(offset).map_err(|_| CoreError::Conflict)?
        } else {
            0
        };
        let tail = text.get(start..).ok_or(CoreError::Conflict)?;
        row["content"] = json!("");
        row["fragmentStart"] = json!(start);
        row["sourceHash"] = json!(digest);
        row["nextOffset"] = json!(text.len());
        let remaining = BUDGET.saturating_sub(tokens(&canonical(&row)) + 4);
        let mut units = remaining * 6;
        let mut length = 0;
        for c in tail.chars() {
            let weight = match c {
                '"' | '\\' => 4,
                c if c.is_ascii_control() => 12,
                c if c.is_ascii() => 2,
                _ => 9 * c.len_utf16(),
            };
            if weight > units {
                break;
            }
            units -= weight;
            length += c.len_utf8();
        }
        if length == 0 {
            return Err(CoreError::TooLarge);
        }
        let end = start + length;
        row["content"] = json!(&tail[..length]);
        row["nextOffset"] = json!(if end < text.len() { end } else { 0 });
        rows.push(row);
        return Ok(if end < text.len() { scanned } else { seq });
    }
    Ok(if full { scanned } else { through })
}

impl EpisodePage {
    // Neither the internal request id nor the cursor of rejected messages
    // belongs in the model's input.
    pub(super) fn digest(&self) -> String {
        hash(&canonical(&json!([self.request, self.scanned, self.rows])))
    }
}
impl<M: Send> PgTx<M> {
    // Rebuild the same authorized page at completion. The digest includes
    // the request identity, so a replacement with identical text is distinct.
    pub(super) async fn episode_page(
        &mut self,
        owner: &str,
        bot: &str,
    ) -> Result<Option<EpisodePage>> {
        let Some((conv,after,through,request,offset,part_seq,part_hash)):Option<(String,i64,i64,String,i64,i64,String)>=sqlx::query_as(
            "SELECT a.conversation_id,a.scan_seq,a.through_seq,a.request_id::text,a.fragment_offset,a.fragment_seq,a.fragment_hash
             FROM app.memory_episode_requests a JOIN app.conversations c ON c.wid=a.wid AND c.id=a.conversation_id
             WHERE a.wid=app.current_wid() AND c.owner_user_id=$1 AND c.bot_id=$2 AND c.status='open'
               AND NOT app.chat_group_execution(c.id)
             ORDER BY a.created_at,a.conversation_id LIMIT 1").bind(owner).bind(bot).fetch_optional(self.connection()).await.map_err(db_error)? else {return Ok(None)};
        let mut rows: Vec<Value> = vals!(
            self,
            &format!("{CHAT} {EPISODE}"),
            owner,
            bot,
            &conv,
            after,
            through,
            false
        );
        let stamp = stamps(&rows);
        let scanned = episode_batch(&mut rows, after, through, part_seq, offset, &part_hash)?;
        Ok(Some(EpisodePage {
            conversation: conv,
            offset,
            part_seq,
            part_hash,
            stamp,
            request,
            after,
            through,
            scanned,
            rows,
        }))
    }

    pub(super) async fn episode_matches(
        &mut self,
        owner: &str,
        bot: &str,
        page: &EpisodePage,
    ) -> Result<bool> {
        if !val!(self,"SELECT EXISTS(SELECT FROM app.memory_episode_requests a JOIN app.conversations c
          ON c.wid=a.wid AND c.id=a.conversation_id WHERE a.wid=app.current_wid() AND c.owner_user_id=$1
          AND c.bot_id=$2 AND c.status='open' AND NOT app.chat_group_execution(c.id)
          AND a.conversation_id=$3 AND a.request_id::text=$4 AND a.scan_seq=$5 AND a.through_seq=$6
          AND a.fragment_offset=$7 AND a.fragment_seq=$8 AND a.fragment_hash=$9)",
          owner,bot,&page.conversation,&page.request,page.after,page.through,page.offset,page.part_seq,&page.part_hash){return Ok(false)}
        let rows: Vec<Value> = vals!(
            self,
            &format!("{CHAT} {EPISODE}"),
            owner,
            bot,
            &page.conversation,
            page.after,
            page.through,
            true
        );
        Ok(rows == page.stamp)
    }

    /// Legacy offsets count UTF-16 code units. Always hash the complete
    /// source and reconstruct the same fragment when a receipt arrives.
    pub(in crate::domains::memory) async fn retain_sources(
        &mut self,
        bot: &str,
        cursor: i64,
        end: i64,
        offset: i64,
        import: bool,
        ids: &[String],
    ) -> Result<(Vec<Value>, Option<i64>)> {
        let mut rows = self
            .retention_page(bot, cursor, end, offset, import, ids, false)
            .await?;
        Self::fragments(cursor, offset, ids, &mut rows)
    }

    pub(super) async fn retention_page(
        &mut self,
        bot: &str,
        cursor: i64,
        end: i64,
        offset: i64,
        import: bool,
        ids: &[String],
        stamp: bool,
    ) -> Result<Vec<Value>> {
        let first = if offset > 0 {
            cursor
        } else {
            cursor.saturating_add(1)
        };
        Ok(vals!(
            self,
            &format!("{CHAT} {RETAIN}"),
            bot,
            first,
            end,
            import,
            ids,
            stamp
        ))
    }

    pub(super) fn fragments(
        cursor: i64,
        offset: i64,
        ids: &[String],
        rows: &mut Vec<Value>,
    ) -> Result<(Vec<Value>, Option<i64>)> {
        let mut remaining = 12_000usize;
        let mut batch = Vec::new();
        let mut skipped = None;
        for mut src in rows.drain(..) {
            let start = if src["seq"] == cursor {
                offset.max(0) as usize
            } else {
                0
            };
            let text = string(&src, "content");
            if validate_outbound(&src).is_err() {
                skipped = src["seq"].as_i64();
                continue;
            }
            let units = text.encode_utf16().collect::<Vec<_>>();
            if start > units.len() {
                return Err(error("记忆分片位置已失效"));
            }
            let mut until = units.len().min(start + (remaining * 2 / 3).max(1));
            if until < units.len() && (0xdc00..=0xdfff).contains(&units[until]) {
                until -= 1;
            }
            let fragment = String::from_utf16_lossy(&units[start..until]);
            let next = if until < units.len() { until } else { 0 };
            remaining = remaining.saturating_sub(tokens(&fragment));
            src["sourceHash"] = json!(hash(text));
            src["nextOffset"] = json!(next);
            src["content"] = json!(fragment);
            batch.push(src);
            if next > 0 || remaining < 256 {
                break;
            }
        }
        // Only an entirely rejected page may advance without an external
        // receipt. Mixed pages advance through the last acknowledged source.
        if !batch.is_empty() || !ids.is_empty() {
            skipped = None;
        }
        Ok((batch, skipped))
    }
}

#[cfg(test)]
mod fragment_tests {
    use super::*;
    #[test]
    fn archive_resumes_at_complete_unicode_boundaries() {
        let raw = "x\\\"\u{1F642}\n".repeat(12000);
        let item = json!({"id":"m","seq":2,"content":raw});
        let mut offset = 0;
        let mut output = String::new();
        for _ in 0..100 {
            let mut rows = vec![item.clone()];
            let scanned = episode_batch(&mut rows, 1, 2, 2, offset, &hash(&raw)).unwrap();
            assert!(tokens(&canonical(&json!(rows))) <= 12_000);
            output.push_str(rows[0]["content"].as_str().unwrap());
            offset = rows[0]["nextOffset"].as_i64().unwrap();
            if scanned == 2 {
                assert_eq!(offset, 0);
                break;
            }
            assert_eq!(scanned, 1);
            assert!(offset > 0);
        }
        assert_eq!(raw, output);
    }
}

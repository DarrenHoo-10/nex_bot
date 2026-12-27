use super::*;
fn normalized(s: &str) -> String {
    s.trim().replace("\r\n", "\n").replace('\n', "")
}

impl PgWrite {
    pub(super) async fn cli_baseline(&mut self, key: &str, entry: &str) -> Result<()> {
        sqlx::query("INSERT INTO app.cli_input_proofs(wid,entry_id,session_key,previous_ids)
 SELECT app.current_wid(),$1,$2,ARRAY(SELECT item_id FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$2 UNION SELECT item_id FROM app.cli_current_conversation WHERE wid=app.current_wid() AND session_key=$2)
 ON CONFLICT(wid,entry_id) DO UPDATE SET previous_ids=excluded.previous_ids WHERE cli_input_proofs.item_id IS NULL")
 .bind(entry).bind(key).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn cli_confirm_items(
        &mut self,
        key: &str,
        items: &[Value],
        c: &WorkspaceCipher,
    ) -> Result<bool> {
        // Codex answer envelopes are indistinguishable from a fresh user input.
        if session_key(key).is_some_and(|(_, r)| r.starts_with("codex:")) {
            return Ok(false);
        }
        let mut users = items
            .iter()
            .filter(|v| v["kind"] == "user" && v["queued"] != true)
            .collect::<Vec<_>>();
        if users.is_empty() {
            return Ok(false);
        }
        self.lock_workflow().await?;
        users.sort_by_key(|v| v["ts"].as_i64());
        let rows:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('entry',q.id,'wb',q.workbench_id,'body',q.body,'client',q.client_message_id,'at',o.created_at,'previous',p.previous_ids)
 FROM app.cli_agent_outbox q JOIN app.cli_agent_ops o ON o.wid=q.wid AND o.id=q.op_id
 JOIN app.cli_agent_workbench w ON w.wid=q.wid AND w.id=q.workbench_id
 LEFT JOIN app.cli_input_proofs p ON p.wid=q.wid AND p.entry_id=q.id
 WHERE q.wid=app.current_wid() AND q.session_key=$1 AND q.status IN ('uncertain','sent') AND q.seq<>0 AND o.op IN ('send','steer')
 AND q.revises_message_id IS NULL AND w.pending_handoff_json IS NULL AND w.deleted_at IS NULL
 ORDER BY q.seq,q.id LIMIT 500 FOR UPDATE OF q")
 .bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        let mut changed = false;
        for row in rows {
            let body: Value = c.decrypt_json(field(&row, "body")?)?;
            let expected = normalized(field(&body, "text")?);
            if expected.is_empty() || expected.starts_with('/') || body["regenerate"] == true {
                continue;
            }
            for item in &users {
                let id = field(item, "id")?;
                // Timestamps and identical text alone cannot identify a dispatch.
                if item["clientMessageId"].as_str().is_none_or(str::is_empty)
                    || item["clientMessageId"] != row["client"]
                    || row["previous"]
                        .as_array()
                        .is_some_and(|ids| ids.contains(&item["id"]))
                    || counter(&item["ts"])? < counter(&row["at"])? - 15000
                    || normalized(item["text"].as_str().unwrap_or("")) != expected
                {
                    continue;
                }
                let entry = field(&row, "entry")?;
                let updated=sqlx::query("INSERT INTO app.cli_input_proofs(wid,entry_id,session_key,previous_ids,item_id)
 SELECT app.current_wid(),$1,$2,'{}'::text[],$3 WHERE NOT EXISTS(SELECT FROM app.cli_input_proofs WHERE wid=app.current_wid() AND session_key=$2 AND item_id=$3)
 ON CONFLICT(wid,entry_id) DO UPDATE SET item_id=$3 WHERE cli_input_proofs.item_id IS NULL")
 .bind(entry).bind(key).bind(id).execute(self.connection()).await.map_err(db_error)?;
                if updated.rows_affected() != 1 {
                    continue;
                }
                sqlx::query("UPDATE app.cli_agent_outbox SET status='confirmed',version=version+1,updated_at=$2,error_code=NULL WHERE wid=app.current_wid() AND id=$1")
 .bind(entry).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
                self.cli_clear_pause(field(&row, "wb")?, false).await?;
                changed = true;
                break;
            }
        }
        Ok(changed)
    }
    pub async fn cli_queue_key(&mut self, id: &str) -> Result<Option<String>> {
        sqlx::query_scalar("SELECT session_key FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND (id=$1 OR op_id=$1) LIMIT 1").bind(id).fetch_optional(self.connection()).await.map_err(db_error)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_line_breaks() {
        assert_eq!(normalized(" a\r\nb\n "), normalized("ab"));
        assert_ne!(normalized("a b"), normalized("ab"))
    }
}

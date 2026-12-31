use super::*;
const GRACE: i64 = 20_000;
const LATEST: i64 = 120_000;

fn safe_preview(text: &str) -> bool {
    !core_domain::domains::approvals::sensitive(text)
        && !text.to_ascii_lowercase().contains("ticket=")
}

impl<M> PgTx<M> {
    pub async fn cli_mobile_deadline(&mut self) -> Result<Option<i64>> {
        sqlx::query_scalar(
            "SELECT min(due_at) FROM app.cli_mobile_pending WHERE wid=app.current_wid()",
        )
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn cli_mobile_due(&mut self, at: i64) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_mobile_pending p WHERE p.wid=app.current_wid() AND p.due_at<=$1 AND (p.due_at<$2 OR NOT EXISTS(
        SELECT FROM app.cli_agent_supervision_actions a WHERE a.wid=p.wid AND a.session_key=p.session_key AND a.status='pending')))")
        .bind(at).bind(at-LATEST).fetch_one(self.connection()).await.map_err(db_error)
    }
}
impl PgWrite {
    pub(super) async fn mobile_pending(
        &mut self,
        key: &str,
        event: &Value,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let end = counter(&event["endedAt"])?;
        let row:Option<(i64,bool)>=sqlx::query_as("SELECT turn_ended_at,turn_by_bot=0 AND turn_reason IN ('end','error')
            FROM app.cli_session_attention WHERE wid=app.current_wid() AND session_key=$1 AND turn_device_ended_at=$2")
            .bind(key).bind(end).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((ended, eligible)) = row else {
            return Ok(());
        };
        let due = ended + GRACE;
        if !eligible {
            let source = format!("grace:{}", hash(&json!([key, ended]).to_string()));
            return self
                .cli_schedule("attention", key, &source, &json!({"mobile":true}), due, c)
                .await;
        }
        let mut asked = false;
        let mut preview = None;
        if event["reason"] == "end"
            && let Ok((_, items)) = self.cli_next_context(key, c).await
            && let Some(reply) = items
                .iter()
                .rev()
                .take_while(|item| item["kind"] != "user")
                .find(|item| item["kind"] == "assistant")
            && let Some(text) = reply["text"].as_str()
        {
            asked = reply_question(text);
            if safe_preview(text) {
                let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if !line.is_empty() {
                    preview = Some(c.encrypt(&line.chars().take(140).collect::<String>())?)
                }
            }
        }
        let n=sqlx::query("INSERT INTO app.cli_mobile_pending AS p(wid,session_key,ended_at,due_at,asked,preview)
         SELECT app.current_wid(),$1,$2,$3,$5,$6 WHERE NOT EXISTS(SELECT FROM app.cli_tasks WHERE wid=app.current_wid() AND kind='attention' AND source_key=$4)
         ON CONFLICT(wid,session_key) DO UPDATE SET ended_at=$2,due_at=$3,desktop_seen=false,asked=$5,preview=$6 WHERE p.ended_at<$2")
            .bind(key).bind(ended).bind(due).bind(format!("mobile:{}",hash(&json!([key,ended]).to_string()))).bind(asked).bind(preview).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() == 1 {
            let source = format!("mobile:{}", hash(&json!([key, ended]).to_string()));
            self.cli_schedule("attention", key, &source, &json!({"mobile":true}), due, c)
                .await?;
        }
        Ok(())
    }
    /// Called in the same transaction as cli_mark("seen"). A desktop auto
    /// read preserves phone notification eligibility only during grace.
    pub async fn cli_mobile_seen(&mut self, key: Option<&str>, desktop_auto: bool) -> Result<()> {
        if let Some(key) = key
            && desktop_auto
        {
            sqlx::query("UPDATE app.cli_mobile_pending SET desktop_seen=true WHERE wid=app.current_wid() AND session_key=$1 AND due_at>$2")
                .bind(key).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
            sqlx::query("DELETE FROM app.cli_mobile_pending WHERE wid=app.current_wid() AND session_key=$1 AND (due_at<=$2 OR asked OR EXISTS(SELECT FROM app.cli_agent_requests r WHERE r.wid=app.current_wid() AND r.session_key=$1 AND r.kind='question' AND r.status='pending'))")
                .bind(key).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        } else {
            sqlx::query("DELETE FROM app.cli_mobile_pending WHERE wid=app.current_wid() AND ($1::text IS NULL OR session_key=$1)")
                .bind(key).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
    pub async fn cli_retire_mobile(&mut self) -> Result<()> {
        sqlx::query(
            "DELETE FROM app.cli_mobile_pending WHERE wid=app.current_wid() AND desktop_seen",
        )
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
    pub async fn cli_mobile_batch(&mut self, at: i64, c: &WorkspaceCipher) -> Result<Vec<Value>> {
        // Newer turns replace pending rows. Consume the exact rows locked by
        // this transaction, including stale ones, before publishing one frame.
        let mut rows:Vec<Value>=sqlx::query_scalar("WITH due AS (
        DELETE FROM app.cli_mobile_pending WHERE wid=app.current_wid() AND session_key=ANY(ARRAY(
          SELECT session_key FROM app.cli_mobile_pending p WHERE wid=app.current_wid() AND due_at<=$1
          AND (due_at<$2 OR NOT EXISTS(SELECT FROM app.cli_agent_supervision_actions c WHERE c.wid=p.wid AND c.session_key=p.session_key AND c.status='pending'))
          ORDER BY due_at,session_key LIMIT 200 FOR UPDATE SKIP LOCKED))
        RETURNING wid,session_key,ended_at,due_at,desktop_seen,preview,asked)
        SELECT jsonb_strip_nulls(jsonb_build_object('key',d.session_key,'phase',CASE WHEN d.asked THEN 'asked' ELSE a.phase END,'preview',d.preview,'rank',CASE WHEN a.phase='error' THEN 0 ELSE 20 END,
            'counted',a.phase='error','since',d.ended_at,'error',CASE WHEN a.phase='error' THEN a.turn_error END,
            'mobileTitle',coalesce(nullif(s.title,''),'Agent 会话'),'mobileSubtitle',coalesce((SELECT name FROM app.devices WHERE wid=d.wid AND id=s.device_id),s.device_id)))
        FROM due d JOIN app.cli_session_attention a ON a.wid=d.wid AND a.session_key=d.session_key
        JOIN app.cli_agent_sessions s ON s.wid=d.wid AND s.key=d.session_key
        WHERE d.due_at>=$2 AND a.turn_ended_at=d.ended_at AND a.turn_by_bot=0 AND a.phase IN ('done','error')
            AND (a.seen_at<d.ended_at OR d.desktop_seen) AND NOT s.derived AND s.hidden=0 AND s.state NOT IN ('running','waiting')
            AND NOT EXISTS(SELECT FROM app.cli_agent_requests r WHERE r.wid=d.wid AND r.session_key=d.session_key AND r.status='pending')
            AND NOT EXISTS(SELECT FROM app.cli_agent_supervision_actions c WHERE c.wid=d.wid AND c.session_key=d.session_key AND c.status='pending')
            AND NOT EXISTS(SELECT FROM app.cli_agent_workbench w WHERE w.wid=d.wid AND w.session_key=d.session_key AND (w.kind<>'main' OR w.parent_id IS NOT NULL OR w.archived=1 OR w.deleted_at IS NOT NULL))
            AND NOT EXISTS(SELECT FROM app.cli_agent_workbench_segments g JOIN app.cli_agent_workbench w ON w.wid=g.wid AND w.id=g.workbench_id
                            WHERE g.wid=d.wid AND g.session_key=d.session_key AND w.session_key IS DISTINCT FROM d.session_key)
            AND NOT EXISTS(SELECT FROM app.cli_agent_ops o WHERE o.wid=d.wid AND o.session_key=d.session_key AND o.op='start' AND o.status='succeeded'
                            AND (o.created_by LIKE 'team:%' OR o.created_by LIKE 'bot:%' OR o.args_json::jsonb->>'forkFrom' IS NOT NULL))
            AND NOT EXISTS(SELECT FROM app.cli_agent_workbench w JOIN app.cli_agent_outbox q ON q.wid=w.wid AND q.workbench_id=w.id
                            WHERE w.wid=d.wid AND w.session_key=d.session_key AND q.status IN ('pending','claimed','uncertain'))
        ORDER BY (a.phase='error') DESC,d.ended_at DESC,d.session_key")
        .bind(at).bind(at-LATEST).fetch_all(self.connection()).await.map_err(db_error)?;
        for row in &mut rows {
            // Inspect the complete error before truncation. Keep the original
            // in attention for supervision, never in a sensitive push frame.
            let fields = row.as_object_mut().ok_or(CoreError::Internal)?;
            let preview = fields.remove("preview");
            if fields.get("counted") == Some(&Value::Bool(true)) {
                if let Some(Value::String(error)) = fields.remove("error")
                    && safe_preview(&error)
                {
                    fields.insert(
                        "mobilePreview".into(),
                        json!(error.chars().take(140).collect::<String>()),
                    );
                    fields.insert("error".into(), Value::String(error));
                }
            } else if let Some(Value::String(data)) = preview
                && let Ok(s) = c.decrypt(&data)
                && safe_preview(s.as_str())
            {
                fields.insert("mobilePreview".into(), json!(s.as_str()));
            }
        }
        if !rows.is_empty() {
            for row in &rows {
                if let (Some(key), Some(phase), Some(since)) = (
                    row["key"].as_str(),
                    row["phase"].as_str(),
                    row["since"].as_i64(),
                ) {
                    self.queue_apple_if_enabled(
                        &format!("{key}:{phase}:{since}"),
                        crate::domains::sync_push::Audience::Cli,
                        at,
                    )
                    .await?;
                }
            }
            self.notify_push_activity();
        }
        Ok(rows)
    }
}

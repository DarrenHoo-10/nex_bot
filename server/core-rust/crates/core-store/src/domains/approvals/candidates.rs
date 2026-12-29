//! Assemble D08 review material under the same workflow lock as the card.
use super::*;

impl PgWrite {
    pub async fn reviews_enabled(&mut self) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.auto_approval_settings WHERE wid=app.current_wid() AND enabled)")
          .fetch_one(self.connection()).await.map_err(db_error)
    }

    pub async fn bot_review(
        &mut self,
        id: &str,
        runtime: &dyn Runtime<PgWrite>,
    ) -> Result<Option<Review>> {
        self.lock_workflow().await?;
        let row:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_object(
          'call',c.id,'tool',c.tool_name,'summary',c.arguments_json,'hash',a.argument_hash,'policy',a.bot_policy_version,
          'expires',a.expires_at,'task',t.id,'bot',b.name,'objective',t.objective,'session',t.authorized_session_id)
          FROM app.approvals a JOIN app.tool_calls c ON (c.wid,c.id)=(a.wid,a.tool_call_id)
          JOIN app.tasks t ON (t.wid,t.id,t.bot_id)=(c.wid,c.task_id,c.bot_id)
          JOIN app.bots b ON (b.wid,b.id)=(c.wid,c.bot_id)
          WHERE a.wid=app.current_wid() AND a.id=$1 AND a.status='pending'
          AND a.workspace_id='personal' AND a.owner_user_id='local-owner'
          AND a.argument_hash=c.argument_hash AND c.status='awaiting_approval'
          AND NOT EXISTS(SELECT FROM app.legacy_approval_proof old WHERE (old.wid,old.approval_id)=(a.wid,a.id))
          AND t.ended_at IS NULL AND t.status IN ('running','awaiting_approval')
          AND a.expires_at>extract(epoch FROM clock_timestamp())*1000 FOR UPDATE OF a,t")
        .bind(id).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(row) = row else { return Ok(None) };
        let s = |key: &str| row[key].as_str().unwrap_or_default();
        let tool = s("tool");
        if tool.starts_with("ask.")
            || tool == "memory.access"
            || app_only(tool, s("summary"), false)
        {
            return Ok(None);
        }
        let task = s("task");
        let session = s("session");
        if session.is_empty() {
            return Ok(None);
        }
        let authorization = match self.authorize_task_owner(task, session, true).await {
            Ok(auth) => auth,
            Err(CoreError::Forbidden | CoreError::Unauthorized | CoreError::NotFound) => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let facts = match runtime.lock_call(self, s("call"), false).await {
            Ok(c) => c,
            Err(
                CoreError::Forbidden
                | CoreError::NotFound
                | CoreError::Conflict
                | CoreError::Legacy { .. },
            ) => return Ok(None),
            Err(e) => return Err(e),
        };
        if !facts.live
            || facts.tool != tool
            || facts.argument_hash != s("hash")
            || row["policy"] != facts.policy
            || facts.mismatch
            || facts.remember_disabled
            || (facts.device
                && !tool.starts_with("cli.")
                && (facts.local_active.is_none() || facts.local_snapshot != facts.local_active))
        {
            return Ok(None);
        }
        let mut rows:Vec<(i64,Option<String>)>=sqlx::query_as("SELECT input_seq,content_json::jsonb->>'text'
          FROM app.conversation_inputs WHERE wid=app.current_wid() AND task_id=$1 AND status='accepted'
          ORDER BY input_seq DESC LIMIT 3").bind(task).fetch_all(self.connection()).await.map_err(db_error)?;
        let last_input = rows.first().map(|v| v.0);
        rows.reverse();
        Ok(Some(Review {
            id: id.into(),
            source: "NexBot".into(),
            tool: tool.into(),
            summary: s("summary").into(),
            detail: None,
            expires: row["expires"].as_i64().ok_or(CoreError::Internal)?,
            origin: Origin::Bot {
                hash: s("hash").into(),
                last_input,
                app_only: false,
                authorization,
            },
            context: json!({"bot":s("bot"),"objective":s("objective"),
                "inputs":rows.into_iter().map(|v|v.1.unwrap_or_default()).collect::<Vec<_>>()}),
        }))
    }
}

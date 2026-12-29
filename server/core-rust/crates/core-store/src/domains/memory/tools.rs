//! Additional D27 operations used by the broker. The gate and every
//! mutation run on the same workflow transaction as the D08 receipt.
use super::*;

impl<M: Send> PgTx<M> {
    pub async fn memory_tool_actor(&mut self, task: &str) -> Result<(String, bool)> {
        let actor = self.tool_caller(task).await?;
        if actor.external
            || !actor.permits("memory.reflect")
            || matches!(
                actor.source,
                core_domain::domains::runtime::source::Source::Group
                    | core_domain::domains::runtime::source::Source::Unknown
                    | core_domain::domains::runtime::source::Source::Finance
                    | core_domain::domains::runtime::source::Source::ExternalBot
            )
        {
            return Err(CoreError::Forbidden);
        }
        let bot=opt!(self,"SELECT t.bot_id FROM app.tasks t JOIN app.bot_policies p ON p.wid=t.wid AND p.bot_id=t.bot_id
            WHERE t.wid=app.current_wid() AND t.id=$1 AND t.owner_user_id='local-owner' AND t.ended_at IS NULL
            AND NOT EXISTS(SELECT FROM app.external_bots x WHERE x.wid=t.wid AND x.bot_id=t.bot_id)
            AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE (h.kind='tasks' AND h.id=t.id) OR (h.kind='bots' AND h.id=t.bot_id))
            AND (p.policy_json::jsonb->'inheritDefaults'='true'::jsonb OR (p.policy_json::jsonb->'tools') ? 'memory.reflect')",task).ok_or(CoreError::Forbidden)?;
        Ok((bot, actor.public || actor.channel.is_some()))
    }
    pub async fn memory_tool_search_allowed(&mut self, bot: &str) -> Result<bool> {
        Ok(val!(self,"SELECT EXISTS(SELECT FROM app.bot_policies p JOIN app.bots b ON b.wid=p.wid AND b.id=p.bot_id
           WHERE p.wid=app.current_wid() AND p.bot_id=$1 AND p.owner_user_id='local-owner' AND p.workspace_id='personal' AND b.status='active'
           AND NOT EXISTS(SELECT FROM app.external_bots x WHERE x.wid=b.wid AND x.bot_id=b.id)
           AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='bots' AND h.id=b.id)
           AND (p.policy_json::jsonb->'inheritDefaults'='true'::jsonb OR (p.policy_json::jsonb->'tools') ?| ARRAY['memory.search','memory.find']))",bot))
    }

    pub async fn memory_project_pages(
        &mut self,
        reader: &Reader<'_>,
        project: &str,
        query: &str,
    ) -> Result<Vec<Row>> {
        self.check_owner(reader.owner)?;
        if reader.public || !reader.search_allowed {
            return Err(CoreError::Forbidden);
        }
        let sql=format!("SELECT d.id FROM app.memory_documents d JOIN app.kb_books b ON b.id=d.book_id
            LEFT JOIN app.matter_pages p ON p.document_id=d.id WHERE {DOCUMENT_VISIBLE}
            AND d.scope='workspace' AND b.scope='workspace' AND b.owner_user_id=$1 AND b.status='active' AND b.workspace_id='personal'
            AND coalesce(p.project_key,b.project_key)=$3 AND d.page_slug<>'index'
            AND (p.project_key IS NULL OR b.project_key IS NULL OR p.project_key=b.project_key)
            AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind IN ('kbBooks','matchedKbBooks') AND h.id=d.book_id)");
        let ids: Vec<String> = vals!(self, &sql, reader.owner, false, project);
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.memory_rows(
            reader,
            Pool::Document,
            &Filter {
                unified: true,
                ids: &ids,
                query: Some(query),
                ..Default::default()
            },
            64,
        )
        .await
    }

    pub async fn memory_public_writer(&mut self, id: &str) -> Result<bool> {
        // Level alone is not edit authority. For pre-migration documents
        // resolve the original conversation; never use current membership.
        Ok(val!(self,"SELECT EXISTS(SELECT FROM app.memory_documents d
           LEFT JOIN app.tool_calls tc ON tc.id=d.source_json::jsonb->>'callId'
           LEFT JOIN app.agent_topic_children x ON x.conversation_id=tc.conversation_id
           LEFT JOIN app.agent_topics t ON t.conversation_id=coalesce(x.root_conversation_id,tc.conversation_id)
           WHERE d.id=$1 AND d.status='active' AND d.owner_user_id='local-owner' AND d.access_level IN ('L1','L2')
           AND d.source_json::jsonb->>'callId' IS NOT NULL AND
           CASE WHEN d.source_json::jsonb ? 'publicTopic' THEN d.source_json::jsonb->>'actor'='agent'
              AND d.source_json::jsonb->'publicTopic'='true'::jsonb ELSE t.audience='public' END)",id))
    }
}
impl PgWrite {
    /// Explicit references include cross-assistant evidence and archived
    /// episodes, which the task's own inbox scan cannot discover.
    pub async fn memory_tool_evidence(&mut self, task: &str, refs: &[String]) -> Result<()> {
        if refs.is_empty() {
            return Ok(());
        }
        self.lock_workflow().await?;
        // An episode can be consumed by another assistant after archiving.
        // Keep both its stable ID and the original message edges, including
        // taskless originals. No message content is copied to the ledger.
        exec!(self,"WITH used AS (
             SELECT unnest($2::text[]) AS id UNION
             SELECT coalesce(r->>'id',r#>>'{}') FROM app.conversation_episodes e
             CROSS JOIN LATERAL jsonb_array_elements(e.refs_json::jsonb) r
             WHERE e.id=ANY(ARRAY(SELECT substr(id,9) FROM unnest($2::text[]) AS id WHERE starts_with(id,'episode:')))
            ), recorded AS (
             INSERT INTO app.assistant_memory_uses SELECT app.current_wid(),$1,id FROM used WHERE id IS NOT NULL
             ON CONFLICT DO NOTHING
            ) INSERT INTO app.memory_task_dependencies
              SELECT DISTINCT app.current_wid(),$1,m.task_id FROM app.message m JOIN used u ON m.id=u.id
              WHERE m.task_id<>$1 ON CONFLICT DO NOTHING",task,refs);
        Ok(())
    }
    pub async fn memory_tool_purge(
        &mut self,
        reader: &Reader<'_>,
        id: &str,
        call: &str,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        let selector = json!({"botId":reader.bot,"documentId":id});
        let plan = self.memory_preview(reader.owner, &selector).await?;
        self.commit_tool_purge(call, plan).await
    }
    pub async fn memory_tool_purge_note(
        &mut self,
        reader: &Reader<'_>,
        id: &str,
        call: &str,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        self.check_manager(reader.owner)?;
        if reader.public {
            return Err(CoreError::Forbidden);
        }
        let plan = self.note_forget_plan(reader.owner, id).await?;
        self.commit_tool_purge(call, plan).await
    }
    async fn commit_tool_purge(&mut self, call: &str, plan: ForgetPlan) -> Result<Value> {
        let saved: Option<Value> = opt!(
            self,
            "SELECT authorization_snapshot_json::jsonb->'memoryReview'
             FROM app.tool_calls WHERE id=$1 AND tool_name='memory.delete' AND status='executing'
             AND target_kind='memory' AND arguments_json::jsonb->'purge'='true'::jsonb
             AND retention_stage=0 AND authorization_snapshot_json::jsonb ? 'memoryReview'",
            call
        );
        let saved = saved.ok_or(CoreError::Forbidden)?;
        let exact = match string(&saved, "target") {
            "document" => plan.documents.len() == 1 && saved["id"] == plan.documents[0],
            "note" => {
                plan.documents.is_empty()
                    && plan.workspace_memories.iter().any(|id| saved["id"] == *id)
            }
            _ => false,
        };
        if !exact
            || saved["selector"] != plan.selector_hash
            || saved["forgetRevision"] != plan.revision
        {
            return Err(CoreError::Forbidden);
        }
        // An explicit document or note selector cannot revoke a conversation.
        // The journal publisher runs after commit and recovers staged intents.
        if !plan.tasks.is_empty() || !plan.messages.is_empty() || !plan.bots.is_empty() {
            return Err(CoreError::Conflict);
        }
        let entry = JournalEntry {
            id: format!("tool-{}", hash(call)),
            plan,
        };
        self.stage_memory_intent(&entry, None, None).await?;
        self.notify_on_commit("memory.due");
        Ok(
            json!({"forgotten":true,"id":entry.id,"status":"pending","documents":entry.plan.documents.len(),"workspaceMemories":entry.plan.workspace_memories.len()}),
        )
    }
}

// Recheck the original proposal and the actual delivering run separately.
// A post-approval attempt can have a new run, but it cannot borrow another
// task's session, outbox attempt, writer epoch or lease.
impl PgWrite {
    pub async fn memory_tool_attempt(
        &mut self,
        op: &core_domain::domains::runtime::Operation,
    ) -> Result<(String, Uuid)> {
        self.lock_workflow().await?;
        let attempt=sqlx::query_as("SELECT r.id,o.attempt_id FROM app.tool_calls c
          JOIN app.tasks t ON (t.wid,t.id,t.workspace_id,t.owner_user_id,t.bot_id,t.conversation_id)
            =(c.wid,c.task_id,c.workspace_id,c.owner_user_id,c.bot_id,c.conversation_id)
          JOIN app.task_runs original ON (original.wid,original.id,original.task_id,original.bot_id,original.conversation_id,original.runtime_session_id,original.workspace_id,original.owner_user_id)
            =(c.wid,c.run_id,c.task_id,c.bot_id,c.conversation_id,c.runtime_session_id,c.workspace_id,c.owner_user_id)
          JOIN app.task_runs r ON (r.wid,r.id,r.task_id,r.bot_id,r.conversation_id,r.runtime_session_id,r.run_no,r.workspace_id,r.owner_user_id)
            =(c.wid,c.delivery_run,c.task_id,c.bot_id,c.conversation_id,c.runtime_session_id,t.run_generation,c.workspace_id,c.owner_user_id)
          JOIN app.run_lease l ON (l.wid,l.task_id,l.run_id,l.generation,l.runtime_id,l.conversation_id)
            =(r.wid,r.task_id,r.id,r.run_no,r.runtime_session_id,r.conversation_id)
          JOIN app.outbox o ON (o.wid,o.effect_key,o.payload_ref,o.claim_epoch)=(c.wid,c.effect_key,c.id,l.owner_epoch)
          WHERE c.wid=app.current_wid() AND c.id=$1 AND c.task_id=$2 AND c.tool_name=$3
            AND c.version=$4 AND c.argument_hash=$5 AND c.target_kind='memory' AND c.target_id=$8
            AND (c.workspace_id,c.owner_user_id)=('personal','local-owner')
            AND t.status='running' AND t.ended_at IS NULL AND c.status='executing' AND c.retention_stage=0
            AND r.status='active' AND r.ended_at IS NULL AND l.owner_epoch=$6 AND l.deadline_ms>$7
            AND o.kind='runtime.tool' AND o.state='sending' AND o.attempt_id IS NOT NULL AND o.claim_until>clock_timestamp()")
          .bind(&op.call_id).bind(&op.task).bind(&op.action).bind(op.version).bind(&op.hash)
          .bind(self.fence().epoch() as i64).bind(now()).bind(&op.target).fetch_optional(self.connection()).await.map_err(db_error)?;
        attempt.ok_or(CoreError::Forbidden)
    }

    // A broker can only change the one previously reviewed document. It
    // must not construct a general-purpose library/owner grant from a job.
    pub async fn memory_tool_access(
        &mut self,
        reader: &Reader<'_>,
        op: &core_domain::domains::runtime::Operation,
        row: &Row,
        level: &str,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        self.check_manager(reader.owner)?;
        if reader.public || row.pool != Pool::Document || op.action != "memory.access" {
            return Err(CoreError::Forbidden);
        }
        let before = string(&row.extra, "accessLevel");
        let words = sensitive_words(&format!("{}\n{}", row.title, row.content));
        if !matches!(level, "L1" | "L2" | "L3")
            || !matches!(before, "L1" | "L2" | "L3")
            || (level < before && !words.is_empty())
        {
            return Err(CoreError::Forbidden);
        }
        let book = self.lock_page_books(reader.owner, &row.id, None).await?;
        let reviewed = self
            .memory_review(
                &op.task,
                reader.bot,
                false,
                true,
                &json!({"documentId":row.id,"accessLevel":level}),
            )
            .await?;
        let saved:Option<Value>=opt!(self,"SELECT (authorization_snapshot_json::jsonb->'memoryReview')-'origin' FROM app.tool_calls
            WHERE id=$1 AND task_id=$2 AND bot_id=$3 AND version=$4 AND argument_hash=$5
            AND status='executing' AND tool_name='memory.access' AND retention_stage=0",
            &op.call_id,&op.task,reader.bot,op.version,&op.hash);
        if saved.as_ref() != Some(&reviewed)
            || reviewed["before"] != before
            || reviewed["version"] != row.version
        {
            return Err(CoreError::Forbidden);
        }
        if level != before {
            let sql=format!("UPDATE app.memory_documents d SET access_level=$4 WHERE d.id=$3 AND {DOCUMENT_VISIBLE}
             AND d.access_level=$5 AND d.version=$6 AND d.book_id IS NOT DISTINCT FROM $7
             AND (d.scope='workspace' OR d.bot_id=$8)");
            if exec!(
                self,
                &sql,
                reader.owner,
                false,
                &row.id,
                level,
                before,
                row.version,
                book,
                reader.bot
            ) != 1
            {
                return Err(CoreError::Conflict);
            }
            self.invalidate_authorized_document(reader.owner, &row.id, false)
                .await?;
            self.memory_audit("kb.page.share", "agent", &row.id, row.version, now())
                .await?;
        }
        Ok(
            json!({"documentId":row.id,"title":row.title,"accessLevel":level,"sensitiveWords":words}),
        )
    }
}

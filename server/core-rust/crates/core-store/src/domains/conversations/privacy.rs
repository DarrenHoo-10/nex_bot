use super::*;

const MAX_SELECTED: usize = 500;
const MAX_COPIES: usize = 1_000;
const MAX_CONVERSATIONS: usize = 64;
const REVOKE_BATCH: usize = 100;

impl PgWrite {
    pub async fn delete_topic(&mut self, bot: &str, conv: &str, hooks: &Services) -> Result<Value> {
        self.lock_workflow().await?;
        self.lock_inbox(bot).await?;
        let state:Option<(String,)>=get!(self,"SELECT c.status FROM app.conversations c JOIN app.agent_topics p ON p.conversation_id=c.id
            WHERE c.id=$1 AND p.bot_id=$2 FOR UPDATE OF c",conv,bot);
        let (status,) = state.ok_or_else(|| error(404, "话题不存在"))?;
        if status != "deleted" {
            // Only live messages count. An owner can delete earlier pages and
            // retry. Never tombstone a topic after revoking a truncated prefix.
            let ids: Vec<String> = val!(
                self,
                "SELECT ARRAY(SELECT id FROM app.message WHERE conversation_id=$1 AND bot_id=$2
                    AND deleted_ms IS NULL AND content<>'[已遗忘]' ORDER BY seq LIMIT $3)",
                conv,
                bot,
                MAX_SELECTED as i64 + 1
            );
            if ids.len() > MAX_SELECTED {
                return Err(invalid("话题消息过多，请先分批删除消息"));
            }
            self.revoke_selected(bot, &ids, false, Some(conv), hooks)
                .await?;
            exec!(
                self,
                "UPDATE app.conversations SET status='deleted',title='[已遗忘]',version=version+1 WHERE id=$1",
                conv
            );
            exec!(
                self,
                "UPDATE app.agent_topics SET source_context='{}' WHERE conversation_id=$1",
                conv
            );
        }
        hooks.remove_topic(self, bot, conv).await?;
        Ok(json!({"deleted":true,"conversationId":conv}))
    }

    /// Forgetting a turn removes its derived transcript, queued deliveries,
    /// projection and all dependent summaries before the cursor is published.
    /// The cross-domain hook must withdraw file access and search evidence in
    /// this transaction, even if physical GC is deferred.
    pub async fn revoke_chat(
        &mut self,
        bot: &str,
        requested: &[String],
        delete: bool,
        hooks: &Services,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        self.lock_inbox(bot).await?;
        self.revoke_selected(bot, requested, delete, None, hooks)
            .await
    }

    async fn revoke_selected(
        &mut self,
        bot: &str,
        requested: &[String],
        delete: bool,
        topic: Option<&str>,
        hooks: &Services,
    ) -> Result<Value> {
        if requested.len() > MAX_SELECTED {
            return Err(invalid("请分批删除消息"));
        }
        let selected: Vec<(String, Option<String>)> = rows!(
            self,
            "SELECT id,task_id FROM app.message WHERE bot_id=$1 AND id=ANY($2)
            AND deleted_ms IS NULL AND ($3 OR content<>'[已遗忘]') ORDER BY seq FOR UPDATE",
            bot,
            requested,
            delete
        );
        if selected.is_empty() {
            if let Some(conv) = topic {
                self.stop_chat(bot, Some(conv), None, hooks).await?;
            }
            return Ok(json!({"ok":true}));
        }
        let originals: Vec<_> = selected.iter().map(|r| r.0.clone()).collect();
        let mut tasks: Vec<_> = selected.into_iter().filter_map(|r| r.1).collect();
        tasks.sort_unstable();
        tasks.dedup();
        // Limit the recursive result before any sort, join or write. The
        // workflow lock keeps the graph stable through the last batch.
        let targets: Vec<(String, String)> = rows!(
            self,
            "WITH RECURSIVE erased(id) AS (
              SELECT id FROM app.message WHERE id=ANY($1) OR task_id=ANY($2)
              UNION SELECT c.copy FROM app.chat_copies c JOIN erased e ON e.id=c.original),
              limited AS MATERIALIZED (SELECT id FROM erased LIMIT $3)
              SELECT m.id,m.bot_id FROM limited l JOIN app.message m ON m.id=l.id",
            &originals,
            &tasks,
            MAX_COPIES as i64 + 1
        );
        if targets.len() > MAX_COPIES {
            return Err(invalid("关联消息过多，请分批删除"));
        }
        let mut scope = std::collections::BTreeMap::<String, Vec<String>>::new();
        for (id, bot) in targets {
            scope.entry(bot).or_default().push(id);
        }
        if scope.len() > MAX_CONVERSATIONS {
            return Err(invalid("关联助手过多，请分批删除"));
        }
        let ids: Vec<_> = scope.values().flatten().cloned().collect();
        // Locate old projection inputs even when they predate task provenance.
        let refs: Vec<_> = ids
            .iter()
            .flat_map(|id| [id.to_owned(), format!("message:{id}")])
            .collect();
        let conversations:Vec<String>=val!(self,"WITH affected AS (
             SELECT conversation_id FROM app.tasks WHERE id=ANY($1)
             UNION ALL SELECT conversation_id FROM app.session_event WHERE source_ref=ANY($2)
             UNION ALL SELECT conversation_id FROM app.message WHERE id=ANY($3))
           SELECT ARRAY(SELECT id FROM app.conversations WHERE id IN (SELECT conversation_id FROM affected)
               ORDER BY id LIMIT $4 FOR UPDATE)",&tasks,&refs,&ids,MAX_CONVERSATIONS as i64+1);
        if conversations.len() > MAX_CONVERSATIONS
            || val!(
                self,
                include_str!("withdrawal_limit.sql"),
                &tasks,
                &conversations,
                &ids
            )
        {
            return Err(invalid("关联记录过多，请分批删除"));
        }
        if let Some(conv) = topic {
            self.stop_chat(bot, Some(conv), None, hooks).await?;
        }
        self.stop_tasks(&tasks, "消息已撤回", hooks).await?;
        let at = now();
        for batch in ids.chunks(REVOKE_BATCH) {
            let changed = exec!(
                self,
                "UPDATE app.message SET content='[已遗忘]',
                deleted_ms=CASE WHEN $2 AND id=ANY($3) THEN $4 ELSE deleted_ms END
                WHERE id=ANY($1)",
                batch,
                delete,
                &originals,
                at
            );
            if changed != batch.len() as u64 {
                return Err(CoreError::Conflict);
            }
        }
        for (owner, messages) in &scope {
            for batch in messages.chunks(REVOKE_BATCH) {
                hooks
                    .change(
                        self,
                        Change::RevokeMessages {
                            bot: owner,
                            ids: batch,
                            tasks: &tasks,
                        },
                    )
                    .await?;
            }
        }
        exec!(self,"UPDATE app.agent_topic_inputs SET content='[已遗忘]',status=CASE WHEN status='pending' THEN 'cancelled' ELSE status END
           WHERE message_id=ANY($1) OR task_id=ANY($2)",&ids,&tasks);
        exec!(
            self,
            "INSERT INTO app.memory_forgotten_tasks(wid,task_id) SELECT app.current_wid(),unnest($1::text[]) ON CONFLICT DO NOTHING",
            &tasks
        );
        exec!(
            self,
            "UPDATE app.chat_dispatch SET stream_text='' WHERE task_id=ANY($1)",
            &tasks
        );
        exec!(
            self,
            "UPDATE app.tasks SET objective='[已遗忘]',result_summary=NULL WHERE id=ANY($1)",
            &tasks
        );
        exec!(
            self,
            "UPDATE app.conversations SET title='[已遗忘]',version=version+1 WHERE id IN (SELECT conversation_id FROM app.conversation_inputs WHERE task_id=ANY($1) AND input_seq=1)",
            &tasks
        );
        exec!(self,"UPDATE app.runtime_input_deliveries SET status='discarded',consumed_at=NULL WHERE input_id IN
           (SELECT id FROM app.conversation_inputs WHERE task_id=ANY($1))",&tasks);
        exec!(
            self,
            "UPDATE app.conversation_inputs SET content_json='{}',status='discarded',discarded_reason='privacy' WHERE task_id=ANY($1)",
            &tasks
        );
        exec!(
            self,
            "UPDATE app.transcript SET content='[已遗忘]',stream_progress=NULL WHERE task_id=ANY($1)",
            &tasks
        );
        exec!(
            self,
            "UPDATE app.agent_journal SET objective='[已遗忘]',result='[已遗忘]' WHERE task_id=ANY($1)",
            &tasks
        );
        exec!(
            self,
            "UPDATE app.a2a_messages SET payload='{}',result=NULL WHERE parent_task_id=ANY($1) OR child_task_id=ANY($1)",
            &tasks
        );
        exec!(self,"UPDATE app.tool_calls SET arguments_json='{}',canonical_envelope='{}',result_json='null',authorization_snapshot_json=NULL,
           result_artifact_id=NULL,media='[]',retention_stage=2 WHERE task_id=ANY($1)",&tasks);
        exec!(
            self,
            "DELETE FROM app.conversation_note_item_history WHERE task_id=ANY($1) OR edited_by_task_id=ANY($1)",
            &tasks
        );
        exec!(
            self,
            "DELETE FROM app.conversation_note_items WHERE task_id=ANY($1)",
            &tasks
        );
        if !conversations.is_empty() {
            // flush_sync increments once per transaction at commit. Lock the
            // head until then, including against non-chat privacy changes.
            let epoch: i64 = val!(
                self,
                "SELECT privacy_epoch+1 FROM app.sync_head WHERE wid=app.current_wid() FOR UPDATE"
            );
            let batches:Vec<(String,Vec<String>)>=rows!(self,"WITH RECURSIVE direct(conversation_id,event_id) AS (
              SELECT e.conversation_id,e.event_id FROM app.session_event e
              WHERE e.conversation_id=ANY($1) AND kind NOT IN ('session_start','branch','redaction') AND (
                source_ref=ANY($2) OR event_id IN (SELECT id FROM app.conversation_inputs WHERE task_id=ANY($3))
                OR EXISTS(SELECT FROM app.chat_provenance p WHERE p.conversation_id=e.conversation_id AND p.event_id=e.event_id AND p.task_id=ANY($3))
                OR ((kind IN ('assistant','tool_request','tool_result')
                      OR (kind='notice' AND (source_ref IS NULL OR source_ref NOT LIKE 'message:%')))
                    AND NOT EXISTS(SELECT FROM app.chat_provenance p WHERE p.conversation_id=e.conversation_id AND p.event_id=e.event_id)))),
              hit(conversation_id,event_id) AS (
                SELECT * FROM direct UNION ALL
                SELECT e.conversation_id,e.event_id FROM app.session_event e
                WHERE e.conversation_id=ANY($1) AND e.kind IN ('summary','handover')
                  AND coalesce(e.payload->>'history_through','0')='0'
                  AND NOT EXISTS(SELECT FROM direct d WHERE d.conversation_id=e.conversation_id)),
              descendants(conversation_id,event_id) AS (
                SELECT conversation_id,event_id FROM hit UNION
                SELECT e.conversation_id,e.event_id FROM app.session_event e JOIN descendants d
                  ON d.conversation_id=e.conversation_id AND d.event_id=e.parent_id),
              changed AS (
                UPDATE app.session_event e SET source_ref=NULL,work_tokens=0,kind='redaction',payload=jsonb_build_object('event_ids',jsonb_build_array(e.event_id),
                  'reason',CASE WHEN $4 OR kind IN ('excerpt','handover','summary','tool_request','tool_result') THEN 'deleted' ELSE 'forgotten' END,'privacy_epoch',$5::bigint)
                WHERE e.conversation_id=ANY($1) AND (
                    (e.conversation_id,e.event_id) IN (SELECT * FROM hit)
                    OR (e.kind IN ('summary','handover') AND (e.conversation_id,e.event_id) IN (SELECT * FROM descendants))
                    OR (e.kind='excerpt' AND (e.conversation_id,e.payload->>'target_id') IN (SELECT * FROM descendants)))
                RETURNING conversation_id,event_id,seq)
              SELECT changed.conversation_id,array_agg(changed.event_id ORDER BY changed.seq)
                FROM changed GROUP BY changed.conversation_id ORDER BY changed.conversation_id",
              &conversations,&refs,&tasks,delete,epoch);
            exec!(self,"UPDATE app.session_checkpoint SET privacy_epoch=$2,summary_id=NULL,first_kept=0,
              pending_input_ids=ARRAY(SELECT unnest(pending_input_ids) EXCEPT SELECT id FROM app.conversation_inputs WHERE task_id=ANY($3))
              WHERE conversation_id=ANY($1)",&conversations,epoch,&tasks);
            exec!(self,"DELETE FROM app.pending_tool p USING app.session_event e WHERE p.conversation_id=e.conversation_id AND p.event_id=e.event_id
              AND e.kind='redaction' AND p.conversation_id=ANY($1)",&conversations);
            // Overwriting content protects storage. The independent withdrawal
            // also records when the change happened relative to an old run.
            // The conversation row was locked above, before reading through.
            for (conv, targets) in batches {
                let redaction = id();
                let (through, parent, branch): (i64, String, String) = get!(
                    self,
                    "SELECT through,branch_head,branch_id FROM app.session_checkpoint
                  WHERE conversation_id=$1 ORDER BY through DESC LIMIT 1 FOR UPDATE",
                    &conv
                )
                .ok_or(CoreError::Invalid)?;
                let next = through.checked_add(1).ok_or(CoreError::Invalid)?;
                exec!(self,"INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms)
                  VALUES(app.current_wid(),$1,$2,$3,$4,1,'redaction',$5,$6)",&conv,next,&redaction,&parent,
                  json!({"event_ids":targets,"privacy_epoch":epoch,"reason":if delete{"deleted"}else{"forgotten"}}),now());
                exec!(self,"INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,model,pending_input_ids,privacy_epoch,branch_id)
                  SELECT wid,conversation_id,$3,$4,model,pending_input_ids,privacy_epoch,branch_id
                  FROM app.session_checkpoint WHERE conversation_id=$1 AND through=$2",&conv,through,next,&redaction);
                exec!(
                    self,
                    "UPDATE app.pending_tool SET through=$3 WHERE conversation_id=$1 AND through=$2",
                    &conv,
                    through,
                    next
                );
                exec!(
                    self,
                    "UPDATE app.session_branch SET head_id=$3 WHERE conversation_id=$1 AND branch_id=$2",
                    &conv,
                    &branch,
                    &redaction
                );
                exec!(
                    self,
                    "UPDATE app.maintenance_runs SET status='interrupted',ended_at=$2 WHERE conversation_id=$1 AND status='active'",
                    &conv,
                    now()
                );
                exec!(
                    self,
                    "DELETE FROM app.run_lease WHERE conversation_id=$1 AND task_id IS NULL",
                    &conv
                );
            }
            exec!(
                self,
                "DELETE FROM app.context_checkpoints WHERE conversation_id=ANY($1)",
                &conversations
            );
            // A missing source is not evidence that a preparation is safe.
            // Discard even when no surviving event still names the message.
            exec!(
                self,
                "DELETE FROM app.conversation_handovers WHERE conversation_id=ANY($1)",
                &conversations
            );
            let in_flight: Vec<(String,)> = rows!(
                self,
                "SELECT id FROM app.tasks WHERE conversation_id=ANY($1) AND ended_at IS NULL",
                &conversations
            );
            self.stop_tasks(
                &in_flight.into_iter().map(|r| r.0).collect::<Vec<_>>(),
                "会话内容已撤回",
                hooks,
            )
            .await?;
        }
        let job = id();
        exec!(self,"INSERT INTO app.message_deletion_jobs(wid,id,bot_id,message_ids,created_at,completed_at)
          VALUES(app.current_wid(),$1,$2,$3,$4,$4)",&job,bot,json!(originals).to_string(),now());
        Ok(json!({"ok":true,"jobId":job}))
    }
}

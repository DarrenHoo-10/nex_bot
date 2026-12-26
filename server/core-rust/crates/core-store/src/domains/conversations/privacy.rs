use super::*;

impl PgWrite {
    pub async fn delete_topic(&mut self, bot: &str, conv: &str, hooks: &Services) -> Result<Value> {
        self.lock_inbox(bot).await?;
        let state:Option<(String,)>=get!(self,"SELECT c.status FROM app.conversations c JOIN app.agent_topics p ON p.conversation_id=c.id
            WHERE c.id=$1 AND p.bot_id=$2 FOR UPDATE OF c",conv,bot);
        let (status,) = state.ok_or_else(|| error(404, "话题不存在"))?;
        if status != "deleted" {
            self.stop_chat(bot, Some(conv), None, hooks).await?;
            let ids: Vec<String> = val!(
                self,
                "SELECT ARRAY(SELECT id FROM app.message WHERE conversation_id=$1 AND bot_id=$2)",
                conv,
                bot
            );
            self.revoke_chat(bot, &ids, false, hooks).await?;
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
        self.lock_inbox(bot).await?;
        let selected: Vec<(String, Option<String>)> = rows!(
            self,
            "SELECT id,task_id FROM app.message WHERE bot_id=$1 AND id=ANY($2)
            AND deleted_ms IS NULL AND ($3 OR content<>'[已遗忘]') ORDER BY seq FOR UPDATE",
            bot,
            requested,
            delete
        );
        if selected.is_empty() {
            return Ok(json!({"ok":true}));
        }
        let originals: Vec<_> = selected.iter().map(|r| r.0.clone()).collect();
        let tasks: Vec<_> = selected.into_iter().filter_map(|r| r.1).collect();
        self.stop_tasks(&tasks, "消息已撤回", hooks).await?;
        let revoked:Vec<(String,String)>=rows!(self,"WITH RECURSIVE erased(id) AS (
              SELECT id FROM app.message WHERE id=ANY($1) OR task_id=ANY($2)
              UNION SELECT c.copy FROM app.chat_copies c JOIN erased e ON e.id=c.original)
            UPDATE app.message SET content='[已遗忘]',deleted_ms=CASE WHEN $3 AND id=ANY($1) THEN $4 ELSE deleted_ms END
            WHERE id IN (SELECT id FROM erased) RETURNING id,bot_id",&originals,&tasks,delete,now());
        let mut scope = std::collections::BTreeMap::<String, Vec<String>>::new();
        for (id, bot) in revoked {
            scope.entry(bot).or_default().push(id);
        }
        let ids: Vec<_> = scope.values().flatten().cloned().collect();
        for (owner, messages) in &scope {
            hooks
                .change(
                    self,
                    Change::RevokeMessages {
                        bot: owner,
                        ids: messages,
                        tasks: &tasks,
                    },
                )
                .await?;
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
        // Locate old projection inputs even when they predate task provenance.
        // A legacy assistant reply with no attribution cannot be certified.
        let refs: Vec<_> = ids
            .iter()
            .flat_map(|id| [id.to_owned(), format!("message:{id}")])
            .collect();
        let affected:Vec<(String,)>=rows!(self,"WITH affected AS (
             SELECT conversation_id FROM app.tasks WHERE id=ANY($1)
             UNION SELECT conversation_id FROM app.session_event WHERE source_ref=ANY($2)
             UNION SELECT conversation_id FROM app.message WHERE id=ANY($3))
           SELECT id FROM app.conversations WHERE id IN (SELECT conversation_id FROM affected) ORDER BY id FOR UPDATE",&tasks,&refs,&ids);
        let conversations: Vec<_> = affected.into_iter().map(|r| r.0).collect();
        if !conversations.is_empty() {
            let epoch: i64 = val!(self, "SELECT privacy_epoch+1 FROM app.sync_head");
            exec!(self,"UPDATE app.session_event e SET source_ref=NULL,work_tokens=0,kind='redaction',payload=jsonb_build_object('event_ids',jsonb_build_array(e.event_id),
                'reason',CASE WHEN $4 OR kind IN ('excerpt','handover','summary','tool_request','tool_result') THEN 'deleted' ELSE 'forgotten' END,'privacy_epoch',$5::bigint)
              WHERE e.conversation_id=ANY($1) AND kind NOT IN ('session_start','branch','redaction') AND (
                source_ref=ANY($2) OR kind IN ('excerpt','summary','handover') OR event_id IN (SELECT id FROM app.conversation_inputs WHERE task_id=ANY($3))
                OR EXISTS(SELECT FROM app.chat_provenance p WHERE p.conversation_id=e.conversation_id AND p.event_id=e.event_id AND p.task_id=ANY($3))
                OR (kind IN ('assistant','tool_request','tool_result') AND NOT EXISTS(SELECT FROM app.chat_provenance p WHERE p.conversation_id=e.conversation_id AND p.event_id=e.event_id)))",
                &conversations,&refs,&tasks,delete,epoch);
            exec!(self,"UPDATE app.session_checkpoint SET privacy_epoch=$2,summary_id=NULL,first_kept=0,
              pending_input_ids=ARRAY(SELECT unnest(pending_input_ids) EXCEPT SELECT id FROM app.conversation_inputs WHERE task_id=ANY($3))
              WHERE conversation_id=ANY($1)",&conversations,epoch,&tasks);
            exec!(self,"DELETE FROM app.pending_tool p USING app.session_event e WHERE p.conversation_id=e.conversation_id AND p.event_id=e.event_id
              AND e.kind='redaction' AND p.conversation_id=ANY($1)",&conversations);
            exec!(
                self,
                "DELETE FROM app.context_checkpoints WHERE conversation_id=ANY($1)",
                &conversations
            );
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

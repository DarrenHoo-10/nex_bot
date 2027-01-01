use super::*;
use crate::domains::conversations::Services;
mod completion;
use completion::{Completion, RetryWindow};

impl<M: Send> crate::postgres::PgTx<M> {
    /// Only the owner's chat or its named topic may receive live SSE.
    pub async fn stream_topic(&mut self, task: &str) -> Result<Option<bool>> {
        let caller = self.tool_caller(task).await?;
        let visible = caller.role == catalog::Origin::Owner
            && (caller.source.owner()
                || caller.topic.is_some()
                    && matches!(
                        caller.source,
                        source::Source::PublicTopic
                            | source::Source::ChannelOwner
                            | source::Source::ChannelOther
                    ));
        Ok(visible.then_some(caller.topic.is_some()))
    }

    /// Returns the active `delivery_run` ID recorded on an executing tool call.
    pub async fn tool_call_run_id(&mut self, call_id: &str) -> Result<Option<String>> {
        let row: Option<(Option<String>,)> = get!(
            self,
            "SELECT delivery_run FROM app.tool_calls WHERE id=$1",
            call_id
        );
        Ok(row.and_then(|(run_id,)| run_id))
    }
}

impl PgRead {
    pub async fn parkable(&mut self, run: &Run) -> Result<bool> {
        Ok(val!(self,"SELECT EXISTS(SELECT FROM app.tool_calls WHERE task_id=$1 AND status='awaiting_approval')
          AND NOT EXISTS(SELECT FROM app.pending_tool p JOIN app.run_lease l ON l.conversation_id=p.conversation_id AND l.through=p.through
           LEFT JOIN app.tool_calls c ON c.id=p.call_id WHERE l.run_id=$2 AND (c.status IS NULL OR c.status IN ('ready','proposed','executing')))",&run.task,&run.id))
    }
}
impl PgWrite {
    pub async fn control_task(&mut self, task: &str, resume: bool, hooks: &Services) -> Result<()> {
        let row: Option<(String, String)> = get!(
            self,
            "SELECT bot_id,owner_user_id FROM app.tasks WHERE id=$1",
            task
        );
        if let Some((bot, owner)) = row {
            if !matches!(self.context().principal(),Principal::User(id) if id==&owner) {
                return Err(CoreError::Forbidden);
            }
            if resume && self.retired_task(task).await? {
                return Err(CoreError::Forbidden);
            }
            self.authorize_inbox(&bot).await?;
            if !resume {
                self.stop_tasks(&[task.into()], "用户取消", hooks).await?;
                self.notify_on_commit("runtime.stop");
                return Ok(());
            }
            if exec!(
                self,
                "UPDATE app.tasks SET status='queued',version=version+1 WHERE id=$1 AND status='paused'",
                task
            ) == 1
            {
                self.notify_on_commit(DISPATCH);
                return Ok(());
            }
        }
        if resume {
            return Err(invalid("该任务不可继续"));
        }
        Ok(())
    }

    /// Reap abandoned leases even when the workspace owner itself stayed up.
    /// Expiry closes the selected generation only, even on a late retry.
    pub async fn reap_expired_runs(&mut self, ports: &Ports) -> Result<BatchProgress> {
        if self.batch_full() {
            return Ok(BatchProgress::new(true));
        }
        // Cancellation revokes the generation before releasing the lease.
        // Leave those leases to drain_stops, not the live-run fence check.
        type Expired = (
            String,
            i64,
            Option<String>,
            String,
            String,
            String,
            i64,
            i64,
            Option<String>,
        );
        let expired:Vec<Expired>=rows!(self,"SELECT l.run_id,l.generation,l.task_id,c.bot_id,l.conversation_id,l.runtime_id,l.deadline_ms,l.through,l.completion_code
          FROM app.run_lease l JOIN app.conversations c ON c.id=l.conversation_id
          JOIN app.bots b ON b.id=c.bot_id AND b.owner_user_id=c.owner_user_id AND b.status<>'deleted'
          WHERE l.owner_epoch=$1 AND l.deadline_ms<=$2
          AND c.status='open' AND (
             (l.task_id IS NULL AND EXISTS(SELECT FROM app.maintenance_runs WHERE id=l.run_id AND status='active'))
             OR EXISTS(SELECT FROM app.tasks t WHERE t.id=l.task_id AND t.status='running' AND t.run_generation=l.generation AND t.ended_at IS NULL
             AND t.conversation_id=c.id AND t.bot_id=c.bot_id AND t.owner_user_id=c.owner_user_id
             AND NOT EXISTS(SELECT FROM app.memory_pending_targets p WHERE p.kind='tasks' AND p.target_id=t.id)
             AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.id)))
          AND NOT EXISTS(SELECT FROM app.runtime_batch_retry b WHERE b.kind='expire' AND b.item=l.run_id AND b.next_ms>$2)
          ORDER BY c.bot_id,l.conversation_id LIMIT 8",number(self.fence().epoch())?,now());
        let mut batch = BatchProgress::new(expired.len() == 8);
        for (id, generation, task, bot, conversation, runtime, deadline, through, completion) in
            expired
        {
            if self.batch_full() {
                batch.more = true;
                break;
            }
            let run = Run {
                id,
                generation,
                task,
                bot,
                conversation,
                runtime,
                deadline,
                through,
            };
            self.begin_item().await?;
            // A lease deadline is not a user cancellation. A model may have
            // completed (and billed) even if its usage could not be recorded.
            let result = self
                .apply_completion(&run, completion.as_deref(), ports)
                .await;
            batch.record(
                self.finish_runtime_item("expire", &run.id, now(), result.map(|_| true))
                    .await?,
            );
        }
        Ok(batch)
    }

    /// Complete a persisted manual stop before any rescheduling. A late
    /// result cannot match the generation increment performed by D07.
    pub async fn drain_stops(&mut self, ports: &Ports) -> Result<BatchProgress> {
        if self.batch_full() {
            return Ok(BatchProgress::new(true));
        }
        // Do not claim a whole page. Other workers can settle unrelated
        // tasks while the callbacks for this page run.
        let mut jobs: Vec<(String,String,i64)> = rows!(
            self,
            "SELECT t.id,t.bot_id,t.run_generation FROM app.tasks t WHERE t.status='cancelling' AND t.ended_at IS NULL
               AND NOT EXISTS(SELECT FROM app.runtime_batch_retry b WHERE b.kind='stop' AND b.item=t.id AND b.next_ms>$1)
               ORDER BY t.created_at,t.legacy_seq LIMIT 32",now()
        );
        jobs.sort_by(|a, b| a.1.cmp(&b.1));
        let mut batch = BatchProgress::new(jobs.len() == 32);
        for (task, bot, generation) in &jobs {
            if self.batch_full() {
                batch.more = true;
                break;
            }
            self.begin_item().await?;
            let result = self.finalize_stop(task, bot, *generation, ports).await;
            batch.record(
                self.finish_runtime_item("stop", task, now(), result.map(|_| true))
                    .await?,
            );
        }
        Ok(batch)
    }
    async fn finalize_stop(
        &mut self,
        task: &str,
        bot: &str,
        generation: i64,
        ports: &Ports,
    ) -> Result<()> {
        // Clear only this task's slot. The per-item savepoint rolls back
        // both changes if the callback fails.
        exec!(
            self,
            "UPDATE app.inbox SET active_task_id=NULL WHERE bot_id=$1 AND active_task_id=$2 AND EXISTS(SELECT FROM app.tasks WHERE id=$2 AND status='cancelling' AND run_generation=$3 AND ended_at IS NULL)",
            bot,
            task,
            generation
        );
        let ended = now();
        if exec!(
            self,
            "UPDATE app.tasks SET status='cancelled',ended_at=$2,version=version+1
             WHERE id=$1 AND status='cancelling' AND run_generation=$3 AND ended_at IS NULL",
            task,
            ended,
            generation
        ) != 1
        {
            // Another worker already completed it. Never repeat its callbacks.
            return Ok(());
        }
        exec!(
            self,
            "UPDATE app.task_runs SET status='interrupted',ended_at=$2 WHERE task_id=$1 AND ended_at IS NULL",
            task,
            ended
        );
        exec!(self, "WITH released AS (DELETE FROM app.run_lease WHERE task_id=$1 RETURNING run_id)
            DELETE FROM app.runtime_batch_retry b USING released r WHERE b.kind='expire' AND b.item=r.run_id", task);
        self.clear_task_pending(task).await?;
        exec!(self,"INSERT INTO app.audit_records(wid,id,workspace_id,actor_user_id,action,entity_type,entity_id,details_json,created_at)
                SELECT wid,gen_random_uuid()::text,workspace_id,NULL,'tool.closed_unknown','tool_call',id,
                jsonb_build_object('reason','task_cancelled')::text,$2 FROM app.tool_calls
                WHERE task_id=$1 AND status='unknown'",task,now());
        ports.ended(self, task, "cancelled").await?;
        self.notify_on_commit(DUE);
        Ok(())
    }

    async fn clear_task_pending(&mut self, task: &str) -> Result<()> {
        // Preserve unknown external evidence for a late matching receipt.
        // A terminal task cannot consume another result. Its pending IDs
        // would otherwise be looked up under the *next* task forever.
        exec!(
            self,
            "UPDATE app.runtime_deliveries d SET status='blocked'
            FROM app.tool_calls c WHERE c.task_id=$1 AND d.status='pending'
            AND (d.wid,d.tool_call_id,d.runtime_session_id,d.conversation_id) =
                (c.wid,c.id,c.runtime_session_id,c.conversation_id)",
            task
        );
        exec!(self,"DELETE FROM app.pending_tool p WHERE p.conversation_id=(SELECT conversation_id FROM app.tasks WHERE id=$1) AND EXISTS (
                SELECT FROM app.runtime_proposal r WHERE r.conversation_id=p.conversation_id AND r.call_id=p.call_id AND r.task_id=$1
                UNION ALL SELECT FROM app.tool_calls c WHERE c.conversation_id=p.conversation_id AND c.id=p.call_id AND c.task_id=$1
                UNION ALL SELECT FROM app.chat_provenance c WHERE c.conversation_id=p.conversation_id AND c.event_id=p.event_id AND c.task_id=$1)",task);
        Ok(())
    }

    // An older failed task could leave a proposal on the latest checkpoint.
    // Close only an interrupted owner task with no invocation of its own.
    // An ambiguous tool/model result must retain its normal receipt path.
    async fn close_empty_reconciliations(&mut self, ports: &Ports) -> Result<()> {
        let tasks: Vec<String> = sqlx::query_scalar(
            "UPDATE app.tasks t SET status='failed',ended_at=$1,version=t.version+1,
             result_summary='任务已中断，未执行模型或工具调用。'
             WHERE t.wid=app.current_wid() AND t.status='needs_reconciliation' AND t.ended_at IS NULL
             AND t.run_generation=1
             AND EXISTS (SELECT FROM app.agent_task_links a
                         WHERE a.wid=t.wid AND a.task_id=t.id AND a.origin='owner')
             AND EXISTS (SELECT FROM app.task_runs r WHERE r.wid=t.wid AND r.task_id=t.id
                         AND r.run_no=t.run_generation AND r.status='interrupted' AND r.ended_at IS NOT NULL)
             AND NOT EXISTS (SELECT FROM app.run_lease l WHERE l.wid=t.wid AND l.conversation_id=t.conversation_id)
             AND NOT EXISTS (SELECT FROM app.tasks n WHERE n.wid=t.wid AND n.conversation_id=t.conversation_id
                             AND n.id<>t.id AND (n.ended_at IS NULL OR n.created_at>=t.created_at))
             AND NOT EXISTS (SELECT FROM app.runtime_proposal r WHERE r.wid=t.wid AND r.task_id=t.id)
             AND NOT EXISTS (SELECT FROM app.tool_calls c WHERE c.wid=t.wid
                            AND (c.task_id=t.id OR (c.conversation_id=t.conversation_id
                                AND c.status IN ('unknown','executing','awaiting_approval'))))
             AND NOT EXISTS (SELECT FROM app.runtime_deliveries d WHERE d.wid=t.wid
                            AND d.conversation_id=t.conversation_id AND d.status='pending')
             AND NOT EXISTS (SELECT FROM app.task_runs r JOIN app.model_invocations m
                              ON m.wid=r.wid AND m.run_id=r.id WHERE r.wid=t.wid AND r.task_id=t.id)
             AND EXISTS (
                SELECT FROM app.pending_tool p
                JOIN app.runtime_proposal r ON r.wid=p.wid AND r.conversation_id=p.conversation_id
                    AND r.call_id=p.call_id AND r.event_id=p.event_id
                JOIN app.tasks prev ON prev.wid=r.wid AND prev.id=r.task_id AND prev.conversation_id=p.conversation_id
                WHERE p.wid=t.wid AND p.conversation_id=t.conversation_id
                  AND p.through=(SELECT max(through) FROM app.session_checkpoint cp WHERE cp.wid=p.wid AND cp.conversation_id=p.conversation_id)
                  AND prev.status='failed' AND prev.ended_at<t.created_at
                  AND NOT EXISTS (SELECT FROM app.tool_calls c WHERE c.wid=p.wid AND c.id=p.call_id)
                  AND NOT EXISTS (SELECT FROM app.pending_tool p2 WHERE p2.wid=p.wid
                                  AND p2.conversation_id=p.conversation_id AND p2.call_id<>p.call_id))
             RETURNING t.id"
        )
        .bind(now())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for id in tasks {
            // Recheck the exact stale checkpoint and preserve any evidence of
            // real calls, pending deliveries or a newer lease. This runs
            // before admitting work, in the same transaction as the close.
            exec!(self,"DELETE FROM app.pending_tool p USING app.tasks t, app.runtime_proposal r, app.tasks prev
                WHERE t.wid=app.current_wid() AND t.id=$1 AND t.status='failed'
                  AND (p.wid,p.conversation_id)=(t.wid,t.conversation_id)
                  AND (r.wid,r.conversation_id,r.call_id,r.event_id)=(p.wid,p.conversation_id,p.call_id,p.event_id)
                  AND (prev.wid,prev.conversation_id,prev.id)=(r.wid,r.conversation_id,r.task_id)
                  AND prev.status='failed' AND prev.ended_at<t.created_at
                  AND p.through=(SELECT max(through) FROM app.session_checkpoint cp WHERE cp.wid=p.wid AND cp.conversation_id=p.conversation_id)
                  AND NOT EXISTS(SELECT FROM app.tool_calls c WHERE c.wid=p.wid AND c.id=p.call_id)
                  AND NOT EXISTS(SELECT FROM app.run_lease l WHERE l.wid=p.wid AND l.conversation_id=p.conversation_id)
                  AND NOT EXISTS(SELECT FROM app.runtime_deliveries d WHERE d.wid=p.wid AND d.conversation_id=p.conversation_id AND d.status='pending')
                  AND NOT EXISTS(SELECT FROM app.pending_tool x WHERE x.wid=p.wid AND x.conversation_id=p.conversation_id AND x.call_id<>p.call_id)",&id);
            self.on_terminated(&id, "failed", ports).await?;
        }
        Ok(())
    }

    /// Called once on boot before any work is admitted. A claimed effect can
    /// return to ready, but a sending mutation is never inferred safe from EOF.
    pub async fn recover_runs(&mut self, ports: &Ports) -> Result<()> {
        self.invalidate_runtime();
        self.recover_effects().await?;
        let at = now();
        let pending = self.recover_completions(at).await?;
        self.close_empty_reconciliations(ports).await?;
        exec!(
            self,
            "UPDATE app.model_invocations SET status='unknown',finished_at=$1 WHERE status='in_flight'",
            at
        );
        // A cancelled generation is already fenced. Only the bounded stop
        // batch below may touch its run and lease, even during recovery.
        exec!(
            self,
            "UPDATE app.task_runs r SET status='interrupted',ended_at=$1 WHERE r.ended_at IS NULL
             AND NOT EXISTS(SELECT FROM app.tasks t WHERE t.id=r.task_id AND t.status='cancelling')
             AND NOT EXISTS(SELECT FROM app.run_lease l WHERE l.run_id=r.id AND l.completion_code IS NOT NULL)",
            at
        );
        exec!(
            self,
            "UPDATE app.maintenance_runs m SET status='interrupted',ended_at=$1 WHERE status='active'
             AND NOT EXISTS(SELECT FROM app.run_lease l WHERE l.run_id=m.id AND l.completion_code IS NOT NULL)",
            at
        );
        exec!(
            self,
            "DELETE FROM app.run_lease l WHERE l.completion_code IS NULL AND NOT EXISTS(
             SELECT FROM app.tasks t WHERE t.id=l.task_id AND t.status='cancelling')"
        );
        exec!(
            self,
            "UPDATE app.tool_calls SET status='unknown',version=version+1 WHERE status='executing'"
        );
        exec!(self,"UPDATE app.tasks t SET status=CASE WHEN EXISTS(SELECT FROM app.tool_calls c WHERE c.task_id=t.id AND c.status='unknown') THEN 'needs_reconciliation'
           WHEN EXISTS(SELECT FROM app.tool_calls c WHERE c.task_id=t.id AND c.status='awaiting_approval') THEN 'awaiting_approval' ELSE 'queued' END,
           run_generation=greatest(run_generation,coalesce((SELECT run_no FROM app.task_runs WHERE task_id=t.id ORDER BY run_no DESC LIMIT 1),0))+1,
           version=version+1 WHERE status IN ('running','paused','queued')
           AND NOT EXISTS(SELECT FROM app.run_lease l WHERE l.task_id=t.id AND l.generation=t.run_generation AND l.completion_code IS NOT NULL)");
        exec!(self,"INSERT INTO app.chat_dispatch(wid,task_id,selection,due_ms) SELECT wid,id,'{}',$1 FROM app.tasks
             WHERE ended_at IS NULL AND status<>'cancelling' ON CONFLICT(wid,task_id) DO UPDATE SET stream_text=''",at);
        // A migrated workspace has no due rows yet. Re-arm idle owner
        // sessions in the same order as the old startup timer, without
        // fetching any event payloads or overriding an existing backoff.
        exec!(self,"INSERT INTO app.runtime_maintenance_due(wid,conversation_id,due_ms,reason,estimate)
         SELECT app.current_wid(),c.id,greatest(last.ended_at+3000000,$1::bigint+15000+
             (row_number() OVER(ORDER BY last.ended_at DESC,c.id)-1)*30000),'digest',0
         FROM app.conversations c JOIN LATERAL (
             SELECT id,status,ended_at FROM app.tasks WHERE conversation_id=c.id ORDER BY created_at DESC,legacy_seq DESC LIMIT 1
         ) last ON last.status='succeeded' AND last.ended_at >= $2
         JOIN app.agent_task_links a ON a.task_id=last.id AND a.origin='owner'
         WHERE c.status='open' AND EXISTS(SELECT FROM app.runtime_sessions r WHERE r.conversation_id=c.id AND r.status='active')
          AND NOT EXISTS(SELECT FROM app.runtime_maintenance_due WHERE conversation_id=c.id)
          AND NOT EXISTS(SELECT FROM app.agent_topic_children WHERE conversation_id=c.id)
          AND NOT EXISTS(SELECT FROM app.tasks WHERE conversation_id=c.id AND ended_at IS NULL)
         ON CONFLICT DO NOTHING",at,at.saturating_sub(3 * DAY));
        self.drain_stops(ports).await?;
        if pending {
            self.notify_on_commit("runtime.stop");
        }
        self.notify_on_commit(MAINTAIN);
        self.notify_on_commit(DISPATCH);
        self.notify_on_commit(TOOLS);
        Ok(())
    }

    /// The stream is a disposable preview. A restart discards both the saved
    /// prefix and the unsaved tail; the next generation starts at offset zero
    /// from its durable checkpoint. No preview can become a reply on its own.
    pub async fn append_stream_batch(
        &mut self,
        run: &Run,
        saved_bytes: i64,
        text: &str,
    ) -> Result<()> {
        let task = run.task.as_ref().ok_or(CoreError::Forbidden)?;
        if saved_bytes < 0 || text.is_empty() {
            return Err(CoreError::Invalid);
        }
        let epoch = number(self.fence().epoch())?;
        if exec!(
            self,
            "UPDATE app.chat_dispatch d SET stream_text=d.stream_text || $3
            WHERE d.task_id=$1 AND octet_length(d.stream_text)=$2::bigint
            AND EXISTS(SELECT FROM app.run_lease l JOIN app.tasks t ON t.id=l.task_id
              WHERE l.task_id=d.task_id AND l.run_id=$4 AND l.generation=$5 AND l.owner_epoch=$6
              AND t.run_generation=l.generation AND t.status='running' AND t.ended_at IS NULL)",
            task,
            saved_bytes,
            text,
            &run.id,
            run.generation,
            epoch
        ) != 1
        {
            return Err(CoreError::StaleFence);
        }
        // Stop, recovery and close clear this same dispatch row. If the
        // UPDATE waited on one, its subquery may still have seen the old
        // statement snapshot (even with an identical empty prefix). Check
        // again in a fresh snapshot before allowing this transaction out.
        if let Err(error) = self.assert_run(run).await {
            // Even a caller that catches the error must not commit the append.
            self.check_before_commit(std::sync::Arc::new(|| Err(CoreError::StaleFence)));
            return Err(error);
        }
        self.notify_on_commit("runtime.delta");
        Ok(())
    }

    pub async fn finish_run(
        &mut self,
        run: &Run,
        output: &[Content],
        ports: &Ports,
    ) -> Result<i64> {
        self.finish_run_with_details(run, output, None, None, None, None, ports)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn finish_run_with_details(
        &mut self,
        run: &Run,
        output: &[Content],
        maintenance_outcome: Option<&MaintenanceOutcome>,
        context_estimate: Option<u64>,
        context_window: Option<u32>,
        prepared_deferred_reason: Option<&str>,
        ports: &Ports,
    ) -> Result<i64> {
        let through = self.assert_run(run).await?;
        if let Some(task) = &run.task {
            let unresolved:bool=val!(self,"SELECT EXISTS(SELECT FROM app.pending_tool WHERE conversation_id=$1 AND through=$2) OR
                 EXISTS(SELECT FROM app.model_invocations WHERE run_id=$3 AND status='in_flight')",&run.conversation,through,&run.id);
            if unresolved {
                return Err(CoreError::Conflict);
            }
            let text = output
                .iter()
                .filter_map(|p| {
                    if let Content::Text { text } = p {
                        Some(&**text)
                    } else {
                        None
                    }
                })
                .collect::<String>();
            let text = ports.visible(self, run, &text).await?;
            self.publish_result(run, task, "answer", &text).await?;
            // Same-turn lock-free sync of explicit verified owner constraints (zero extra LLM calls).
            // Invalidates stale prepared handovers immediately if any rule is added/superseded/revoked.
            let _ = self
                .sync_explicit_user_constraints(&run.bot, &run.conversation, task)
                .await?;
            if let Some(reason) = prepared_deferred_reason.and_then(|raw| {
                let cleaned: String = raw
                    .trim()
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                    .take(64)
                    .collect();
                (!cleaned.is_empty()).then_some(cleaned)
            }) {
                self.audit_run(
                    "compaction.defer",
                    "conversation",
                    &run.conversation,
                    json!({ "reason": reason }),
                )
                .await?;
                let conv_hash = core_domain::access::RequestHash::of(run.conversation.as_bytes());
                eprintln!(
                    "D08 compaction_defer conv_hash={:02x?} reason={reason}",
                    &conv_hash.bytes()[..6]
                );
            }
            // A steering input advances task.version before adding deliveries.
            // Re-read on a lost race so an accepted input is never stranded on
            // a succeeded task. Only the winning transition runs callbacks.
            loop {
                let (version, again): (i64,bool) = get!(self,"SELECT t.version,EXISTS(
                  SELECT FROM app.runtime_input_deliveries d JOIN app.conversation_inputs i ON i.id=d.input_id
                  WHERE i.task_id=t.id AND i.status='accepted' AND d.status IN ('pending','applied'))
                  FROM app.tasks t WHERE t.id=$1 AND t.status='running' AND t.run_generation=$2 AND t.ended_at IS NULL",
                  task,run.generation).ok_or(CoreError::StaleFence)?;
                if exec!(self,"UPDATE app.tasks SET status=CASE WHEN $4 THEN 'queued' ELSE 'succeeded' END,
                  ended_at=CASE WHEN $4 THEN NULL ELSE $5::bigint END,
                  result_summary=CASE WHEN $4 THEN result_summary ELSE $6 END,version=version+1
                  WHERE id=$1 AND run_generation=$2 AND version=$3 AND status='running' AND ended_at IS NULL",
                  task,run.generation,version,again,now(),&text) != 1 {
                    continue;
                }
                if again {
                    self.notify_on_commit(DISPATCH);
                } else {
                    self.on_terminated(task, "succeeded", ports).await?;
                    self.schedule_maintenance_with_pressure(
                        &run.conversation,
                        Some(&run.id),
                        context_estimate,
                        context_window,
                    )
                    .await?;
                }
                break;
            }
            self.close_run(run, "ended").await?;
        } else {
            self.close_maintenance_run(run, maintenance_outcome).await?;
        }
        Ok(through)
    }

    async fn publish_result(
        &mut self,
        run: &Run,
        task: &str,
        kind: &str,
        content: &str,
    ) -> Result<()> {
        if content.is_empty() {
            return Ok(());
        }
        let source = format!("{kind}:{}", run.id);
        let role = if kind == "answer" {
            "assistant"
        } else {
            "system"
        };
        exec!(self,"INSERT INTO app.transcript(wid,id,conversation_id,task_id,role,content,source_key,created_at,stream_progress)
            SELECT wid,$1,$2,$3,$4,$5,$6,$7,nullif(stream_text,'') FROM app.chat_dispatch WHERE task_id=$3 ON CONFLICT DO NOTHING",
            id(),&run.conversation,task,role,content,&source,now());
        let direct: bool = val!(
            self,
            "SELECT EXISTS(SELECT FROM app.agent_task_links WHERE task_id=$1 AND origin='owner') OR
             EXISTS(SELECT FROM app.message WHERE task_id=$1 AND role='user' AND sender_bot_id IS NOT NULL AND deleted_ms IS NULL)",
            task
        );
        if direct {
            self.publish_chat_at(
                Publication {
                    bot: &run.bot,
                    role,
                    kind: if kind == "answer" { "message" } else { "error" },
                    content,
                    source: &source,
                    task: Some(task),
                    conversation: Some(&run.conversation),
                    sender: None,
                },
                run.generation,
            )
            .await?;
        }
        Ok(())
    }
    async fn transition_run_task(
        &mut self,
        task: &str,
        generation: i64,
        status: &str,
        summary: Option<&str>,
    ) -> Result<()> {
        if exec!(self,"UPDATE app.tasks SET status=$3,result_summary=coalesce($4,result_summary),version=version+1
            WHERE id=$1 AND run_generation=$2 AND status='running' AND ended_at IS NULL",
            task,generation,status,summary) != 1 { return Err(CoreError::StaleFence); }
        Ok(())
    }
    async fn terminate_task(
        &mut self,
        task: &str,
        generation: i64,
        status: &str,
        text: &str,
        ports: &Ports,
    ) -> Result<()> {
        let changed = exec!(
            self,
            "UPDATE app.tasks SET status=$2,ended_at=$3,result_summary=$4,version=version+1 WHERE id=$1 AND ended_at IS NULL AND run_generation=$5 AND status='running'",
            task,
            status,
            now(),
            text,
            generation
        );
        if changed != 1 {
            return Err(CoreError::StaleFence);
        }
        self.on_terminated(task, status, ports).await
    }

    async fn on_terminated(&mut self, task: &str, status: &str, ports: &Ports) -> Result<()> {
        exec!(
            self,
            "UPDATE app.inbox SET active_task_id=NULL WHERE active_task_id=$1",
            task
        );
        ports.ended(self, task, status).await?;
        self.notify_on_commit(DUE);
        Ok(())
    }
    async fn close_maintenance_run(
        &mut self,
        run: &Run,
        outcome: Option<&MaintenanceOutcome>,
    ) -> Result<()> {
        let at = now();
        let kind = outcome
            .map(|o| o.status)
            .unwrap_or(MaintenanceOutcomeKind::Succeeded);
        let err_class = outcome
            .and_then(|o| o.error_class.as_deref())
            .map(|s| &s[..s.len().min(64)]);
        let batch_in = outcome
            .and_then(|o| o.batch_input_tokens)
            .and_then(|v| i64::try_from(v).ok());
        let batch_out = outcome
            .and_then(|o| o.batch_output_tokens)
            .and_then(|v| i64::try_from(v).ok());
        let saved = outcome
            .and_then(|o| o.saved_tokens)
            .and_then(|v| i64::try_from(v).ok());
        let has_more = outcome.is_some_and(|o| o.has_more);

        // Enforce bounded retry via shared compaction cooldown so failures never loop infinitely.
        let mut effective_kind = kind;
        let mut retry_at: Option<i64> = None;
        if kind == MaintenanceOutcomeKind::RetryableFailure {
            let last_cp: Option<String> = get!(
                self,
                "SELECT id FROM app.context_checkpoints
                 WHERE conversation_id=$1 ORDER BY created_at DESC, id DESC LIMIT 1",
                &run.conversation
            )
            .map(|(id,)| id);
            let target = shared_cooldown_target(
                &run.conversation,
                last_cp.as_deref().unwrap_or("none"),
                "incremental",
            );
            let cool: Option<(i64, i32, i64)> = get!(
                self,
                "SELECT attempts, max_attempts, next_at FROM app.compaction_failures
                 WHERE conversation_id=$1 AND target=$2 ORDER BY updated_at DESC LIMIT 1",
                &run.conversation,
                &target
            );
            if let Some((attempts, max_attempts, next_at)) = cool {
                if attempts >= i64::from(max_attempts.max(1)) {
                    effective_kind = MaintenanceOutcomeKind::Failed;
                } else {
                    let requested = outcome.and_then(|o| o.retry_at).unwrap_or(next_at);
                    retry_at = Some(requested.max(next_at).max(at.saturating_add(1_000)));
                }
            } else {
                // Fall back to any active historical legacy `range:` cooldown on this runtime.
                let legacy: Option<(i64, i64)> = get!(
                    self,
                    "SELECT attempts, next_at FROM app.compaction_failures
                     WHERE runtime_id=$1 AND conversation_id IS NULL AND target LIKE 'range:%' AND next_at>$2
                     ORDER BY next_at DESC LIMIT 1",
                    &run.runtime,
                    at
                );
                if let Some((attempts, next_at)) = legacy {
                    if attempts >= 3 || attempts >= i64::from(COMPACTION_MAX_ATTEMPTS) {
                        effective_kind = MaintenanceOutcomeKind::Failed;
                    } else {
                        let requested = outcome.and_then(|o| o.retry_at).unwrap_or(next_at);
                        retry_at = Some(requested.max(next_at).max(at.saturating_add(1_000)));
                    }
                } else {
                    let requested = outcome
                        .and_then(|o| o.retry_at)
                        .unwrap_or_else(|| shared_compaction_backoff(at, 1));
                    retry_at = Some(requested.max(at.saturating_add(15_000)));
                }
            }
        }

        let (run_status, outcome_label) = match effective_kind {
            MaintenanceOutcomeKind::Succeeded => ("ended", "succeeded"),
            MaintenanceOutcomeKind::LocalOnly => ("ended", "local_only"),
            MaintenanceOutcomeKind::NotNeeded => ("ended", "not_needed"),
            MaintenanceOutcomeKind::Interrupted => ("interrupted", "interrupted"),
            MaintenanceOutcomeKind::RetryableFailure => ("failed", "retryable_failure"),
            MaintenanceOutcomeKind::Failed => ("failed", "failed"),
        };

        exec!(
            self,
            "UPDATE app.maintenance_runs
             SET status=$2, outcome=$3, retry_at=$4, error_class=$5,
                 batch_input_tokens=$6, batch_output_tokens=$7, saved_tokens=$8, ended_at=$9
             WHERE id=$1",
            &run.id,
            run_status,
            outcome_label,
            retry_at,
            err_class,
            batch_in,
            batch_out,
            saved,
            at
        );

        match effective_kind {
            MaintenanceOutcomeKind::Succeeded if has_more => {
                exec!(
                    self,
                    "UPDATE app.runtime_maintenance_due SET due_ms=$1 WHERE conversation_id=$2",
                    at.saturating_add(10_000),
                    &run.conversation
                );
                self.notify_on_commit(MAINTAIN);
            }
            MaintenanceOutcomeKind::LocalOnly if has_more => {
                exec!(
                    self,
                    "UPDATE app.runtime_maintenance_due SET due_ms=$1 WHERE conversation_id=$2",
                    at.saturating_add(30_000),
                    &run.conversation
                );
                self.notify_on_commit(MAINTAIN);
            }
            MaintenanceOutcomeKind::Succeeded
            | MaintenanceOutcomeKind::LocalOnly
            | MaintenanceOutcomeKind::NotNeeded
            | MaintenanceOutcomeKind::Failed => {
                exec!(
                    self,
                    "DELETE FROM app.runtime_maintenance_due WHERE conversation_id=$1",
                    &run.conversation
                );
            }
            MaintenanceOutcomeKind::Interrupted => {
                exec!(
                    self,
                    "UPDATE app.runtime_maintenance_due SET due_ms=greatest(due_ms,$1) WHERE conversation_id=$2",
                    at.saturating_add(15_000),
                    &run.conversation
                );
                self.notify_on_commit(MAINTAIN);
            }
            MaintenanceOutcomeKind::RetryableFailure => {
                let next_due = retry_at.unwrap_or_else(|| at.saturating_add(60_000));
                // Preserve or re-create due row so cooldown retries are never silently dropped.
                exec!(
                    self,
                    "INSERT INTO app.runtime_maintenance_due(wid,conversation_id,due_ms,reason,estimate)
                     VALUES(app.current_wid(),$2,$1,'prepare',0)
                     ON CONFLICT(wid,conversation_id) DO UPDATE SET due_ms=greatest(runtime_maintenance_due.due_ms, excluded.due_ms)",
                    next_due,
                    &run.conversation
                );
                self.notify_on_commit(MAINTAIN);
            }
        }

        let conv_hash = core_domain::access::RequestHash::of(run.conversation.as_bytes());
        eprintln!(
            "D08 maintenance_done conv_hash={:02x?} outcome={outcome_label} has_more={has_more} batch_in={} batch_out={} saved_tokens={} retry_in_ms={} error_class={}",
            &conv_hash.bytes()[..6],
            batch_in.unwrap_or(0),
            batch_out.unwrap_or(0),
            saved.unwrap_or(0),
            retry_at.map_or(0, |r| r.saturating_sub(at).max(0)),
            err_class.unwrap_or("none"),
        );

        self.release_run(run, run_status, None).await
    }

    async fn close_run(&mut self, run: &Run, status: &str) -> Result<()> {
        let at = now();
        if let Some(task) = &run.task {
            exec!(
                self,
                "UPDATE app.task_runs r
                 SET status=$2,
                     ended_at=$3,
                     total_ms=greatest(0, $3 - coalesce((SELECT t.created_at FROM app.tasks t WHERE t.id=r.task_id), r.started_at))
                 WHERE r.id=$1 AND r.ended_at IS NULL",
                &run.id,
                status,
                at
            );
            exec!(
                self,
                "UPDATE app.chat_dispatch SET stream_text='' WHERE task_id=$1",
                task
            );
        } else {
            let interrupted = status == "interrupted";
            let failed = status != "ended" && !interrupted;
            let (run_status, outcome, retry_at) = if interrupted {
                (
                    "interrupted",
                    "interrupted",
                    Some(at.saturating_add(15_000)),
                )
            } else if failed {
                let twice: bool = val!(
                    self,
                    "SELECT count(*)=2 AND bool_and(status='failed') FROM (
                        SELECT status FROM app.maintenance_runs
                        WHERE conversation_id=$1 AND status IN ('failed','ended')
                        ORDER BY started_at DESC, legacy_seq DESC LIMIT 2
                    ) t",
                    &run.conversation
                );
                let next_due = at.saturating_add(if twice { 900_000 } else { 120_000 });
                ("failed", "retryable_failure", Some(next_due))
            } else {
                ("ended", "succeeded", None)
            };
            exec!(
                self,
                "UPDATE app.maintenance_runs
                 SET status=$2, outcome=coalesce(outcome,$3), retry_at=coalesce(retry_at,$4), ended_at=$5
                 WHERE id=$1",
                &run.id,
                run_status,
                outcome,
                retry_at,
                at
            );
            if let Some(next_due) = retry_at {
                exec!(
                    self,
                    "UPDATE app.runtime_maintenance_due SET due_ms=$1 WHERE conversation_id=$2",
                    next_due,
                    &run.conversation
                );
                self.notify_on_commit(MAINTAIN);
            } else {
                exec!(
                    self,
                    "DELETE FROM app.runtime_maintenance_due WHERE conversation_id=$1",
                    &run.conversation
                );
            }
        }
        self.release_run(run, status, None).await
    }
    async fn release_run(
        &mut self,
        run: &Run,
        status: &str,
        expected_tip: Option<i64>,
    ) -> Result<()> {
        if exec!(
            self,
            "DELETE FROM app.run_lease WHERE run_id=$1 AND generation=$2 AND owner_epoch=$3
             AND ($4::bigint IS NULL OR through=$4)",
            &run.id,
            run.generation,
            number(self.fence().epoch())?,
            expected_tip
        ) != 1
        {
            return Err(CoreError::StaleFence);
        }
        self.audit_run(
            "run.end",
            "run",
            &run.id,
            json!({"status":status,"generation":run.generation}),
        )
        .await
    }
    /// A withdrawal advanced the session after claim, before the supervisor
    /// started. Lost authority, stops and expired leases have their own owners.
    pub async fn requeue_unstarted_run(&mut self, run: &Run, ports: &Ports) -> Result<()> {
        if !self.withdrawn_before_start(run).await? {
            return Err(CoreError::StaleFence);
        }
        self.requeue_withdrawn(run, ports, true).await
    }

    async fn requeue_withdrawn(&mut self, run: &Run, ports: &Ports, live: bool) -> Result<()> {
        if self.check_lease(run, live).await? != run.through {
            return Err(CoreError::StaleFence);
        }
        if let Some(task) = &run.task {
            // A ready tool from a previous approval can dispatch independently
            // of startup. Win the same task generation before checking effects.
            self.advance_execution(task, run.generation).await?;
        }
        let issued: bool = val!(
            self,
            "SELECT EXISTS(SELECT FROM app.model_invocations WHERE run_id=$1)",
            &run.id
        );
        if issued || self.check_lease(run, live).await? != run.through {
            return Err(CoreError::StaleFence);
        }
        // Back off across successive withdrawals without consuming model retries.
        let due = now() + 1000;
        if let Some(task) = &run.task {
            let active: bool = val!(
                self,
                "SELECT EXISTS(SELECT FROM app.tool_calls
                WHERE task_id=$1 AND status IN ('executing','unknown'))",
                task
            );
            if active {
                return self
                    .interrupt_owned_run(
                        run,
                        Completion::Failure(FailureCode::UnknownEffect),
                        RetryWindow::Closed,
                        ports,
                    )
                    .await;
            }
            self.transition_run_task(task, run.generation, "queued", None)
                .await?;
            if exec!(
                self,
                "UPDATE app.task_runs SET status='interrupted',ended_at=$3
                WHERE id=$1 AND run_no=$2 AND task_id=$4 AND status='active' AND ended_at IS NULL",
                &run.id,
                run.generation,
                now(),
                task
            ) != 1
                || exec!(
                    self,
                    "UPDATE app.chat_dispatch SET due_ms=greatest(due_ms,$2)
                    WHERE task_id=$1",
                    task,
                    due
                ) != 1
            {
                return Err(CoreError::StaleFence);
            }
            self.notify_on_commit(DISPATCH);
        } else {
            if exec!(
                self,
                "UPDATE app.maintenance_runs SET status='interrupted',ended_at=$2
                WHERE id=$1 AND status='active'",
                &run.id,
                now()
            ) != 1
                || exec!(
                    self,
                    "UPDATE app.runtime_maintenance_due SET due_ms=greatest(due_ms,$3)
                    WHERE conversation_id=$1 AND generation=$2",
                    &run.conversation,
                    run.generation,
                    due
                ) != 1
            {
                return Err(CoreError::StaleFence);
            }
            self.notify_on_commit(MAINTAIN);
        }
        self.release_run(run, "interrupted", Some(run.through))
            .await
    }

    pub async fn interrupt_run(
        &mut self,
        run: &Run,
        outcome: RunOutcome,
        ports: &Ports,
    ) -> Result<()> {
        if outcome == RunOutcome::Completed {
            return Err(CoreError::Conflict);
        }
        self.settle_run_exit(run, &Ok(Some(outcome)), ports).await
    }

    async fn apply_completion(
        &mut self,
        run: &Run,
        code: Option<&str>,
        ports: &Ports,
    ) -> Result<()> {
        let (completion, window) = Completion::expired(code);
        if completion == Completion::Unstarted && self.withdrawn_before_start(run).await? {
            return self.requeue_withdrawn(run, ports, false).await;
        }
        self.interrupt_owned_run(run, completion, window, ports)
            .await
    }

    async fn interrupt_owned_run(
        &mut self,
        run: &Run,
        completion: Completion,
        window: RetryWindow,
        ports: &Ports,
    ) -> Result<()> {
        self.check_lease(run, false).await?;
        if let Some(task) = &run.task {
            // Settle a stable set of effects even if a worker was preparing
            // its dispatch concurrently with an expiry or runner failure.
            self.advance_execution(task, run.generation).await?;
        }
        self.invalidate_runtime();
        // A runner cancellation is not proof of a model cancellation.
        // An explicit user stop already owns a different generation.
        exec!(
            self,
            "UPDATE app.model_invocations SET status='unknown',finished_at=$2
              WHERE run_id=$1 AND status='in_flight'",
            &run.id,
            now()
        );
        if let Some(task) = &run.task {
            // If a receipt wins the tool version race, classify the committed
            // state. Never park a confirmed delivery waiting for another receipt.
            exec!(
                self,
                "UPDATE app.tool_calls SET status='unknown',version=version+1
                WHERE task_id=$1 AND status='executing'",
                task
            );
            // A late direct close cannot replace a durable handoff. Read the
            // authoritative cutoff in the same snapshot as the effect ledger.
            let (tool_unknown, model_unknown, lease_deadline): (bool, bool, i64) =
                get!(self,
                "SELECT EXISTS(SELECT FROM app.tool_calls WHERE task_id=$1 AND status='unknown'),
                    EXISTS(SELECT FROM app.model_invocations WHERE run_id=$2 AND status='unknown'),
                    l.deadline_ms FROM app.run_lease l WHERE l.run_id=$2
                    AND (NOT $3 OR l.completion_code IS NULL)",
                task,&run.id,window == RetryWindow::Direct)
                .ok_or(CoreError::Conflict)?;
            let decision = if tool_unknown || model_unknown {
                Completion::Failure(FailureCode::UnknownEffect)
            } else {
                completion
            };
            let text = decision.text();
            let at = now();
            // Tool reconciliation has a receipt path. Model-only uncertainty
            // is terminal, preserving the invocation ledger for accounting.
            if tool_unknown {
                self.transition_run_task(task, run.generation, "needs_reconciliation", Some(text))
                    .await?;
                self.publish_result(run, task, "error", text).await?;
            } else if decision == Completion::Park {
                let waiting: bool = val!(
                    self,
                    "SELECT EXISTS(SELECT FROM app.tool_calls WHERE task_id=$1 AND status='awaiting_approval')",
                    task
                );
                let status = if waiting { "awaiting_approval" } else { "queued" };
                self.transition_run_task(task, run.generation, status, None).await?;
                if !waiting {
                    self.notify_on_commit(DISPATCH);
                }
            } else if decision.transient()
                && window.open(run.deadline, lease_deadline, at)
                && exec!(
                    self,
                    "UPDATE app.chat_dispatch SET retries=retries+1,due_ms=$2+1000::bigint*(1<<retries) WHERE task_id=$1 AND retries<3
                           AND NOT EXISTS(SELECT FROM app.model_invocations WHERE run_id=$3 AND status IN ('succeeded','unknown','in_flight'))
                           AND NOT EXISTS(SELECT FROM app.tool_calls WHERE task_id=$1 AND status IN ('ready','proposed','awaiting_approval','executing','unknown','succeeded'))",
                    task,
                    at,
                    &run.id
                ) == 1
            {
                self.transition_run_task(task, run.generation, "queued", None).await?;
                self.notify_on_commit(DISPATCH);
            } else {
                self.publish_result(run, task, "error", text).await?;
                self.clear_task_pending(task).await?;
                self.terminate_task(
                    task,
                    run.generation,
                    if decision == Completion::Failure(FailureCode::Cancelled) {
                        "cancelled"
                    } else {
                        "failed"
                    },
                    text,
                    ports,
                )
                .await?;
            }
        }
        let close_status = if run.task.is_some()
            || matches!(
                completion,
                Completion::Failure(FailureCode::Cancelled) | Completion::Shutdown
            ) {
            "interrupted"
        } else {
            "failed"
        };
        self.close_run(run, close_status).await
    }
}

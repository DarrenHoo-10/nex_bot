use super::*;
use crate::domains::conversations::Services;

impl<M: Send> crate::postgres::PgTx<M> {
    /// Returns active `(vault_item_id, ciphertext)` pairs for incremental
    /// monotonic `runMask` synchronization without re-decrypting unchanged rows.
    pub async fn vault_mask_rows(&mut self) -> Result<Vec<(String, String)>> {
        self.mask_rows().await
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
        self.lock_workflow().await?;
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
            self.lock_inbox(&bot).await?;
            if !resume {
                return self.stop_tasks(&[task.into()], "用户取消", hooks).await;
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
    /// Read first, then take the normal inbox > lease > task lock sequence.
    pub async fn reap_expired_runs(&mut self, ports: &Ports) -> Result<BatchProgress> {
        self.lock_workflow().await?;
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
        );
        let expired:Vec<Expired>=rows!(self,"SELECT l.run_id,l.generation,l.task_id,c.bot_id,l.conversation_id,l.runtime_id,l.deadline_ms,l.through
          FROM app.run_lease l JOIN app.conversations c ON c.id=l.conversation_id WHERE l.owner_epoch=$1 AND l.deadline_ms<=$2
          AND c.status='open' AND (
             (l.task_id IS NULL AND EXISTS(SELECT FROM app.maintenance_runs WHERE id=l.run_id AND status='active'))
             OR EXISTS(SELECT FROM app.tasks t WHERE t.id=l.task_id AND t.status='running' AND t.run_generation=l.generation AND t.ended_at IS NULL))
          AND NOT EXISTS(SELECT FROM app.runtime_batch_retry b WHERE b.kind='expire' AND b.item=l.run_id AND b.next_ms>$2)
          ORDER BY c.bot_id,l.conversation_id LIMIT 8",number(self.fence().epoch())?,now());
        let mut batch = BatchProgress::new(expired.len() == 8);
        for (id, generation, task, bot, conversation, runtime, deadline, through) in expired {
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
                .interrupt_run(
                    &run,
                    RunOutcome::Recoverable(FailureCode::ModelTimeout),
                    ports,
                )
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
        self.lock_workflow().await?;
        if self.batch_full() {
            return Ok(BatchProgress::new(true));
        }
        let jobs: Vec<(String,)> = rows!(
            self,
            "SELECT t.id FROM app.tasks t WHERE t.status='cancelling' AND t.ended_at IS NULL
               AND NOT EXISTS(SELECT FROM app.runtime_batch_retry b WHERE b.kind='stop' AND b.item=t.id AND b.next_ms>$1)
               ORDER BY t.created_at,t.legacy_seq LIMIT 32 FOR UPDATE SKIP LOCKED",now()
        );
        let mut batch = BatchProgress::new(jobs.len() == 32);
        for (task,) in &jobs {
            if self.batch_full() {
                batch.more = true;
                break;
            }
            self.begin_item().await?;
            let result = self.finalize_stop(task, ports).await;
            batch.record(
                self.finish_runtime_item("stop", task, now(), result.map(|_| true))
                    .await?,
            );
        }
        Ok(batch)
    }
    async fn finalize_stop(&mut self, task: &str, ports: &Ports) -> Result<()> {
        exec!(
            self,
            "UPDATE app.task_runs SET status='interrupted',ended_at=$2 WHERE task_id=$1 AND ended_at IS NULL",
            task,
            now()
        );
        exec!(self, "DELETE FROM app.run_lease WHERE task_id=$1", task);
        exec!(
            self,
            "UPDATE app.tasks SET status='cancelled',ended_at=$2,version=version+1 WHERE id=$1 AND status='cancelling'",
            task,
            now()
        );
        exec!(
            self,
            "UPDATE app.inbox SET active_task_id=NULL WHERE active_task_id=$1",
            task
        );
        // Preserve unknown external evidence for a late matching receipt.
        // A stopped task cannot consume another result. Its pending IDs
        // would otherwise be looked up under the *next* task forever.
        exec!(self,"DELETE FROM app.pending_tool p WHERE p.conversation_id=(SELECT conversation_id FROM app.tasks WHERE id=$1) AND EXISTS (
                SELECT FROM app.runtime_proposal r WHERE r.conversation_id=p.conversation_id AND r.call_id=p.call_id AND r.task_id=$1
                UNION ALL SELECT FROM app.tool_calls c WHERE c.conversation_id=p.conversation_id AND c.id=p.call_id AND c.task_id=$1
                UNION ALL SELECT FROM app.chat_provenance c WHERE c.conversation_id=p.conversation_id AND c.event_id=p.event_id AND c.task_id=$1)",task);
        exec!(self,"INSERT INTO app.audit_records(wid,id,workspace_id,actor_user_id,action,entity_type,entity_id,details_json,created_at)
                SELECT wid,gen_random_uuid()::text,workspace_id,NULL,'tool.closed_unknown','tool_call',id,
                jsonb_build_object('reason','task_cancelled')::text,$2 FROM app.tool_calls
                WHERE task_id=$1 AND status='unknown'",task,now());
        ports.ended(self, task, "cancelled").await?;
        self.notify_on_commit(DUE);
        Ok(())
    }

    /// Called once on boot before any work is admitted. A claimed effect can
    /// return to ready, but a sending mutation is never inferred safe from EOF.
    pub async fn recover_runs(&mut self, ports: &Ports) -> Result<()> {
        self.lock_workflow().await?;
        self.recover_effects().await?;
        let at = now();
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
             AND NOT EXISTS(SELECT FROM app.tasks t WHERE t.id=r.task_id AND t.status='cancelling')",
            at
        );
        exec!(
            self,
            "UPDATE app.maintenance_runs SET status='interrupted',ended_at=$1 WHERE status='active'",
            at
        );
        exec!(
            self,
            "DELETE FROM app.run_lease l WHERE NOT EXISTS(
             SELECT FROM app.tasks t WHERE t.id=l.task_id AND t.status='cancelling')"
        );
        exec!(
            self,
            "UPDATE app.tool_calls SET status='unknown',version=version+1 WHERE status='executing'"
        );
        exec!(self,"UPDATE app.tasks t SET status=CASE WHEN EXISTS(SELECT FROM app.tool_calls c WHERE c.task_id=t.id AND c.status='unknown') THEN 'needs_reconciliation'
           WHEN EXISTS(SELECT FROM app.tool_calls c WHERE c.task_id=t.id AND c.status='awaiting_approval') THEN 'awaiting_approval' ELSE 'queued' END,
           run_generation=greatest(run_generation,coalesce((SELECT run_no FROM app.task_runs WHERE task_id=t.id ORDER BY run_no DESC LIMIT 1),0))+1,
           version=version+1 WHERE status IN ('running','paused','queued')");
        exec!(self,"INSERT INTO app.chat_dispatch(wid,task_id,selection,due_ms) SELECT wid,id,'{}',$1 FROM app.tasks
             WHERE ended_at IS NULL AND status<>'cancelling' ON CONFLICT(wid,task_id) DO UPDATE SET stream_text=''",at);
        // A migrated workspace has no due rows yet. Re-arm idle owner
        // sessions in the same order as the old startup timer, without
        // fetching any event payloads or overriding an existing backoff.
        exec!(self,"INSERT INTO app.runtime_maintenance_due(wid,conversation_id,due_ms,reason,estimate)
         SELECT app.current_wid(),c.id,greatest(last.ended_at+3000000,$1::bigint+15000+
             (row_number() OVER(ORDER BY last.ended_at DESC,c.id)-1)*30000),'digest',0
         FROM app.conversations c JOIN LATERAL (
             SELECT id,ended_at FROM app.tasks WHERE conversation_id=c.id ORDER BY created_at DESC,legacy_seq DESC LIMIT 1
         ) last ON last.ended_at IS NOT NULL
         JOIN app.agent_task_links a ON a.task_id=last.id AND a.origin='owner'
         WHERE c.status='open' AND EXISTS(SELECT FROM app.runtime_sessions r WHERE r.conversation_id=c.id AND r.status='active')
          AND NOT EXISTS(SELECT FROM app.runtime_maintenance_due WHERE conversation_id=c.id)
          AND NOT EXISTS(SELECT FROM app.agent_topic_children WHERE conversation_id=c.id)
          AND NOT EXISTS(SELECT FROM app.tasks WHERE conversation_id=c.id AND ended_at IS NULL)
         ON CONFLICT DO NOTHING",at);
        self.drain_stops(ports).await?;
        self.notify_on_commit(MAINTAIN);
        self.notify_on_commit(DISPATCH);
        self.notify_on_commit(TOOLS);
        Ok(())
    }

    /// Appends an already-masked stream chunk (from `OwnedStreamMasker`) to
    /// `app.chat_dispatch.stream_text` and returns the SSE delta payload using
    /// the post-mask UTF-16 offset of `stream_text`.
    pub async fn append_stream_text(
        &mut self,
        run: &Run,
        masked: &str,
    ) -> Result<Option<(bool, core_wire::domains::sync_push::Delta)>> {
        self.assert_run(run).await?;
        let task = run.task.as_ref().ok_or(CoreError::Forbidden)?;
        if masked.is_empty() {
            return Ok(None);
        }
        let current: String = val!(
            self,
            "SELECT stream_text FROM app.chat_dispatch WHERE task_id=$1 FOR UPDATE",
            task
        );
        let offset = current.encode_utf16().count() as u64;
        self.write_stream_delta(task, offset, masked).await
    }

    pub async fn stream_run(
        &mut self,
        run: &Run,
        offset: u64,
        text: &str,
        ports: &Ports,
    ) -> Result<Option<(bool, core_wire::domains::sync_push::Delta)>> {
        self.assert_run(run).await?;
        let task = run.task.as_ref().ok_or(CoreError::Forbidden)?;
        let current: String = val!(
            self,
            "SELECT stream_text FROM app.chat_dispatch WHERE task_id=$1 FOR UPDATE",
            task
        );
        if current.encode_utf16().count() as u64 != offset {
            return Err(CoreError::Conflict);
        }
        let masked = ports.visible(self, run, text).await?;
        if masked.is_empty() {
            return Ok(None);
        }
        self.write_stream_delta(task, offset, &masked).await
    }

    async fn write_stream_delta(
        &mut self,
        task: &str,
        offset: u64,
        masked: &str,
    ) -> Result<Option<(bool, core_wire::domains::sync_push::Delta)>> {
        exec!(
            self,
            "UPDATE app.chat_dispatch SET stream_text=stream_text||$2 WHERE task_id=$1",
            task,
            masked
        );
        self.notify_on_commit("runtime.delta");
        // Only an owner's chat or its named topic can be streamed. Never
        // route a background, group or unclassified task to the main chat.
        let caller = self.tool_caller(task).await?;
        if caller.role != catalog::Origin::Owner
            || !(caller.source.owner()
                || caller.topic.is_some()
                    && matches!(
                        caller.source,
                        source::Source::PublicTopic
                            | source::Source::ChannelOwner
                            | source::Source::ChannelOther
                    ))
        {
            return Ok(None);
        }
        Ok(Some((
            caller.topic.is_some(),
            core_wire::domains::sync_push::Delta {
                task_id: task.to_owned(),
                offset,
                text: masked.to_owned(),
            },
        )))
    }

    pub async fn finish_run(
        &mut self,
        run: &Run,
        output: &[Content],
        ports: &Ports,
    ) -> Result<i64> {
        self.lock_workflow().await?;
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
            let again:bool=val!(self,"SELECT EXISTS(SELECT FROM app.runtime_input_deliveries d JOIN app.conversation_inputs i ON i.id=d.input_id
              WHERE i.task_id=$1 AND i.status='accepted' AND d.status IN ('pending','applied'))",task);
            self.publish_result(run, task, "answer", &text).await?;
            if again {
                exec!(
                    self,
                    "UPDATE app.tasks SET status='queued',version=version+1 WHERE id=$1",
                    task
                );
                self.notify_on_commit(DISPATCH);
            } else {
                self.terminate_task(task, "succeeded", &text, ports).await?;
                self.schedule_maintenance(&run.conversation, false, 0)
                    .await?;
            }
        }
        self.close_run(run, "ended").await?;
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
    async fn terminate_task(
        &mut self,
        task: &str,
        status: &str,
        text: &str,
        ports: &Ports,
    ) -> Result<()> {
        let changed = exec!(
            self,
            "UPDATE app.tasks SET status=$2,ended_at=$3,result_summary=$4,version=version+1 WHERE id=$1 AND ended_at IS NULL",
            task,
            status,
            now(),
            text
        );
        if changed != 1 {
            return Err(CoreError::StaleFence);
        }
        exec!(
            self,
            "UPDATE app.inbox SET active_task_id=NULL WHERE active_task_id=$1",
            task
        );
        ports.ended(self, task, status).await?;
        self.notify_on_commit(DUE);
        Ok(())
    }
    async fn close_run(&mut self, run: &Run, status: &str) -> Result<()> {
        if let Some(task) = &run.task {
            exec!(
                self,
                "UPDATE app.task_runs SET status=$2,ended_at=$3 WHERE id=$1 AND ended_at IS NULL",
                &run.id,
                status,
                now()
            );
            exec!(
                self,
                "UPDATE app.chat_dispatch SET stream_text='' WHERE task_id=$1",
                task
            );
        } else {
            let failed = status != "ended";
            exec!(
                self,
                "UPDATE app.maintenance_runs SET status=$2,ended_at=$3 WHERE id=$1",
                &run.id,
                if failed { "failed" } else { "ended" },
                now()
            );
            if failed {
                let twice:bool=val!(self,"SELECT count(*)=2 AND bool_and(status='failed') FROM (SELECT status FROM app.maintenance_runs
                  WHERE conversation_id=$1 AND status IN ('failed','ended') ORDER BY started_at DESC,legacy_seq DESC LIMIT 2) t",&run.conversation);
                exec!(
                    self,
                    "UPDATE app.runtime_maintenance_due SET due_ms=$1 WHERE conversation_id=$2",
                    now() + if twice { 21_600_000 } else { 1_800_000 },
                    &run.conversation
                );
            } else {
                exec!(
                    self,
                    "DELETE FROM app.runtime_maintenance_due WHERE conversation_id=$1",
                    &run.conversation
                );
            }
        }
        exec!(self, "DELETE FROM app.run_lease WHERE run_id=$1", &run.id);
        self.audit_run(
            "run.end",
            "run",
            &run.id,
            json!({"status":status,"generation":run.generation}),
        )
        .await
    }
    pub async fn interrupt_run(
        &mut self,
        run: &Run,
        outcome: RunOutcome,
        ports: &Ports,
    ) -> Result<()> {
        self.lock_workflow().await?;
        self.assert_run(run).await?;
        exec!(
            self,
            "UPDATE app.model_invocations SET status=$3,finished_at=$2 WHERE run_id=$1 AND status='in_flight'",
            &run.id,
            now(),
            if outcome == RunOutcome::Cancelled {
                "cancelled"
            } else {
                "unknown"
            }
        );
        if let Some(task) = &run.task {
            let active: bool = val!(
                self,
                "SELECT EXISTS(SELECT FROM app.tool_calls WHERE task_id=$1 AND status IN ('executing','unknown'))",
                task
            );
            let decision = if active {
                RunOutcome::UnknownEffect
            } else {
                outcome
            };
            let code = match decision {
                RunOutcome::UnknownEffect => FailureCode::UnknownEffect,
                RunOutcome::Recoverable(code) => code,
                RunOutcome::Cancelled => FailureCode::Cancelled,
                RunOutcome::AwaitingApproval => FailureCode::PermitDenied,
                RunOutcome::Completed => return Err(CoreError::Conflict),
            };
            let text = failure_text(code);
            if code == FailureCode::UnknownEffect {
                exec!(
                    self,
                    "UPDATE app.tool_calls SET status='unknown',version=version+1 WHERE task_id=$1 AND status='executing'",
                    task
                );
                exec!(
                    self,
                    "UPDATE app.tasks SET status='needs_reconciliation',result_summary=$2,version=version+1 WHERE id=$1",
                    task,
                    text
                );
                self.publish_result(run, task, "error", text).await?;
            } else if decision == RunOutcome::AwaitingApproval {
                exec!(
                    self,
                    "UPDATE app.tasks SET status=CASE WHEN EXISTS(SELECT FROM app.tool_calls WHERE task_id=$1 AND status='awaiting_approval') THEN 'awaiting_approval' ELSE 'queued' END,version=version+1 WHERE id=$1",
                    task
                );
            } else if code.transient()
                && run.deadline > now()
                && exec!(
                    self,
                    "UPDATE app.chat_dispatch SET retries=retries+1,due_ms=$2+1000::bigint*(1<<retries) WHERE task_id=$1 AND retries<3
                           AND NOT EXISTS(SELECT FROM app.tool_calls WHERE task_id=$1 AND status IN ('ready','proposed','awaiting_approval','executing','unknown'))",
                    task,
                    now()
                ) == 1
            {
                exec!(
                    self,
                    "UPDATE app.tasks SET status='queued',version=version+1 WHERE id=$1",
                    task
                );
                self.notify_on_commit(DISPATCH);
            } else {
                self.publish_result(run, task, "error", text).await?;
                self.terminate_task(
                    task,
                    if code == FailureCode::Cancelled {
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
        self.close_run(run, "interrupted").await
    }
}

use super::*;

#[cfg(all(test, feature = "test-support"))]
mod tests;

impl<M: Send> crate::postgres::PgTx<M> {
    /// Checks whether any unended task run currently references a model connection.
    pub async fn model_connection_running(&mut self, connection_id: &str) -> Result<bool> {
        Ok(val!(
            self,
            "SELECT EXISTS(SELECT FROM app.task_runs WHERE wid=app.current_wid() AND model_connection_id=$1 AND ended_at IS NULL)",
            connection_id
        ))
    }

    /// Returns `(bot_id, conversation_id)` for a live, non-forgotten task.
    pub async fn task_scope(&mut self, task_id: &str) -> Result<(String, String)> {
        let row: Option<(String, String)> = get!(
            self,
            "SELECT t.bot_id, t.conversation_id FROM app.tasks t
             JOIN app.bots b ON (b.wid, b.id) = (t.wid, t.bot_id)
             WHERE t.wid=app.current_wid() AND t.id=$1 AND t.ended_at IS NULL AND b.status='active'
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id)",
            task_id
        );
        row.ok_or(CoreError::Forbidden)
    }

    /// Finds the attachment ID saved for an `image.generate` tool call message.
    pub async fn image_call_attachment(
        &mut self,
        bot_id: &str,
        call_id: &str,
    ) -> Result<Option<String>> {
        let source = format!("image:{call_id}");
        let row: Option<(String,)> = get!(
            self,
            "SELECT a.id FROM app.chat_attachments a
             JOIN app.message m ON (m.wid, m.id) = (a.wid, a.message_id)
             WHERE a.wid=app.current_wid() AND a.bot_id=$1 AND m.bot_id=$1 AND m.source_key=$2
             ORDER BY a.legacy_seq DESC LIMIT 1",
            bot_id,
            &source
        );
        Ok(row.map(|(id,)| id))
    }

    pub(in crate::domains) async fn session_structure(
        &mut self,
        conversation: &str,
        through: i64,
    ) -> Result<Vec<SessionEvent>> {
        if val!(
            self,
            "SELECT EXISTS(SELECT FROM app.conversations WHERE id=$1 AND status='deleted')",
            conversation
        ) {
            return Err(CoreError::StaleFence);
        }
        type Meta = (i64, String, Option<String>, i32, String, Value, i64);
        let meta:Vec<Meta>=rows!(self,"SELECT seq,event_id,parent_id,schema_version,kind,metadata,created_ms FROM app.session_event
           WHERE conversation_id=$1 AND seq<=$2 ORDER BY seq",conversation,through);
        meta.into_iter()
            .map(
                |(seq, event_id, parent_id, version, kind, payload, created_ms)| {
                    Ok(SessionEvent {
                        conversation_id: conversation.to_owned(),
                        seq: seq as u64,
                        event_id,
                        parent_id,
                        created_ms,
                        schema_version: version.try_into().map_err(|_| CoreError::Invalid)?,
                        source_ref: None,
                        event: serde_json::from_value(json!({"kind":kind,"payload":payload}))
                            .map_err(|_| CoreError::Invalid)?,
                    })
                },
            )
            .collect()
    }

    pub(in crate::domains) async fn hydrate_session(
        &mut self,
        history: &mut Snapshot,
        hydrate: &[i64],
    ) -> Result<()> {
        if !hydrate.is_empty() {
            let rows: Vec<(i64, String, Value, Option<String>)> = rows!(
                self,
                "SELECT seq,kind,payload,source_ref FROM app.session_event WHERE conversation_id=$1 AND seq=ANY($2) ORDER BY seq",
                &history.checkpoint.conversation_id,
                hydrate
            );
            if rows.len() != hydrate.len() {
                return Err(CoreError::StaleFence);
            }
            let mut iter = history.events.iter_mut();
            for (seq, kind, payload, source_ref) in rows {
                let entry = iter
                    .find(|r| r.seq == seq as u64)
                    .ok_or(CoreError::Invalid)?;
                entry.event = serde_json::from_value(json!({"kind":kind,"payload":payload}))
                    .map_err(|_| CoreError::Invalid)?;
                entry.source_ref = source_ref;
            }
        }
        Ok(())
    }
}

impl PgRead {
    /// Preview metadata for `/api/preview?callId=...` (excludes scrubbed, deleted-bot,
    /// forgotten, and group-execution tool calls).
    pub async fn preview_tool_call(
        &mut self,
        id: &str,
    ) -> Result<Option<(String, String, String, i64, Option<String>)>> {
        Ok(get!(
            self,
            "SELECT c.tool_name,c.status,c.arguments_json,c.created_at,c.result_json
             FROM app.tool_calls c
             WHERE c.wid=app.current_wid() AND c.id=$1 AND c.retention_stage<2
               AND NOT EXISTS(SELECT FROM app.bots b WHERE b.wid=c.wid AND b.id=c.bot_id AND b.status='deleted')
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=c.wid AND f.task_id=c.task_id)
               AND NOT EXISTS(SELECT FROM app.group_task_origins g WHERE g.wid=c.wid AND g.task_id=c.task_id AND g.execution=1)",
            id
        ))
    }

    /// Recent visible `device.read` results for `/api/preview?path=...` fallback snapshots.
    pub async fn recent_device_reads(
        &mut self,
        bot: Option<&str>,
    ) -> Result<Vec<(String, Option<String>, String, i64)>> {
        Ok(rows!(
            self,
            "SELECT c.arguments_json,c.result_json,c.target_id,c.created_at
             FROM app.tool_calls c
             WHERE c.wid=app.current_wid()
               AND c.tool_name='device.read' AND c.status='succeeded' AND c.retention_stage=0
               AND ($1::text IS NULL OR c.bot_id=$1)
               AND NOT EXISTS(SELECT FROM app.bots b WHERE b.wid=c.wid AND b.id=c.bot_id AND b.status='deleted')
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=c.wid AND f.task_id=c.task_id)
               AND NOT EXISTS(SELECT FROM app.group_task_origins g WHERE g.wid=c.wid AND g.task_id=c.task_id AND g.execution=1)
             ORDER BY c.created_at DESC,c.legacy_seq DESC LIMIT 30",
            bot
        ))
    }
}

impl<M: Send> crate::postgres::PgTx<M> {
    /// Resolves an executing `image.generate` tool call while its task is still
    /// live (`running`, `awaiting_approval`, or `queued`, not ended or forgotten)
    /// and its bot and conversation are active. Does not bind to a live
    /// `run_lease` so already-paid images survive lease expiry or same-turn waits.
    pub async fn active_image_call(
        &mut self,
        operation: &str,
    ) -> Result<Option<(String, String, String, String)>> {
        Ok(get!(
            self,
            "SELECT c.task_id, c.bot_id, c.conversation_id, t.authorized_session_id
             FROM app.tool_calls c
             JOIN app.tasks t ON (t.wid, t.id) = (c.wid, c.task_id)
             JOIN app.bots b ON (b.wid, b.id) = (t.wid, t.bot_id)
             JOIN app.conversations v ON (v.wid, v.bot_id, v.id) = (t.wid, t.bot_id, t.conversation_id)
             WHERE c.wid = app.current_wid()
               AND c.id = $1
               AND c.tool_name = 'image.generate'
               AND c.status = 'executing'
               AND t.status IN ('running', 'awaiting_approval', 'queued')
               AND t.ended_at IS NULL
               AND b.status = 'active'
               AND v.status <> 'deleted'
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid, f.task_id) = (t.wid, t.id))",
            operation
        ))
    }
}

impl PgRead {
    pub async fn live_inputs(&mut self, run: &Run, after: u64) -> Result<Vec<Input>> {
        let Some(task) = &run.task else {
            return Ok(vec![]);
        };
        let rows:Vec<(String,i64,String,String,String)>=rows!(self,
          "SELECT i.id,i.input_seq,i.input_kind,i.request_hash,i.content_json::jsonb->>'text' FROM app.conversation_inputs i
           JOIN app.runtime_input_deliveries d ON d.input_id=i.id
           WHERE i.task_id=$1 AND i.status='accepted' AND d.status='pending' AND i.input_seq>$2 ORDER BY i.input_seq",
              task,number(after)?);
        let mut inputs = Vec::with_capacity(rows.len());
        for (event_id, n, kind, request_hash, text) in rows {
            let has_links = text.contains("/api/attachments/");
            let mut content = vec![Content::Text { text }];
            if has_links {
                content.extend(
                    self.input_images(run, &event_id)
                        .await?
                        .into_iter()
                        .map(Content::Media),
                );
            }
            inputs.push(Input {
                event_id,
                seq: n.try_into().map_err(|_| CoreError::Invalid)?,
                request_hash,
                delivery: match kind.as_str() {
                    "start" => Delivery::Prompt,
                    "steer" => Delivery::Steer,
                    "supplement" => Delivery::Supplement,
                    _ => return Err(CoreError::Invalid),
                },
                content,
            });
        }
        Ok(inputs)
    }
    pub async fn run_alive(&mut self, run: &Run) -> Result<bool> {
        Ok(self.run_through(run, None, true).await?.is_some())
    }

    /// Read the complete structural history and hydrate only the visible
    /// suffix. The consistent read fixes both the branch and its watermark.
    pub async fn load_run(&mut self, run: &Run, mut start: StartRun) -> Result<RunSpec> {
        if !self.run_alive(run).await? {
            return Err(CoreError::StaleFence);
        }
        let (head,branch,summary,epoch,progress,through):(String,String,Option<String>,i64,i64,i64)=get!(self,
          "SELECT branch_head,branch_id,summary_id,privacy_epoch,progress_length,through FROM app.session_checkpoint
           WHERE conversation_id=$1 ORDER BY through DESC LIMIT 1",&run.conversation).ok_or(CoreError::StaleFence)?;
        // A revocation can land between claiming work and opening this
        // repeatable read. Never silently start from the claimed older tip.
        if through != run.through {
            return Err(CoreError::StaleFence);
        }
        let events = self.session_structure(&run.conversation, through).await?;
        let calls:Vec<(String,Option<String>)>=rows!(self,"SELECT p.call_id,c.status FROM app.pending_tool p LEFT JOIN app.tool_calls c ON c.id=p.call_id
          WHERE p.conversation_id=$1 AND p.through=$2 ORDER BY p.call_id",&run.conversation,run.through);
        let mut pending_calls = HashMap::new();
        for (id, status) in calls {
            pending_calls.insert(
                id,
                match status.as_deref() {
                    Some("awaiting_approval") => PendingState::Approval,
                    Some("executing" | "unknown") => PendingState::Executing,
                    _ => PendingState::Settled,
                },
            );
        }
        let task_inputs:Vec<(String,String)>=rows!(self,"SELECT i.id,d.status FROM app.conversation_inputs i JOIN app.runtime_input_deliveries d ON d.input_id=i.id
         WHERE i.task_id=$1 AND i.status='accepted' AND d.status<>'discarded' ORDER BY i.input_seq",&run.task);
        start.inputs = self.live_inputs(run, 0).await?;
        start.task_input_ids = task_inputs.iter().map(|p| p.0.clone()).collect();
        let mut applied_input_ids = Vec::new();
        let mut consumed_input_ids = Vec::new();
        let mut pending_input_ids = Vec::new();
        for (id, state) in task_inputs {
            if matches!(state.as_str(), "applied" | "consumed") {
                applied_input_ids.push(id.clone())
            }
            if state == "consumed" {
                consumed_input_ids.push(id)
            } else {
                pending_input_ids.push(id)
            }
        }
        let mut prepared_candidate = self.prepared(&run.conversation).await?;
        start.prepared_handover = if start.mode == Mode::Maintain {
            None
        } else {
            prepared_candidate.clone()
        };
        // Unified cooldown is delivered via `start.compaction_state`; keep `blocked_ranges`
        // empty so legacy range locks never collide with shrunken shared retries.
        start.blocked_ranges = Vec::new();
        let mut history = Snapshot {
            schema_version: 1,
            events,
            anchor: None,
            applied_input_ids,
            consumed_input_ids,
            progress_length: if run.task.is_some() {
                progress as u64
            } else {
                0
            },
            checkpoint: SessionCheckpoint {
                schema_version: 1,
                conversation_id: run.conversation.clone(),
                through: through as u64,
                branch_id: branch,
                branch_head: head,
                privacy_epoch: epoch as u64,
                summary_id: summary,
                model: start.model.clone(),
                pending_call_ids: pending_calls.keys().cloned().collect(),
                pending_input_ids,
            },
        };
        // Calculate visibility in the same repeatable read as hydration.
        // Keep the full structure so Supervisor can independently validate
        // input identities, reject reused IDs and stamp the actual snapshot.
        let mut view = history.clone();
        view.project_for(&mut prepared_candidate)
            .map_err(|_| CoreError::Invalid)?;
        if start.mode != Mode::Maintain {
            start.prepared_handover = prepared_candidate.clone();
        }
        let conn_id: Option<String> = if run.task.is_some() {
            get!(
                self,
                "SELECT model_connection_id FROM app.task_runs WHERE id=$1",
                &run.id
            )
            .and_then(|(c,): (Option<String>,)| c)
        } else {
            None
        };
        start.compaction_state = Some(
            self.compaction_state_for_model(
                &run.conversation,
                Some(&run.runtime),
                Some(&start.model),
                conn_id.as_deref(),
                prepared_candidate.as_ref(),
            )
            .await?,
        );
        let hydrate: Vec<i64> = view
            .events
            .iter()
            .filter(|r| {
                !matches!(
                    r.event,
                    Event::Redaction { .. } | Event::Branch { .. } | Event::SessionStart { .. }
                )
            })
            .map(|r| r.seq as i64)
            .collect();
        drop(view);
        self.hydrate_session(&mut history, &hydrate).await?;
        Ok(RunSpec {
            context: self.context().clone(),
            history,
            pending_calls,
            run_id: run.id.clone(),
            generation: run.generation as u64,
            start,
        })
    }
}

impl PgWrite {
    /// Protocol validation precedes this CAS. Check the persisted predecessor
    /// and all input identities again, then commit before emitting an Ack.
    pub async fn checkpoint_run(
        &mut self,
        run: &Run,
        key: &str,
        snapshot: &mut Snapshot,
        ports: &Ports,
    ) -> Result<i64> {
        let digest = hash(&serde_json::to_string(&*snapshot).map_err(|_| CoreError::Invalid)?);
        self.record_checkpoint(run, key, snapshot, ports, &digest, &mut None)
            .await
    }

    pub(super) async fn record_checkpoint(
        &mut self,
        run: &Run,
        key: &str,
        snapshot: &mut Snapshot,
        ports: &Ports,
        digest: &str,
        expected_base: &mut Option<String>,
    ) -> Result<i64> {
        let current = self.assert_run(run).await?;
        let (base, prior, saved): (String, Option<String>, Option<i64>) = get!(
            self,
            "SELECT l.checkpoint_id,r.digest,r.through FROM app.run_lease l
             LEFT JOIN app.runtime_receipt r ON r.wid=l.wid AND r.run_id=l.run_id AND r.kind='checkpoint' AND r.request_id=$2
             WHERE l.run_id=$1 AND l.through=$3 AND l.generation=$4 AND l.owner_epoch=$5",
            &run.id,key,current,run.generation,number(self.fence().epoch())?
        ).ok_or(CoreError::StaleFence)?;
        if let (Some(old), Some(through)) = (prior, saved) {
            return if old == digest {
                Ok(through)
            } else {
                Err(CoreError::InputMismatch)
            };
        }
        // A busy retry must not silently rebase a metadata-only write.
        if expected_base.as_ref().is_some_and(|prior| prior != &base) {
            return Err(CoreError::StaleFence);
        }
        let base = expected_base.get_or_insert(base);
        ports.sanitize(self, run, snapshot).await?;
        self.persist_checkpoint(run, key, snapshot, digest, current, base)
            .await
    }

    async fn persist_checkpoint(
        &mut self,
        run: &Run,
        key: &str,
        snapshot: &Snapshot,
        digest: &str,
        current: i64,
        base: &str,
    ) -> Result<i64> {
        let cp = &snapshot.checkpoint;
        let through = number(cp.through)?;
        if cp.conversation_id != run.conversation
            || key.is_empty()
            || through - current != snapshot.events.len() as i64
        {
            return Err(CoreError::Conflict);
        }
        let progress = number(snapshot.progress_length)?;
        let (head, epoch, branch, mut keep): (String, i64, String, i64) = get!(
            self,
            "SELECT branch_head,privacy_epoch,branch_id,first_kept FROM app.session_checkpoint
             WHERE conversation_id=$1 AND through=$2",
            &run.conversation,
            current
        )
        .ok_or(CoreError::StaleFence)?;
        if number(cp.privacy_epoch)? != epoch || cp.branch_id != branch {
            return Err(CoreError::StaleFence);
        }

        let mut parent = &head;
        let mut costs = Vec::with_capacity(snapshot.events.len());
        let mut calls = Vec::new();
        let mut entries = Vec::new();
        let mut providers = Vec::new();
        let mut digests = Vec::new();
        let mut results = Vec::new();
        let mut result_entries = Vec::new();
        for (index, event) in snapshot.events.iter().enumerate() {
            event
                .check(current as u64 + index as u64 + 1)
                .map_err(|_| CoreError::Invalid)?;
            if event.parent_id.as_ref() != Some(parent) || event.conversation_id != run.conversation
            {
                return Err(CoreError::Conflict);
            }
            if let Event::Input {
                request_hash,
                input_seq,
                content,
                ..
            } = &event.event
            {
                let valid:bool=val!(self,"SELECT EXISTS(SELECT FROM app.conversation_inputs WHERE id=$1 AND task_id=$2 AND status='accepted'
                     AND request_hash=$3 AND input_seq=$4 AND content_json::jsonb->>'text'=$5)",&event.event_id,&run.task,request_hash,number(*input_seq)?,
                     content.iter().filter_map(|p|if let Content::Text{text}=p{Some(text.as_str())}else{None}).collect::<String>());
                if !valid {
                    return Err(CoreError::InputMismatch);
                }
            }
            costs.push(event_cost(&event.event)?);
            parent = &event.event_id;
            if let Event::ToolResult(result) = &event.event {
                results.push(result.call_id.as_str());
                result_entries.push(parent.as_str());
            }
            for call in event.event.calls() {
                run.task.as_ref().ok_or(CoreError::Forbidden)?;
                calls.push(call.call_id.as_str());
                entries.push(parent.as_str());
                providers.push(call.provider_id.as_str());
                digests.push(hash(
                    &json!(["proposal", run.runtime, parent, call.provider_id]).to_string(),
                ));
            }
        }
        if parent != &cp.branch_head {
            return Err(CoreError::Conflict);
        }

        // SQLx encodes the sanitized events at bind time, before touching
        // the task. Keep the task first in the write order: stop discards
        // input deliveries and withdrawal can append at this very same seq.
        let append = sqlx::query(
            "WITH appended AS (
               INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,source_ref,created_ms,work_tokens)
               SELECT app.current_wid(),$1,$2::bigint+pos,e->>'event_id',e->>'parent_id',1,
                      e->>'kind',e->'payload',e->>'source_ref',(e->>'created_ms')::bigint,cost
               FROM unnest($3::jsonb[],$4::bigint[]) WITH ORDINALITY AS batch(e,cost,pos)
               RETURNING wid,conversation_id,event_id)
             INSERT INTO app.chat_provenance(wid,conversation_id,event_id,task_id)
             SELECT wid,conversation_id,event_id,$5 FROM appended WHERE $5::text IS NOT NULL",
        )
        .bind(&run.conversation)
        .bind(current)
        .bind(snapshot.events.iter().map(sqlx::types::Json).collect::<Vec<_>>())
        .bind(costs)
        .bind(&run.task);

        if let Some(task) = &run.task {
            self.advance_execution(task, run.generation).await?;
        }
        if !snapshot.events.is_empty() {
            append.execute(self.connection()).await.map_err(db_error)?;
        }
        if !calls.is_empty() && exec!(self,
            "INSERT INTO app.runtime_proposal(wid,call_id,conversation_id,event_id,task_id,provider_id)
             SELECT app.current_wid(),p.call_id,$1,p.event_id,$2,p.provider_id
             FROM unnest($3::text[],$4::text[],$5::text[],$6::text[]) AS p(call_id,event_id,provider_id,digest)
             WHERE NOT EXISTS(SELECT FROM app.retired_call_keys k WHERE k.digest=p.digest)
               AND NOT EXISTS(SELECT FROM app.tool_calls c WHERE c.id=p.call_id)",
            &run.conversation,&run.task,&calls,&entries,&providers,&digests) != calls.len() as u64 {
            return Err(CoreError::Conflict);
        }
        for event in &snapshot.events {
            match &event.event {
                Event::Handover { keep_from, .. } => {
                    keep = val!(
                        self,
                        "SELECT seq FROM app.session_event WHERE conversation_id=$1 AND event_id=$2 AND seq<=$3",
                        &run.conversation,
                        keep_from, number(event.seq)?
                    )
                }
                Event::Summary { through, .. } => {
                    keep = val!(
                        self,
                        "SELECT seq FROM app.session_event WHERE conversation_id=$1 AND seq>$2 AND seq<=$3
                           AND kind NOT IN ('session_start','branch','excerpt')
                           AND (kind<>'redaction' OR (payload->>'reason'<>'deleted' AND payload->'event_ids' ? event_id))
                           ORDER BY seq LIMIT 1",
                        &run.conversation,
                        number(*through)?, number(event.seq)?
                    )
                }
                _ => (),
            }
        }
        if !results.is_empty() {
            // Preserve first-pending-result semantics in event order.
            exec!(self, "UPDATE app.runtime_deliveries d SET status='applied',applied_at=$1,runtime_entry_id=r.entry
                FROM (SELECT DISTINCT ON (call_id) call_id,entry
                      FROM unnest($2::text[],$3::text[]) WITH ORDINALITY AS b(call_id,entry,pos)
                      ORDER BY call_id,pos) r
                WHERE d.tool_call_id=r.call_id AND d.runtime_session_id=$4 AND d.status='pending'",
                now(),&results,&result_entries,&run.runtime);
        }
        if cp.summary_id.is_none() {
            keep = 0
        }
        if keep > 0 {
            // Do not split a tool exchange or cut away a still pending input.
            keep=val!(self,"WITH sources AS (
                 SELECT event_id FROM app.runtime_proposal WHERE conversation_id=$1 AND call_id=ANY($4)
                 UNION ALL SELECT p.event_id FROM app.session_event r JOIN app.runtime_proposal p ON p.call_id=r.payload->>'callId'
                   AND p.conversation_id=r.conversation_id WHERE r.conversation_id=$1 AND r.kind='tool_result' AND r.seq>=$2
                 UNION ALL SELECT unnest($3::text[]))
               SELECT least($2,coalesce(min(e.seq),$2)) FROM sources JOIN app.session_event e USING(event_id)
                 WHERE e.conversation_id=$1",&run.conversation,keep,&cp.pending_input_ids,&cp.pending_call_ids);
        }
        // The predecessor was read optimistically. Reconfirm its privacy
        // fence after any wait on the task, including zero-event updates.
        if exec!(self,"INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,summary_id,model,pending_input_ids,privacy_epoch,
           branch_id,applied_input_ids,consumed_input_ids,progress_length,first_kept)
           SELECT wid,$1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12 FROM app.session_checkpoint
           WHERE conversation_id=$1 AND through=$13 AND privacy_epoch=$7 AND branch_id=$8 AND branch_head=$14
           ON CONFLICT(wid,conversation_id,through) DO UPDATE SET pending_input_ids=excluded.pending_input_ids,applied_input_ids=excluded.applied_input_ids,
           consumed_input_ids=excluded.consumed_input_ids,progress_length=excluded.progress_length,model=excluded.model
           WHERE session_checkpoint.privacy_epoch=excluded.privacy_epoch AND session_checkpoint.branch_id=excluded.branch_id
             AND session_checkpoint.branch_head=excluded.branch_head",
           &run.conversation,through,parent,&cp.summary_id,&cp.model,&cp.pending_input_ids,epoch,&branch,&snapshot.applied_input_ids,&snapshot.consumed_input_ids,progress,keep,current,&head) != 1 {
            return Err(CoreError::StaleFence);
        }
        if exec!(
            self,
            "UPDATE app.session_branch SET head_id=$1 WHERE conversation_id=$2 AND branch_id=$3 AND head_id=$4",
            parent,
            &run.conversation,
            &branch,
            &head
        ) != 1
        {
            return Err(CoreError::StaleFence);
        }
        exec!(
            self,
            "DELETE FROM app.pending_tool WHERE conversation_id=$1 AND through<=$2",
            &run.conversation,
            through
        );
        if !cp.pending_call_ids.is_empty()
            && exec!(
                self,
                "INSERT INTO app.pending_tool(wid,conversation_id,through,call_id,event_id)
             SELECT wid,conversation_id,$1,call_id,event_id FROM app.runtime_proposal
             WHERE call_id=ANY($2) AND conversation_id=$3",
                through,
                &cp.pending_call_ids,
                &run.conversation
            ) != cp.pending_call_ids.len() as u64
        {
            return Err(CoreError::Invalid);
        }
        if !snapshot.applied_input_ids.is_empty() {
            exec!(self,"UPDATE app.runtime_input_deliveries d SET status=CASE WHEN d.input_id=ANY($2) THEN 'consumed' ELSE 'applied' END,
            runtime_entry_id=d.input_id,applied_at=coalesce(applied_at,$3),consumed_at=CASE WHEN d.input_id=ANY($2) THEN $3 END
            FROM app.conversation_inputs i WHERE i.id=d.input_id AND d.input_id=ANY($1) AND i.task_id=$4 AND d.status IN ('pending','applied')",
            &snapshot.applied_input_ids,&snapshot.consumed_input_ids,now(),&run.task);
        }
        // A metadata-only checkpoint can leave through unchanged. Compare
        // both predecessor fields and receipt the exact winning lease update.
        if exec!(
            self,
            "WITH advanced AS (
             UPDATE app.run_lease l SET through=$1,checkpoint_id=$2
             WHERE run_id=$3 AND generation=$4 AND through=$5 AND owner_epoch=$6 AND deadline_ms>$7
               AND checkpoint_id=$8 AND task_id IS NOT DISTINCT FROM $9 AND conversation_id=$10 AND runtime_id=$11
               AND (task_id IS NULL OR EXISTS(SELECT FROM app.tasks t WHERE t.id=l.task_id
                AND t.status='running' AND t.run_generation=l.generation AND t.ended_at IS NULL
                AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=t.id)
                AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=t.id)))
             RETURNING wid,run_id,checkpoint_id,through)
             INSERT INTO app.runtime_receipt(wid,run_id,request_id,through,digest,kind)
             SELECT wid,run_id,checkpoint_id,through,$12,'checkpoint' FROM advanced",
            through,key,&run.id,run.generation,current,number(self.fence().epoch())?,now(),
            base,&run.task,&run.conversation,&run.runtime,digest
        ) != 1
        {
            return Err(CoreError::StaleFence);
        }
        Ok(through)
    }
}

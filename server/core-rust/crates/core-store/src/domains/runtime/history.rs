use super::*;

impl<M: Send> crate::postgres::PgTx<M> {
    /// Checks whether any unended task run currently references a model connection.
    pub async fn model_connection_running(&mut self, connection_id: &str) -> Result<bool> {
        Ok(val!(
            self,
            "SELECT EXISTS(SELECT FROM app.task_runs WHERE wid=app.current_wid() AND model_connection_id=$1 AND ended_at IS NULL)",
            connection_id
        ))
    }

    /// Checks whether a task or conversation originates from an external channel
    /// (Feishu, WeCom, or public/group topic) where secret fill/reveal cards are blocked.
    pub async fn is_external_channel_task(
        &mut self,
        task_id: &str,
        conversation_id: &str,
    ) -> Result<bool> {
        Ok(val!(
            self,
            "SELECT EXISTS(SELECT FROM app.chat_external WHERE conversation_id=$2)
                OR EXISTS(SELECT FROM app.personal_feishu_messages WHERE wid=app.current_wid() AND state='routed' AND (task_id=$1 OR conversation_id=$2))
                OR EXISTS(SELECT FROM app.personal_wecom_task_origins WHERE wid=app.current_wid() AND task_id=$1)
                OR EXISTS(SELECT FROM app.personal_wecom_messages WHERE wid=app.current_wid() AND task_id=$1)",
            task_id,
            conversation_id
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

    /// Checks whether a task runs in a public/group audience (used by Stock Finance).
    pub async fn is_public_audience_task(
        &mut self,
        task_id: &str,
        conversation_id: &str,
    ) -> Result<bool> {
        if val!(
            self,
            "SELECT EXISTS(SELECT FROM app.agent_topics WHERE wid=app.current_wid() AND conversation_id=$2 AND audience='public')
                OR EXISTS(SELECT FROM app.chat_external WHERE conversation_id=$2)
                OR EXISTS(SELECT FROM app.group_task_origins WHERE wid=app.current_wid() AND task_id=$1)
                OR EXISTS(SELECT FROM app.personal_feishu_messages WHERE wid=app.current_wid() AND state='routed' AND chat_type='group' AND (task_id=$1 OR conversation_id=$2))",
            task_id,
            conversation_id
        ) {
            return Ok(true);
        }
        Ok(self
            .wecom_origin(task_id)
            .await?
            .is_some_and(|o| o["chat_type"] == "group"))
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
        rows.into_iter()
            .map(|(event_id, n, kind, request_hash, text)| {
                Ok(Input {
                    event_id,
                    seq: n.try_into().map_err(|_| CoreError::Invalid)?,
                    request_hash,
                    delivery: match kind.as_str() {
                        "start" => Delivery::Prompt,
                        "steer" => Delivery::Steer,
                        "supplement" => Delivery::Supplement,
                        _ => return Err(CoreError::Invalid),
                    },
                    content: vec![Content::Text { text }],
                })
            })
            .collect()
    }
    pub async fn run_alive(&mut self, run: &Run) -> Result<bool> {
        let valid:bool=val!(self,"SELECT EXISTS(SELECT FROM app.run_lease l WHERE run_id=$1 AND generation=$2
            AND (task_id IS NULL OR EXISTS (SELECT FROM app.tasks t WHERE t.id=l.task_id AND t.status='running' AND t.run_generation=l.generation)))",&run.id,run.generation);
        Ok(valid)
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
        start.prepared_handover = if start.mode == Mode::Maintain {
            None
        } else {
            self.prepared(&run.conversation).await?
        };
        start.blocked_ranges = self.blocked(&run.runtime).await?;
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
        view.project_for(&mut start.prepared_handover)
            .map_err(|_| CoreError::Invalid)?;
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
        let current = self.assert_run(run).await?;
        let digest = hash(&serde_json::to_string(snapshot).map_err(|_| CoreError::Invalid)?);
        let prior: Option<(String, i64)> = get!(
            self,
            "SELECT digest,through FROM app.runtime_receipt WHERE run_id=$1 AND kind='checkpoint' AND request_id=$2",
            &run.id,
            key
        );
        if let Some((old, through)) = prior {
            return if old == digest {
                Ok(through)
            } else {
                Err(CoreError::InputMismatch)
            };
        }
        ports.sanitize(self, run, snapshot).await?;
        let cp = &snapshot.checkpoint;
        let through = number(cp.through)?;
        if cp.conversation_id != run.conversation
            || key.is_empty()
            || through - current != snapshot.events.len() as i64
        {
            return Err(CoreError::Conflict);
        }
        let (mut parent, epoch, branch, mut keep): (String, i64, String, i64) = get!(
            self,
            "SELECT branch_head,privacy_epoch,branch_id,first_kept FROM app.session_checkpoint
          WHERE conversation_id=$1 AND through=$2 FOR UPDATE",
            &run.conversation,
            current
        )
        .ok_or(CoreError::StaleFence)?;
        if number(cp.privacy_epoch)? != epoch || cp.branch_id != branch {
            return Err(CoreError::StaleFence);
        }
        for (index, event) in snapshot.events.iter().enumerate() {
            event
                .check(current as u64 + index as u64 + 1)
                .map_err(|_| CoreError::Invalid)?;
            if event.parent_id.as_ref() != Some(&parent)
                || event.conversation_id != run.conversation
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
            let value = serde_json::to_value(&event.event).map_err(|_| CoreError::Invalid)?;
            exec!(self,"INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,source_ref,created_ms,work_tokens)
                VALUES(app.current_wid(),$1,$2,$3,$4,1,$5,$6,$7,$8,$9)",&run.conversation,number(event.seq)?,&event.event_id,&parent,
                value["kind"].as_str().ok_or(CoreError::Invalid)?,&value["payload"],&event.source_ref,event.created_ms,event_cost(&event.event)?);
            parent.clone_from(&event.event_id);
            if let Some(task) = &run.task {
                exec!(
                    self,
                    "INSERT INTO app.chat_provenance(wid,conversation_id,event_id,task_id) VALUES(app.current_wid(),$1,$2,$3)",
                    &run.conversation,
                    &parent,
                    task
                );
            }
            for call in event.event.calls() {
                let task = run.task.as_ref().ok_or(CoreError::Forbidden)?;
                let retired: bool = val!(
                    self,
                    "SELECT EXISTS(SELECT FROM app.retired_call_keys WHERE digest=$1) OR EXISTS(SELECT FROM app.tool_calls WHERE id=$2)",
                    hash(&json!(["proposal", run.runtime, parent, call.provider_id]).to_string()),
                    &call.call_id
                );
                if retired {
                    return Err(CoreError::Conflict);
                }
                exec!(
                    self,
                    "INSERT INTO app.runtime_proposal VALUES(app.current_wid(),$1,$2,$3,$4,$5)",
                    &call.call_id,
                    &run.conversation,
                    &parent,
                    task,
                    &call.provider_id
                );
            }
            match &event.event {
                Event::Handover { keep_from, .. } => {
                    keep = val!(
                        self,
                        "SELECT seq FROM app.session_event WHERE conversation_id=$1 AND event_id=$2",
                        &run.conversation,
                        keep_from
                    )
                }
                Event::Summary { through, .. } => {
                    keep = val!(
                        self,
                        "SELECT seq FROM app.session_event WHERE conversation_id=$1 AND seq>$2
                           AND kind NOT IN ('session_start','branch','excerpt')
                           AND (kind<>'redaction' OR (payload->>'reason'<>'deleted' AND payload->'event_ids' ? event_id))
                           ORDER BY seq LIMIT 1",
                        &run.conversation,
                        number(*through)?
                    )
                }
                Event::ToolResult(result) => {
                    exec!(self,"UPDATE app.runtime_deliveries SET status='applied',applied_at=$1,runtime_entry_id=$2
                     WHERE tool_call_id=$3 AND runtime_session_id=$4 AND status='pending'",now(),&parent,&result.call_id,&run.runtime);
                }
                _ => (),
            }
        }
        if parent != cp.branch_head {
            return Err(CoreError::Conflict);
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
        exec!(self,"INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,summary_id,model,pending_input_ids,privacy_epoch,
           branch_id,applied_input_ids,consumed_input_ids,progress_length,first_kept) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
           ON CONFLICT(wid,conversation_id,through) DO UPDATE SET pending_input_ids=excluded.pending_input_ids,applied_input_ids=excluded.applied_input_ids,
           consumed_input_ids=excluded.consumed_input_ids,progress_length=excluded.progress_length,model=excluded.model",
           &run.conversation,through,&parent,&cp.summary_id,&cp.model,&cp.pending_input_ids,epoch,&branch,&snapshot.applied_input_ids,&snapshot.consumed_input_ids,number(snapshot.progress_length)?,keep);
        exec!(
            self,
            "UPDATE app.session_branch SET head_id=$1 WHERE conversation_id=$2 AND branch_id=$3",
            &parent,
            &run.conversation,
            &branch
        );
        exec!(
            self,
            "DELETE FROM app.pending_tool WHERE conversation_id=$1 AND through<=$2",
            &run.conversation,
            through
        );
        for call in &cp.pending_call_ids {
            if exec!(self,"INSERT INTO app.pending_tool(wid,conversation_id,through,call_id,event_id)
              SELECT wid,conversation_id,$1,call_id,event_id FROM app.runtime_proposal WHERE call_id=$2 AND conversation_id=$3",through,call,&run.conversation)!=1{return Err(CoreError::Invalid)}
        }
        exec!(self,"UPDATE app.runtime_input_deliveries d SET status=CASE WHEN d.input_id=ANY($2) THEN 'consumed' ELSE 'applied' END,
            runtime_entry_id=d.input_id,applied_at=coalesce(applied_at,$3),consumed_at=CASE WHEN d.input_id=ANY($2) THEN $3 END
            FROM app.conversation_inputs i WHERE i.id=d.input_id AND d.input_id=ANY($1) AND i.task_id=$4 AND d.status IN ('pending','applied')",
            &snapshot.applied_input_ids,&snapshot.consumed_input_ids,now(),&run.task);
        exec!(
            self,
            "UPDATE app.run_lease SET through=$1,checkpoint_id=$2 WHERE run_id=$3",
            through,
            key,
            &run.id
        );
        exec!(
            self,
            "INSERT INTO app.runtime_receipt VALUES(app.current_wid(),$1,$2,$3,$4,'checkpoint')",
            &run.id,
            key,
            through,
            digest
        );
        Ok(through)
    }
}

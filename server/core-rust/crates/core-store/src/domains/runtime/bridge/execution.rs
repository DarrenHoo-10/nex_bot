use super::{workspace::dependency, *};
use core_domain::domains::runtime::catalog;
use core_domain::ports::Call;

impl TaskModels<PgWrite> for Workspace {
    fn task_model<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        bot: &'a str,
        task: &'a str,
        selection: &'a Value,
    ) -> Pending<'a, TaskModel> {
        Box::pin(async move {
            let cfg = self.model_for(tx, bot, Some(task), Some(selection)).await?;
            let (api_protocol, auth_scheme) = match cfg.selection.provider.as_str() {
                "openai" => (ApiProtocol::OpenaiCompletions, AuthScheme::Bearer),
                "anthropic" => (
                    ApiProtocol::AnthropicMessages,
                    if cfg.api_key.starts_with("sk-ant-oat") {
                        AuthScheme::AnthropicOauth
                    } else {
                        AuthScheme::XApiKey
                    },
                ),
                _ => return Err(CoreError::Invalid),
            };
            let limit = |n: i64| u32::try_from(n).map_err(|_| CoreError::Invalid);
            Ok(TaskModel {
                selection: cfg.selection,
                version: cfg.version,
                api_protocol,
                auth_scheme,
                image_input: cfg.image_input,
                context_window: limit(cfg.context_window)?,
                max_output_tokens: limit(cfg.max_output_tokens)?,
                context_budget: Some(limit(cfg.context_budget)?),
                calibration: Some(cfg.ratio),
                calibration_trusted: cfg.trusted,
            })
        })
    }
}

impl Workspace {
    async fn prompt(
        &self,
        tx: &mut PgWrite,
        conversation: &str,
        bot: &str,
        task: Option<&str>,
    ) -> Result<catalog::Prompt> {
        let (profile,iso):(Value,String)=get!(tx,"SELECT jsonb_build_object('id',b.id,'name',b.name,'instructions',b.instructions),
            to_char(clock_timestamp() AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')
            FROM app.conversations c JOIN app.bots b ON (b.wid,b.id)=(c.wid,c.bot_id)
            WHERE c.wid=app.current_wid() AND c.id=$1 AND c.status='open' AND b.id=$2 AND b.owner_user_id='local-owner' AND b.status='active'",
            conversation,bot).ok_or(CoreError::Forbidden)?;
        use core_domain::domains::runtime::source::Source;
        let caller = match task {
            Some(id) => Some((id, tx.tool_caller(id).await?)),
            None => None,
        };
        let public = caller.as_ref().is_some_and(|(_, c)| c.public);
        let external = caller.as_ref().is_none_or(|(_, c)| {
            c.channel.is_some()
                || matches!(
                    c.source,
                    Source::ExternalBot
                        | Source::ChannelOwner
                        | Source::ChannelOther
                        | Source::Unknown
                        | Source::Finance
                )
        });
        let grants = self
            .tool_grants(tx, bot, caller.as_ref().map(|(id, c)| (*id, c)))
            .await?;
        let note:String=val!(tx,"SELECT coalesce(string_agg(n.text,E'\\n' ORDER BY n.seq),'') FROM app.conversation_note_items n WHERE n.conversation_id=$1 AND n.bot_id=$2 AND n.deleted_at IS NULL
              AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=n.task_id)",conversation,bot);
        let masks = tx.vault_masks(&self.vault).await?;
        let private = !public && !external;
        Ok(catalog::Prompt {
            grants,
            profile: masks.mask_deep(&profile).0,
            peers: json!([]),
            peer_status: json!({}),
            devices: json!([]),
            skills: json!([]),
            connectors: json!([]),
            memory: String::new(),
            history: String::new(),
            topic_note: if private {
                masks.redact(&note)
            } else {
                String::new()
            },
            topic_volatile: String::new(),
            finance_evidence: String::new(),
            iso,
            zone: self.zone.clone(),
            kept: String::new(),
            external,
            public,
            group: None,
            discussion: false,
            public_child: false,
        })
    }
}

impl ToolResultMask<PgWrite> for Workspace {
    fn mask_result<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        id: &'a str,
        r: &'a mut ToolResult,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            if r.call_id != id {
                return Err(CoreError::Forbidden);
            }
            r.result = tx.vault_masks(&self.vault).await?.mask_deep(&r.result).0;
            Ok(())
        })
    }
}
impl<M: Send> ToolRecheck<PgTx<M>> for Workspace {
    fn recheck<'a>(&'a self, tx: &'a mut PgTx<M>, op: &'a Operation) -> Pending<'a, ()> {
        Box::pin(async move { self.verify_tool(tx, op).await.map(|_| ()) })
    }
}

impl Dependencies<PgWrite> for Workspace {
    fn run_options<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        work: &'a Candidate,
    ) -> Pending<'a, RunOptions> {
        Box::pin(async move {
            let prompt = self
                .prompt(tx, &work.conversation, &work.bot, work.task.as_deref())
                .await?;
            let (system_prompt, volatile_prompt) = prompt.parts()?;
            Ok(RunOptions {
                deadline: now() + 30 * 60 * 1000,
                tools: vec![],
                policy_ref: hash(&system_prompt),
                system_prompt,
                volatile_prompt,
                opening_gap: None,
                handover_idle_timeout_ms: None,
                handover_total_timeout_ms: None,
                handover_extended_timeout_ms: None,
                restrict_private_network: true,
                allowed_private_model_hosts: self.allowed_private_model_hosts.clone(),
            })
        })
    }
    fn permit<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        _purpose: Purpose,
        model: &'a str,
        tokens: u32,
    ) -> Pending<'a, Permit> {
        Box::pin(async move {
            tx.assert_run(run).await?;
            let (task,):(String,)=get!(tx,"SELECT id FROM app.tasks WHERE conversation_id=$1 AND bot_id=$2 AND ($3::text IS NULL OR id=$3)
                ORDER BY created_at DESC,legacy_seq DESC LIMIT 1",&run.conversation,&run.bot,&run.task).ok_or(CoreError::Forbidden)?;
            let cfg = self.model_for(tx, &run.bot, Some(&task), None).await?;
            if cfg.selection.model != model || i64::from(tokens) > cfg.max_output_tokens {
                return Err(CoreError::Forbidden);
            }
            if run.task.is_some() {
                let valid: bool = val!(
                    tx,
                    "SELECT EXISTS(SELECT FROM app.task_runs WHERE id=$1 AND task_id=$2 AND bot_id=$3 AND model_connection_id=$4 AND model_connection_version=$5 AND model_id=$6 AND status='active')",
                    &run.id,
                    &task,
                    &run.bot,
                    &cfg.selection.connection_id,
                    cfg.version,
                    model
                );
                if !valid {
                    return Err(CoreError::StaleFence);
                }
            }
            let prompt = self
                .prompt(tx, &run.conversation, &run.bot, run.task.as_deref())
                .await?;
            Ok(Permit {
                credential: cfg.api_key.to_string(),
                expires_at: run.deadline.min(now() + 60000),
                prompt,
            })
        })
    }
    fn sanitize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        delta: &'a mut Snapshot,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            tx.assert_run(run).await?;
            let masks = tx.vault_masks(&self.vault).await?;
            for row in &mut delta.events {
                if row.conversation_id != run.conversation {
                    return Err(CoreError::Forbidden);
                }
                match &mut row.event {
                    Event::Assistant { content }
                    | Event::Notice { content, .. }
                    | Event::Summary { content, .. }
                    | Event::Excerpt { content, .. } => {
                        for item in content {
                            match item {
                                Content::Text { text } => *text = masks.redact(text),
                                Content::ToolResult(r) => r.result = masks.mask_deep(&r.result).0,
                                Content::ToolRequest(c)
                                    if masks.contains(&json!(c.arguments).to_string()) =>
                                {
                                    return Err(CoreError::Forbidden);
                                }
                                _ => (),
                            }
                        }
                    }
                    Event::ToolResult(r) => r.result = masks.mask_deep(&r.result).0,
                    Event::ToolRequest(c) if masks.contains(&json!(c.arguments).to_string()) => {
                        return Err(CoreError::Forbidden);
                    }
                    Event::Handover { summary, .. } => *summary = masks.redact(summary),
                    _ => (),
                }
            }
            Ok(())
        })
    }
    fn visible<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        text: &'a str,
    ) -> Pending<'a, String> {
        Box::pin(async move {
            tx.assert_run(run).await?;
            tx.vault_redact(&self.vault, text).await
        })
    }
    fn authorize<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        intent: &'a Intent,
    ) -> Pending<'a, Authorization> {
        Box::pin(async move { self.authorize_tool(tx, run, intent).await })
    }
    fn approval<'a>(&'a self, tx: &'a mut PgWrite, op: &'a Operation) -> Pending<'a, ()> {
        Box::pin(async move {
            let facts = self.policy(tx, op, false).await?;
            tx.propose_approval(&op.call_id, &op.hash, facts.bot_version)
                .await?;
            Ok(())
        })
    }
    fn start_tool<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        op: &'a Operation,
        key: &'a EffectKey,
    ) -> Pending<'a, ()> {
        Box::pin(self.start_approved_tool(tx, op, key))
    }
    fn local<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        op: &'a Operation,
    ) -> Pending<'a, Option<ToolResult>> {
        Box::pin(async move { self.local_tool(tx, op).await })
    }
    fn outbound<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        op: &'a Operation,
    ) -> Pending<'a, Option<Outbound>> {
        self.tools.outbound(self, tx, op)
    }
    fn dispatch<'a>(&'a self, op: &'a Operation, call: &'a Call) -> Pending<'a, Dispatch> {
        self.tools.dispatch(op, call)
    }
    fn media<'a>(
        &'a self,
        _: &'a Run,
        _: &'a str,
        _: u64,
        _: u32,
        _: &'a Call,
    ) -> Pending<'a, (String, bool)> {
        Box::pin(async { Err(dependency("D14 model media")) })
    }
    fn context<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        run: &'a Run,
        covered: &'a [String],
    ) -> Pending<'a, HandoverInfo> {
        Box::pin(async move {
            tx.assert_run(run).await?;
            let items:Vec<(String,i64,String)>=rows!(tx,"SELECT id,updated_at,text FROM app.conversation_note_items n WHERE conversation_id=$1 AND bot_id=$2 AND deleted_at IS NULL
            AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=n.task_id) ORDER BY seq",&run.conversation,&run.bot);
            let text = items
                .iter()
                .map(|x| x.2.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            Ok(HandoverInfo {
                working_note: (!text.is_empty())
                    .then_some(tx.vault_redact(&self.vault, &text).await?),
                job_reports: Vec::new(),
                notes_snapshot: items.into_iter().map(|(k, v, _)| (k, v)).collect(),
                gathered_at: now(),
                entry_index: covered.to_vec(),
            })
        })
    }
    fn activate<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a Run,
        _: &'a Compact,
        _: &'a str,
    ) -> Pending<'a, Option<String>> {
        Box::pin(async { Err(dependency("D27 memory episode")) })
    }
    fn ended<'a>(&'a self, tx: &'a mut PgWrite, task: &'a str, _: &'a str) -> Pending<'a, ()> {
        Box::pin(async move {
            let bridge = self.bridge();
            tx.settle_job(&bridge, &self.vault, task).await?;
            tx.settle_routine(&bridge, task).await?;
            // Follow-up turns may have no task link (or an owner link).
            // The job owns settlement for the entire conversation.
            let origin: Option<String> = val!(tx,
                "SELECT (SELECT CASE WHEN j.id IS NOT NULL THEN 'job' ELSE l.origin END
                 FROM app.tasks t
                 LEFT JOIN app.agent_task_links l ON (l.wid,l.task_id,l.bot_id)=(t.wid,t.id,t.bot_id)
                 LEFT JOIN app.agent_jobs j ON (j.wid,j.conversation_id)=(t.wid,t.conversation_id)
                 WHERE t.wid=app.current_wid() AND t.id=$1)", task);
            tx.todo_task_ended(task, origin.as_deref()).await?;
            Ok(())
        })
    }
    fn retention<'a>(&'a self, tx: &'a mut PgWrite, id: &'a str) -> Pending<'a, Retention> {
        Box::pin(async move { tx.tool_retention(id).await })
    }
}

use super::*;
#[macro_use]
mod candidate;
mod maintenance;
use candidate::DueRun;

impl DueRun {
    /// Returns bot, bounded query and an opaque input-version key. Eligibility
    /// never relies on a successful directory/skills projection.
    pub async fn recall_query(
        &self,
        read: &mut PgRead,
        vault: &core_domain::domains::vault::VaultKey,
    ) -> Result<Option<(String, String, String)>> {
        if self.reason.is_some() {
            return Ok(None);
        }
        read.prepare_task_recall(
            &self.conversation,
            &self.bot,
            &self.task,
            self.generation.checked_add(1).ok_or(CoreError::Invalid)?,
            vault,
        )
        .await
    }

    pub async fn prepare_prompt(
        &self,
        read: &mut PgRead,
        vault: &core_domain::domains::vault::VaultKey,
    ) -> Result<()> {
        if self.reason.is_none() {
            read.prepare_task_prompt(
                &self.conversation,
                &self.bot,
                &self.task,
                self.generation.checked_add(1).ok_or(CoreError::Invalid)?,
                vault,
            )
            .await?;
        }
        Ok(())
    }

    // This is the claim's compare-and-set point. The initial recheck alone
    // cannot protect against a cancellation or reschedule during planning.
    async fn advance(&self, tx: &mut PgWrite, time: i64) -> Result<Option<i64>> {
        let row: Option<(i64,)> = if let Some(reason) = &self.reason {
            get!(
                tx,
                concat!(
                    "UPDATE app.runtime_maintenance_due SET generation=generation+1
                     WHERE conversation_id=$2 AND generation=$3 AND due_ms=$4 AND reason=$5 AND estimate=$6
                     AND EXISTS(", maintenance!(), " AND m.conversation_id=$2 AND last.id=$7 AND last.version=$8
                        AND r.id=$9 AND r.version=$10 AND coalesce(d.selection,'{}')=$11)
                     RETURNING generation"
                ),
                time, &self.conversation, self.generation, self.due, reason, self.estimate,
                &self.task, self.version, &self.runtime, self.runtime_version, &self.selection
            )
        } else {
            get!(
                tx,
                concat!(
                    "UPDATE app.tasks SET status='running',run_generation=run_generation+1,version=version+1 ",
                    eligible_chat!(),
                    " RETURNING run_generation"
                ),
                time,
                &self.task,
                self.generation,
                self.version,
                &self.conversation,
                &self.runtime,
                self.runtime_version,
                self.due,
                &self.selection
            )
        };
        Ok(row.map(|(generation,)| generation))
    }

    async fn defer(&self, tx: &mut PgWrite, next: i64) -> Result<()> {
        if let Some(reason) = &self.reason {
            exec!(tx, "UPDATE app.runtime_maintenance_due SET due_ms=$2
                WHERE conversation_id=$1 AND due_ms=$3 AND generation=$4 AND reason=$5 AND estimate=$6",
                &self.conversation,next,self.due,self.generation,reason,self.estimate);
        } else {
            exec!(
                tx,
                "UPDATE app.chat_dispatch SET due_ms=$2 WHERE task_id=$1 AND due_ms=$3
                AND EXISTS(SELECT FROM app.tasks WHERE id=$1 AND version=$4 AND run_generation=$5
                    AND status='queued' AND ended_at IS NULL)",
                &self.task,
                next,
                self.due,
                self.version,
                self.generation
            );
        }
        Ok(())
    }

    async fn publish_denial(&self, tx: &mut PgWrite, message: &str) -> Result<()> {
        let result = tx
            .publish_chat_at(
                Publication {
                    bot: &self.bot,
                    role: "system",
                    kind: "error",
                    content: message,
                    source: &format!("error:{}", self.task),
                    task: Some(&self.task),
                    conversation: Some(&self.conversation),
                    sender: None,
                },
                self.generation,
            )
            .await;
        self.check_denial(tx, result.map(|_| ())).await
    }

    // Job and routine settlement can publish a report from ports.ended
    // even when the claim itself did not send a direct owner message.
    async fn check_denial(&self, tx: &mut PgWrite, result: Result<()>) -> Result<()> {
        if !matches!(result, Err(CoreError::StaleFence)) {
            return result;
        }

        // Publication shares StaleFence with the workspace writer. Only a
        // confirmed task race in this still-authorized transaction is local.
        // A database P7001 aborts the transaction, so validation fails too.
        let fence = tx.fence().clone();
        let withdrawn = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM app.tasks t JOIN app.conversations c ON c.id=t.conversation_id
                 WHERE t.id=$5 AND t.bot_id=$6 AND t.conversation_id=$7
                   AND (t.run_generation<>$8 OR c.status='deleted'
                     OR EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=t.id)
                     OR EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=t.id)))
             FROM control.validate($1,$2,$3,$4)",
        )
        .bind(fence.cut_id())
        .bind(number(fence.cut_epoch())?)
        .bind(fence.owner_boot())
        .bind(number(fence.epoch())?)
        .bind(&self.task)
        .bind(&self.bot)
        .bind(&self.conversation)
        .bind(self.generation)
        .fetch_one(tx.connection())
        .await;
        if !matches!(withdrawn, Ok(true)) {
            return Err(CoreError::StaleFence);
        }
        // Roll back the failed task transition and discarded inputs even if
        // a caller catches the conflict. Dispatch backs off just this topic.
        tx.check_before_commit(std::sync::Arc::new(|| Err(CoreError::Conflict)));
        Err(CoreError::Conflict)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ClaimMetrics {
    pub queue_ms: Option<i64>,
    pub recall_ms: Option<i64>,
}

impl PgWrite {
    pub async fn claim_run(
        &mut self,
        maintenance: bool,
        ports: &Ports,
    ) -> Result<Option<(Run, StartRun)>> {
        let Some(candidate) = self.next_due(maintenance, &[]).await? else {
            return Ok(None);
        };
        self.claim_candidate_with_metrics(candidate, ClaimMetrics::default(), ports)
            .await
    }

    pub async fn claim_candidate(
        &mut self,
        candidate: DueRun,
        ports: &Ports,
    ) -> Result<Option<(Run, StartRun)>> {
        self.claim_candidate_with_metrics(candidate, ClaimMetrics::default(), ports)
            .await
    }

    pub async fn claim_candidate_with_metrics(
        &mut self,
        candidate: DueRun,
        metrics: ClaimMetrics,
        ports: &Ports,
    ) -> Result<Option<(Run, StartRun)>> {
        if !candidate.current(self).await? {
            return Ok(None);
        }
        let maintenance = candidate.reason.is_some();
        // An old recovery pass may have scheduled a failed or expired chat.
        // Discard that idle digest before resolving the inbox, prompt or model.
        if candidate.discard_stale_digest(self, now()).await? {
            return Ok(None);
        }
        let model_task = &candidate.task;
        let generation = candidate.generation;
        if self.retired_task(model_task).await? {
            // Keep the owner's task, selection, partial output and delivery receipts.
            candidate.defer(self, i64::MAX).await?;
            return Ok(None);
        }
        let owner = match self.authorize_inbox(&candidate.bot).await {
            Err(CoreError::Legacy { status: 404, .. }) if maintenance => {
                candidate.discard_maintenance(self).await?;
                return Ok(None);
            }
            other => other?,
        };
        let reason = candidate.reason.as_deref().map(|s| {
            if s == "budget" {
                MaintainReason::Budget
            } else {
                MaintainReason::Prepare
            }
        });
        let saved = self.saved_selection(model_task).await?;
        let needs_pin = saved.is_none();
        let mut work = Candidate {
            conversation: candidate.conversation.clone(),
            bot: candidate.bot.clone(),
            runtime: candidate.runtime.clone(),
            task: (!maintenance).then(|| model_task.clone()),
            selection: saved.unwrap_or_else(|| candidate.selection.clone()),
            reason,
            estimate: candidate.estimate,
        };
        let mut invalid_selection = false;
        let planned = async {
            let settings = ports.run_options(self, &work).await?;
            // Maintenance inherits the last task's pinned selection but has
            // no task principal, tool privileges or input delivery of its own.
            let model = ports
                .task_model(self, &work.bot, model_task, &work.selection)
                .await
                .map_err(|err| {
                    // Only local selection errors from the model resolver qualify.
                    // Never classify unrelated legacy HTTP errors as bad settings.
                    if matches!(err, CoreError::Legacy { status: 400 | 404 | 422, .. }) {
                        invalid_selection = true;
                        CoreError::Invalid
                    } else {
                        err
                    }
                })?;
            model.plan(settings)
        }
        .await;
        let mut plan = match planned {
            Ok(plan) => plan,
            Err(CoreError::Invalid) if maintenance && invalid_selection => {
                candidate.pause_model(self, work.selection["connectionId"].as_str()).await?;
                return Ok(None);
            }
            // A capacity/gate failure for one bot must not indefinitely hold
            // the head of the queue for unrelated conversations.
            Err(CoreError::Busy | CoreError::RateLimited | CoreError::Timeout) => {
                candidate
                    .defer(self, now() + if maintenance { 30000 } else { 2000 })
                    .await?;
                return Ok(None);
            }
            Err(
                error @ (CoreError::Forbidden
                | CoreError::Unauthorized
                | CoreError::NotFound
                | CoreError::Invalid),
            ) => {
                let message = if matches!(error, CoreError::Unauthorized | CoreError::Forbidden) {
                    "登录或权限已失效，请重新登录后发送新消息"
                } else {
                    failure_text(FailureCode::InvalidConfig)
                };
                if let Some(task) = &work.task {
                    if exec!(
                        self,
                        concat!(
                            "UPDATE app.tasks SET status='failed',ended_at=$1,result_summary=$10,version=version+1 ",
                            eligible_chat!()
                        ),
                        now(),
                        task,
                        generation,
                        candidate.version,
                        &work.conversation,
                        &work.runtime,
                        candidate.runtime_version,
                        candidate.due,
                        &candidate.selection,
                        message
                    ) == 1
                    {
                        exec!(self,"UPDATE app.runtime_input_deliveries SET status='discarded' WHERE status IN ('pending','applied') AND input_id IN
                         (SELECT id FROM app.conversation_inputs WHERE task_id=$1)",task);
                        let direct: bool = val!(
                            self,
                            "SELECT EXISTS(SELECT FROM app.agent_task_links WHERE task_id=$1 AND origin='owner')",
                            task
                        );
                        if direct {
                            candidate.publish_denial(self, message).await?;
                        }
                        exec!(
                            self,
                            "UPDATE app.inbox SET active_task_id=NULL WHERE active_task_id=$1",
                            task
                        );
                        self.audit_run("run.denied", "task", task, json!({"stage":"claim"}))
                            .await?;
                        let ended = ports.ended(self, task, "failed").await;
                        candidate.check_denial(self, ended).await?;
                        self.notify_on_commit(DUE);
                    }
                } else {
                    candidate.discard_maintenance(self).await?;
                }
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let time = now();
        if plan.start.deadline <= time {
            return Err(CoreError::Timeout);
        }
        let run_id = id();
        let Some(generation) = candidate.advance(self, time).await? else {
            return Ok(None);
        };
        if let Some(task) = &work.task {
            if needs_pin {
                self.remember_selection(task, &plan.selection).await?;
            }
            let queue_ms = metrics
                .queue_ms
                .or_else(|| Some(time.saturating_sub(candidate.created_at).max(0)));
            exec!(self,"INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,
               worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at,queue_ms,recall_ms)
               VALUES(app.current_wid(),$1,$2,'personal',$3,$4,$5,$6,$7,$1,$8,$9,$10,'active',$11,$12,$13)",
               &run_id,task,owner,&work.conversation,&work.bot,&work.runtime,generation,plan.selection.connection_id,plan.connection_version,&plan.start.model,time,queue_ms,metrics.recall_ms);
            self.adopt_legacy_calls(task).await?;
        } else {
            // maintenance_target can delete an unnecessary schedule. Only
            // let it act after winning this exact schedule's generation.
            if !self.maintenance_target(&mut work, &plan.start).await? {
                return Ok(None);
            }
            let recorded_reason = match (work.reason, candidate.reason.as_deref()) {
                (Some(MaintainReason::Budget), _) => "budget",
                (Some(MaintainReason::Prepare), Some("prepare")) => "prepare",
                _ => "digest",
            };
            exec!(self,"INSERT INTO app.maintenance_runs(wid,id,conversation_id,bot_id,runtime_session_id,model_id,reason,status,estimate,started_at)
                VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,'active',$7,$8)",&run_id,&work.conversation,&work.bot,&work.runtime,
                &plan.start.model,recorded_reason,work.estimate,time);
        }
        let through: i64 = val!(
            self,
            "SELECT through FROM app.session_checkpoint WHERE conversation_id=$1 ORDER BY through DESC LIMIT 1",
            &work.conversation
        );
        exec!(self,"INSERT INTO app.run_lease(wid,conversation_id,run_id,generation,task_id,runtime_id,owner_epoch,checkpoint_id,through,deadline_ms,created_ms)
          VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$2,$7,$8,$9)",&work.conversation,&run_id,generation,&work.task,&work.runtime,number(self.fence().epoch())?,through,plan.start.deadline,time);
        let run = Run {
            id: run_id,
            generation,
            task: work.task,
            bot: work.bot,
            conversation: work.conversation,
            runtime: work.runtime,
            through,
            deadline: plan.start.deadline,
        };
        self.bind_opening(&run, &plan.start).await?;
        plan.start.mode = if maintenance {
            Mode::Maintain
        } else {
            Mode::Answer
        };
        plan.start.maintain_reason = work.reason;
        plan.start.conversation_id.clone_from(&run.conversation);
        plan.start.task_id.clone_from(&run.task);
        plan.start.committed_through = through as u64;
        self.audit_run(
            "run.start",
            "run",
            &run.id,
            json!({"generation":generation,"task":run.task}),
        )
        .await?;
        Ok(Some((run, plan.start)))
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;

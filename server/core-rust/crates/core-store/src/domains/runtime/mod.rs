//! D08 PG state machine. No network calls while holding a transaction.
use crate::{
    ReadTx, WriteTx,
    domains::conversations::{DUE, Publication},
    postgres::{Attempt, Outcome, PgRead, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    access::{EffectKey, Principal},
    domains::{
        conversations::{READ_ONLY, invalid, now},
        runtime::*,
    },
    legacy_digest::{canonical, hash},
    ports::{Effect, RunOutcome, RunSpec},
    session::v1::{Checkpoint as SessionCheckpoint, Event, SessionEvent, Snapshot},
};
use core_wire::runner::v1::*;
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

pub type Ports = dyn Dependencies<PgWrite>;
fn id() -> String {
    Uuid::new_v4().to_string()
}
fn number(n: u64) -> Result<i64> {
    n.try_into().map_err(|_| CoreError::Invalid)
}
macro_rules! exec {
 ($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query($sql)$(.bind($v))*.execute($tx.connection()).await.map_err(db_error)?.rows_affected()};
}
macro_rules! get {
 ($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query_as($sql)$(.bind($v))*.fetch_optional($tx.connection()).await.map_err(db_error)?};
}
macro_rules! rows {
 ($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query_as($sql)$(.bind($v))*.fetch_all($tx.connection()).await.map_err(db_error)?};
}
macro_rules! val {
 ($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query_scalar($sql)$(.bind($v))*.fetch_one($tx.connection()).await.map_err(db_error)?};
}

mod signals;
pub use signals::RuntimeWatch;
mod batch;
pub mod state;
pub use batch::BatchProgress;
mod effects;
mod registration;
pub use registration::{ToolReceipt, UsageReceipt};
mod history;
mod lifecycle;
mod opening;
pub use effects::{AuthorizedToolImage, Reply};
mod compact;

impl<M: Send> crate::postgres::PgTx<M> {
    fn run_owner(&self) -> Result<Option<String>> {
        match self.context().principal() {
            Principal::Job(_) => Ok(None),
            _ => Ok(Some(
                core_domain::domains::conversations::user(self.context())?.to_owned(),
            )),
        }
    }

    // A task id is reused on resume. Verify both the lease and the live task,
    // including its owner, without touching the assistant's shared inbox.
    async fn run_through(
        &mut self,
        run: &Run,
        epoch: Option<i64>,
        live: bool,
    ) -> Result<Option<i64>> {
        let owner = self.run_owner()?;
        let row: Option<(i64,)> = get!(self, "SELECT l.through FROM app.run_lease l
            JOIN app.conversations c ON c.id=l.conversation_id AND c.bot_id=$6 AND c.status='open'
            JOIN app.bots b ON b.id=c.bot_id AND b.owner_user_id=c.owner_user_id AND b.status<>'deleted'
            WHERE l.run_id=$1 AND l.generation=$2 AND ($3::bigint IS NULL OR l.owner_epoch=$3)
            AND l.conversation_id=$4 AND l.runtime_id=$5 AND l.task_id IS NOT DISTINCT FROM $7
            AND ($8::text IS NULL OR b.owner_user_id=$8) AND (NOT $9 OR l.deadline_ms>$10)
            AND ((l.task_id IS NULL AND EXISTS(SELECT FROM app.maintenance_runs WHERE id=l.run_id AND status='active'))
             OR EXISTS (SELECT FROM app.tasks t WHERE t.id=l.task_id AND t.status='running'
                AND t.conversation_id=c.id AND t.bot_id=b.id AND t.owner_user_id=b.owner_user_id
                AND t.run_generation=l.generation AND t.ended_at IS NULL
                AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.id)
                AND NOT EXISTS(SELECT FROM app.memory_pending_targets p WHERE p.kind='tasks' AND p.target_id=t.id)))",
            &run.id,run.generation,epoch,&run.conversation,&run.runtime,&run.bot,&run.task,owner,live,now());
        Ok(row.map(|r| r.0))
    }
}

impl PgWrite {
    /// Shared append-only audit entry for all workspace domains. Supply only
    /// the domain's safe projection. Actor, workspace and time come from Core.
    /// The caller owns the transition and commit.
    pub async fn audit_run(
        &mut self,
        action: &str,
        kind: &str,
        key: &str,
        details: Value,
    ) -> Result<()> {
        let actor = match self.context().principal() {
            Principal::User(s) => Some(s.clone()),
            _ => None,
        };
        exec!(self,"INSERT INTO app.audit_records(wid,id,workspace_id,actor_user_id,action,entity_type,entity_id,details_json,created_at)
            VALUES(app.current_wid(),$1,'personal',$2,$3,$4,$5,$6,$7)",id(),actor,action,kind,key,details.to_string(),now());
        Ok(())
    }
    pub async fn assert_run(&mut self, run: &Run) -> Result<i64> {
        self.check_lease(run, true).await
    }

    async fn check_lease(&mut self, run: &Run, live: bool) -> Result<i64> {
        let epoch = number(self.fence().epoch())?;
        self.run_through(run, Some(epoch), live)
            .await?
            .ok_or(CoreError::StaleFence)
    }

    // A new invocation, proposal or dispatch changes what a stop must
    // cancel. Advance the concrete task's version with the generation
    // predicate, so a concurrent stop either sees the new work or wins
    // first. Never advance it for a stream batch or a receipt replay.
    async fn advance_execution(&mut self, task: &str, generation: i64) -> Result<()> {
        if exec!(
            self,
            "UPDATE app.tasks SET version=version+1 WHERE id=$1
            AND status='running' AND run_generation=$2 AND ended_at IS NULL",
            task,
            generation
        ) != 1
        {
            return Err(CoreError::StaleFence);
        }
        Ok(())
    }

    pub async fn claim_run(
        &mut self,
        maintenance: bool,
        ports: &Ports,
    ) -> Result<Option<(Run, StartRun)>> {
        type DueRow = (
            String,
            String,
            String,
            String,
            Value,
            Option<String>,
            i64,
            i64,
        );
        let candidate: Option<DueRow> = if maintenance {
            get!(self,"SELECT c.id,c.bot_id,r.id,last.id,coalesce(d.selection,'{}'),m.reason,m.estimate,m.generation FROM app.runtime_maintenance_due m
             JOIN app.conversations c ON m.conversation_id=c.id JOIN app.runtime_sessions r ON r.conversation_id=c.id AND r.status='active'
             JOIN LATERAL (SELECT id FROM app.tasks WHERE conversation_id=c.id ORDER BY created_at DESC,legacy_seq DESC LIMIT 1) last ON true
             JOIN app.agent_task_links a ON a.task_id=last.id AND a.origin='owner'
             LEFT JOIN app.chat_dispatch d ON d.task_id=last.id
             WHERE m.due_ms<=$1 AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=last.id)
             AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=last.id)
             AND c.status='open' AND NOT EXISTS(SELECT FROM app.tasks WHERE conversation_id=c.id AND ended_at IS NULL)
             AND NOT EXISTS(SELECT FROM app.agent_topic_inputs WHERE conversation_id=c.id AND status='pending')
             AND NOT EXISTS(SELECT FROM app.run_lease WHERE conversation_id=c.id)
             AND NOT EXISTS(SELECT FROM app.agent_topic_children WHERE conversation_id=c.id)
             ORDER BY m.due_ms LIMIT 1",now())
        } else {
            get!(self,"SELECT t.conversation_id,t.bot_id,r.id,t.id,d.selection,NULL::text,0::bigint,t.run_generation FROM app.tasks t
             JOIN app.chat_dispatch d ON d.task_id=t.id JOIN app.runtime_sessions r ON r.conversation_id=t.conversation_id AND r.status='active'
             WHERE t.status='queued' AND t.ended_at IS NULL AND d.due_ms<=$1 AND NOT EXISTS(SELECT FROM app.run_lease WHERE conversation_id=t.conversation_id)
             AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=t.id)
             AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=t.id)
             ORDER BY d.due_ms,t.created_at,t.legacy_seq LIMIT 1",now())
        };
        let Some((conversation, bot, runtime, model_task, selection, reason, estimate, generation)) =
            candidate
        else {
            return Ok(None);
        };
        if self.retired_task(&model_task).await? {
            // Park only the scheduler entry. Keep the task, its selection,
            // partial output and delivery receipts for the owner.
            if maintenance {
                exec!(
                    self,
                    "UPDATE app.runtime_maintenance_due SET due_ms=$2 WHERE conversation_id=$1",
                    &conversation,
                    i64::MAX
                );
            } else {
                exec!(
                    self,
                    "UPDATE app.chat_dispatch SET due_ms=$2 WHERE task_id=$1",
                    &model_task,
                    i64::MAX
                );
            }
            return Ok(None);
        }
        let owner = self.authorize_inbox(&bot).await?;
        let live: bool = val!(
            self,
            "SELECT EXISTS(SELECT FROM app.conversations c
           WHERE c.id=$1 AND c.bot_id=$2 AND c.status='open'
           AND NOT EXISTS(SELECT FROM app.run_lease WHERE conversation_id=$1))",
            &conversation,
            &bot
        );
        if !live {
            return Ok(None);
        }
        let reason = reason.map(|s| {
            if s == "budget" {
                MaintainReason::Budget
            } else {
                MaintainReason::Prepare
            }
        });
        let saved = self.saved_selection(&model_task).await?;
        let needs_pin = saved.is_none();
        let mut work = Candidate {
            conversation,
            bot,
            runtime,
            task: (!maintenance).then(|| model_task.clone()),
            selection: saved.unwrap_or(selection),
            reason,
            estimate,
        };
        let planned = async {
            let settings = ports.run_options(self, &work).await?;
            // Maintenance inherits the last task's pinned selection but has
            // no task principal, tool privileges or input delivery of its own.
            let model = ports
                .task_model(self, &work.bot, &model_task, &work.selection)
                .await?;
            model.plan(settings)
        }
        .await;
        let mut plan = match planned {
            Ok(plan) => plan,
            // A capacity/gate failure for one bot must not indefinitely hold
            // the head of the queue for unrelated conversations.
            Err(CoreError::Busy | CoreError::RateLimited | CoreError::Timeout) => {
                if let Some(task) = &work.task {
                    exec!(
                        self,
                        "UPDATE app.chat_dispatch SET due_ms=$2 WHERE task_id=$1",
                        task,
                        now() + 2000
                    );
                } else {
                    exec!(
                        self,
                        "UPDATE app.runtime_maintenance_due SET due_ms=$2 WHERE conversation_id=$1",
                        &work.conversation,
                        now() + 30000
                    );
                }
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
                        "UPDATE app.tasks SET status='failed',ended_at=$2,result_summary=$3,version=version+1 WHERE id=$1 AND status='queued' AND ended_at IS NULL AND run_generation=$4",
                        task,
                        now(),
                        message,
                        generation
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
                            self.publish_chat_at(
                                Publication {
                                    bot: &work.bot,
                                    role: "system",
                                    kind: "error",
                                    content: message,
                                    source: &format!("error:{task}"),
                                    task: Some(task),
                                    conversation: Some(&work.conversation),
                                    sender: None,
                                },
                                generation,
                            )
                            .await?;
                        }
                        exec!(
                            self,
                            "UPDATE app.inbox SET active_task_id=NULL WHERE active_task_id=$1",
                            task
                        );
                        self.audit_run("run.denied", "task", task, json!({"stage":"claim"}))
                            .await?;
                        ports.ended(self, task, "failed").await?;
                        self.notify_on_commit(DUE);
                    }
                } else {
                    exec!(
                        self,
                        "DELETE FROM app.runtime_maintenance_due WHERE conversation_id=$1",
                        &work.conversation
                    );
                }
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        if maintenance && !self.maintenance_target(&mut work, &plan.start).await? {
            return Ok(None);
        }
        let time = now();
        if plan.start.deadline <= time {
            return Err(CoreError::Timeout);
        }
        let run_id = id();
        let generation = if let Some(task) = &work.task {
            let row:Option<(i64,)>=get!(self,"UPDATE app.tasks SET status='running',run_generation=run_generation+1,version=version+1
              WHERE id=$1 AND status='queued' AND ended_at IS NULL AND run_generation=$2
              AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=$1)
              AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=$1)
              AND NOT EXISTS(SELECT FROM app.run_lease WHERE conversation_id=$3)
              RETURNING run_generation",task,generation,&work.conversation);
            let Some((generation,)) = row else {
                return Ok(None);
            };
            if needs_pin {
                self.remember_selection(task, &plan.selection).await?;
            }
            exec!(self,"INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,
               worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
               VALUES(app.current_wid(),$1,$2,'personal',$3,$4,$5,$6,$7,$1,$8,$9,$10,'active',$11)",
               &run_id,task,owner,&work.conversation,&work.bot,&work.runtime,generation,plan.selection.connection_id,plan.connection_version,&plan.start.model,time);
            self.adopt_legacy_calls(task).await?;
            generation
        } else {
            let row:Option<(i64,)>=get!(self,"UPDATE app.runtime_maintenance_due SET generation=generation+1 WHERE conversation_id=$1
               AND generation=$2 AND due_ms<=$3
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=$4)
               AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=$4)
               AND NOT EXISTS(SELECT FROM app.tasks WHERE conversation_id=$1 AND ended_at IS NULL)
               AND NOT EXISTS(SELECT FROM app.run_lease WHERE conversation_id=$1)
               RETURNING generation",&work.conversation,generation,time,&model_task);
            let Some((generation,)) = row else {
                return Ok(None);
            };
            exec!(self,"INSERT INTO app.maintenance_runs(wid,id,conversation_id,bot_id,runtime_session_id,model_id,reason,status,estimate,started_at)
                VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,'active',$7,$8)",&run_id,&work.conversation,&work.bot,&work.runtime,
                &plan.start.model,if matches!(work.reason,Some(MaintainReason::Budget)){"budget"}else{"digest"},work.estimate,time);
            generation
        };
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

    pub async fn model_permit(
        &mut self,
        run: &Run,
        key: &str,
        purpose: Purpose,
        model: &str,
        tokens: u32,
        ports: &Ports,
    ) -> Result<Message> {
        self.assert_run(run).await?;
        if tokens == 0 || run.deadline <= now() || run.task.is_none() && purpose != Purpose::Compact
        {
            return Err(CoreError::Invalid);
        }
        let permit = ports.permit(self, run, purpose, model, tokens).await?;
        if permit.credential.is_empty() || permit.expires_at <= now() {
            return Err(CoreError::Unauthorized);
        }
        let (system_prompt, volatile_prompt) = permit.prompt.parts()?;
        let invoke_id = id();
        if let Some(task) = &run.task {
            self.advance_execution(task, run.generation).await?;
        }
        if exec!(self,"INSERT INTO app.model_invocations(wid,id,run_id,request_key,purpose,status,reserved_tokens,created_at)
          SELECT app.current_wid(),$1,l.run_id,$3,$4,'in_flight',$5,$6 FROM app.run_lease l
          WHERE l.run_id=$2 AND l.generation=$7 AND l.deadline_ms>$6 AND l.owner_epoch=$8
            AND (l.task_id IS NULL OR EXISTS(SELECT FROM app.tasks t WHERE t.id=l.task_id
              AND t.status='running' AND t.run_generation=l.generation AND t.ended_at IS NULL))
          ON CONFLICT DO NOTHING",&invoke_id,&run.id,key,if purpose==Purpose::Answer{"answer"}else{"compact"},
          i64::from(tokens),now(),run.generation,number(self.fence().epoch())?)!=1{return Err(CoreError::Conflict)}
        self.audit_run(
            "model.permit",
            "invocation",
            &invoke_id,
            json!({"run":run.id,"maxTokens":tokens}),
        )
        .await?;
        Ok(Message::ModelPermit {
            invoke_id,
            system_prompt,
            volatile_prompt,
            credential: permit.credential,
            expires_at: permit.expires_at,
        })
    }
    pub async fn usage(&mut self, run: &Run, usage: &Usage) -> Result<()> {
        self.record_usage(run, usage).await.map(|_| ())
    }
}
pub mod bridge;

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
pub use registration::{CheckpointRegistration, ToolReceipt, UsageReceipt};
mod claim;
pub use claim::ClaimMetrics;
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
    fn audit_actor(&self) -> Option<String> {
        match self.context().principal() {
            Principal::User(s) => Some(s.clone()),
            _ => None,
        }
    }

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
        let actor = self.audit_actor();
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
        let started = std::time::Instant::now();
        let result = sqlx::query(
            "UPDATE app.tasks SET version=version+1 WHERE wid=app.current_wid() AND id=$1
            AND status='running' AND run_generation=$2 AND ended_at IS NULL",
        )
        .bind(task)
        .bind(generation)
        .execute(self.connection())
        .await
        .map_err(db_error);
        let elapsed = started.elapsed().as_millis();
        if elapsed >= 50 || result.is_err() {
            eprintln!(
                "D08 db=advance_execution elapsed_ms={elapsed} busy={}",
                matches!(result, Err(CoreError::Busy))
            );
        }
        if result?.rows_affected() != 1 {
            return Err(CoreError::StaleFence);
        }
        Ok(())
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
        self.model_permit_with_position(run, key, purpose, model, tokens, ports)
            .await
            .map(|(permit, _)| permit)
    }

    /// Return whether this is the first reservation in this run. PostgreSQL
    /// reads the pre-insert snapshot in RETURNING, without another round trip.
    pub async fn model_permit_with_position(
        &mut self,
        run: &Run,
        key: &str,
        purpose: Purpose,
        model: &str,
        tokens: u32,
        ports: &Ports,
    ) -> Result<(Message, bool)> {
        self.assert_run(run).await?;
        if tokens == 0 || run.deadline <= now() || run.task.is_none() && purpose != Purpose::Compact
        {
            return Err(CoreError::Invalid);
        }
        let permit = ports.permit(self, run, purpose, model, tokens).await?;
        if permit.credential.is_empty() || permit.expires_at <= now() {
            return Err(CoreError::Unauthorized);
        }
        let memory_tokens = core_domain::domains::memory::tokens(&permit.prompt.memory) as i64;
        let (system_prompt, volatile_prompt) = permit.prompt.parts()?;
        let invoke_id = id();
        let actor = self.audit_actor();
        let details = json!({"run":run.id,"maxTokens":tokens}).to_string();
        let epoch = number(self.fence().epoch())?;
        if let Some(task) = &run.task {
            self.advance_execution(task, run.generation).await?;
        }
        // Keep stop -> invocation order. Only a fresh reservation can create
        // an audit row or release a credential, even on a duplicate request.
        let at = now();
        if permit.expires_at <= at {
            return Err(CoreError::Unauthorized);
        }
        let purpose_str = if purpose == Purpose::Answer {
            "answer"
        } else {
            "compact"
        };
        let issued: Option<(bool,)> = get!(self, "WITH issued AS (
          INSERT INTO app.model_invocations(wid,id,run_id,request_key,purpose,status,reserved_tokens,created_at,memory_tokens)
          SELECT l.wid,$1,l.run_id,$3,$4,'in_flight',$5,$6,$12 FROM app.run_lease l
          WHERE l.wid=app.current_wid() AND l.run_id=$2 AND l.generation=$7 AND l.deadline_ms>$6 AND l.owner_epoch=$8
            AND (l.task_id IS NULL OR EXISTS(SELECT FROM app.tasks t WHERE t.id=l.task_id
              AND t.status='running' AND t.run_generation=l.generation AND t.ended_at IS NULL
              AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=t.id)
              AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=t.id)))
          ON CONFLICT DO NOTHING RETURNING wid,id)
          INSERT INTO app.audit_records(wid,id,workspace_id,actor_user_id,action,entity_type,entity_id,details_json,created_at)
          SELECT wid,$9,'personal',$10,'model.permit','invocation',id,$11,$6 FROM issued
          RETURNING ($4='answer') AND NOT EXISTS(
            SELECT FROM app.model_invocations m
            WHERE m.wid=app.current_wid() AND m.run_id=$2 AND m.purpose='answer'
          )",
          &invoke_id,&run.id,key,purpose_str,
          i64::from(tokens),at,run.generation,epoch,id(),actor,details,memory_tokens);
        let (first,) = issued.ok_or(CoreError::Conflict)?;
        // Record submit -> first real answer model call once (explicitly excluding compact permits).
        if purpose == Purpose::Answer && first && run.task.is_some() {
            exec!(
                self,
                "UPDATE app.task_runs r
                 SET first_answer_call_ms = greatest(
                   0,
                   $2 - coalesce((SELECT t.created_at FROM app.tasks t WHERE t.id=r.task_id), r.started_at)
                 )
                 WHERE r.id=$1 AND r.first_answer_call_ms IS NULL",
                &run.id,
                at
            );
        }
        Ok((
            Message::ModelPermit {
                invoke_id,
                system_prompt,
                volatile_prompt,
                credential: permit.credential,
                expires_at: permit.expires_at,
            },
            first,
        ))
    }
    pub async fn usage(&mut self, run: &Run, usage: &Usage) -> Result<()> {
        self.record_usage(run, usage).await.map(|_| ())
    }
}
pub mod bridge;

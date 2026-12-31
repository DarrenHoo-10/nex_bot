use super::*;

// Both scans and point rechecks use the same eligibility predicates. The
// unique open task and active runtime indexes, and the conversation lease,
// serialize a conversation without excluding other topics of the same bot.
macro_rules! chat {
    () => {
        "SELECT t.conversation_id,t.bot_id,r.id,t.id,d.selection,NULL::text,0::bigint,
                t.run_generation,t.version,r.version,d.due_ms,
                (a.origin='owner' OR a.origin IS NULL),t.created_at
         FROM app.tasks t
         JOIN app.chat_dispatch d ON d.task_id=t.id
         JOIN app.conversations c ON c.id=t.conversation_id AND c.bot_id=t.bot_id AND c.status='open'
         JOIN app.runtime_sessions r ON r.conversation_id=c.id AND r.bot_id=c.bot_id AND r.status='active'
         LEFT JOIN app.agent_task_links a ON a.task_id=t.id AND a.bot_id=t.bot_id
         WHERE t.status='queued' AND t.ended_at IS NULL AND d.due_ms<=$1
         AND NOT EXISTS(SELECT FROM app.run_lease WHERE conversation_id=t.conversation_id)
         AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=t.id)
         AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=t.id)"
    };
}

// Success and permanent denial must win the same task version and
// still be eligible after model and prompt resolution.
macro_rules! eligible_chat {
    () => {
        concat!(
            "WHERE id=$2 AND status='queued' AND ended_at IS NULL AND run_generation=$3 AND version=$4
             AND EXISTS(", chat!(), " AND t.id=$2 AND t.conversation_id=$5 AND r.id=$6 AND r.version=$7
             AND d.due_ms=$8 AND d.selection=$9)"
        )
    };
}

macro_rules! maintenance {
    () => {
        "SELECT c.id,c.bot_id,r.id,last.id,coalesce(d.selection,'{}'),m.reason,m.estimate,
                m.generation,last.version,r.version,m.due_ms,
                false,m.due_ms
         FROM app.runtime_maintenance_due m
         JOIN app.conversations c ON m.conversation_id=c.id
         JOIN app.runtime_sessions r ON r.conversation_id=c.id AND r.bot_id=c.bot_id AND r.status='active'
         JOIN LATERAL (SELECT id,version FROM app.tasks WHERE conversation_id=c.id ORDER BY created_at DESC,legacy_seq DESC LIMIT 1) last ON true
         JOIN app.agent_task_links a ON a.task_id=last.id AND a.bot_id=c.bot_id AND a.origin='owner'
         LEFT JOIN app.chat_dispatch d ON d.task_id=last.id
         WHERE m.due_ms<=$1 AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=last.id)
         AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=last.id)
         AND c.status='open' AND NOT EXISTS(SELECT FROM app.tasks WHERE conversation_id=c.id AND ended_at IS NULL)
         AND NOT EXISTS(SELECT FROM app.agent_topic_inputs WHERE conversation_id=c.id AND status='pending')
         AND NOT EXISTS(SELECT FROM app.run_lease WHERE conversation_id=c.id)
         AND NOT EXISTS(SELECT FROM app.agent_topic_children WHERE conversation_id=c.id)"
    };
}

type DueRow = (
    String,
    String,
    String,
    String,
    Value,
    Option<String>,
    i64,
    i64,
    i64,
    i64,
    i64,
    bool,
    i64,
);

/// Opaque observation, never an authorization or a lease.
#[derive(PartialEq)]
pub struct DueRun {
    wid: Uuid,
    cut: Uuid,
    epoch: u64,
    pub(super) conversation: String,
    pub(super) bot: String,
    pub(super) runtime: String,
    pub(super) task: String,
    pub(super) selection: Value,
    pub(super) reason: Option<String>,
    pub(super) estimate: i64,
    pub(super) generation: i64,
    pub(super) version: i64,
    pub(super) runtime_version: i64,
    pub(super) due: i64,
    pub(super) is_user: bool,
    pub(super) created_at: i64,
}

impl DueRun {
    pub fn conversation(&self) -> &str {
        &self.conversation
    }

    pub fn is_user(&self) -> bool {
        self.is_user
    }

    pub fn created_at(&self) -> i64 {
        self.created_at
    }

    pub(super) async fn current(&self, tx: &mut PgWrite) -> Result<bool> {
        if self.wid != tx.context().wid()
            || self.cut != tx.cut_id()
            || self.epoch != tx.context().cut_epoch()
        {
            return Err(CoreError::StaleFence);
        }
        let current: Option<DueRow> = if self.reason.is_some() {
            get!(
                tx,
                concat!(maintenance!(), " AND m.conversation_id=$2"),
                now(),
                self.conversation()
            )
        } else {
            get!(tx, concat!(chat!(), " AND t.id=$2"), now(), &self.task)
        };
        Ok(current.map(|row| tx.observed(row)).as_ref() == Some(self))
    }
}

impl<M: Send> crate::postgres::PgTx<M> {
    pub(super) async fn next_due(
        &mut self,
        maintenance: bool,
        excluded: &[String],
    ) -> Result<Option<DueRun>> {
        self.next_due_scoped(maintenance, excluded, true).await
    }

    pub(super) async fn next_due_scoped(
        &mut self,
        maintenance: bool,
        excluded: &[String],
        allow_auto: bool,
    ) -> Result<Option<DueRun>> {
        // Maintenance prioritizes urgent budget (75%+) -> prepare (60%+) -> idle digest.
        // Chat strictly protects interactive user tasks ahead of auto tasks, and honors
        // `allow_auto = false` when auto concurrency has reached its cap (2 of 3 slots).
        let row: Option<DueRow> = if maintenance {
            get!(
                self,
                concat!(
                    maintenance!(),
                    " AND m.conversation_id<>ALL($2::text[])
                      ORDER BY CASE m.reason WHEN 'budget' THEN 0 WHEN 'prepare' THEN 1 ELSE 2 END,
                               m.due_ms,m.conversation_id LIMIT 1"
                ),
                now(),
                excluded
            )
        } else {
            get!(
                self,
                concat!(
                    chat!(),
                    " AND t.conversation_id<>ALL($2::text[])
                      AND ($3 OR a.origin='owner' OR a.origin IS NULL)
                      ORDER BY CASE WHEN a.origin='owner' OR a.origin IS NULL THEN 0 ELSE 1 END,
                               d.due_ms,t.created_at,t.legacy_seq LIMIT 1"
                ),
                now(),
                excluded,
                allow_auto
            )
        };
        Ok(row.map(|row| self.observed(row)))
    }

    fn observed(&self, row: DueRow) -> DueRun {
        let (
            conversation,
            bot,
            runtime,
            task,
            selection,
            reason,
            estimate,
            generation,
            version,
            runtime_version,
            due,
            is_user,
            created_at,
        ) = row;
        DueRun {
            wid: self.context().wid(),
            cut: self.cut_id(),
            epoch: self.context().cut_epoch(),
            conversation,
            bot,
            runtime,
            task,
            selection,
            reason,
            estimate,
            generation,
            version,
            runtime_version,
            due,
            is_user,
            created_at,
        }
    }
}

impl PgRead {
    pub async fn due_run(
        &mut self,
        maintenance: bool,
        excluded: &[String],
    ) -> Result<Option<DueRun>> {
        self.next_due_scoped(maintenance, excluded, true).await
    }

    pub async fn due_run_scoped(
        &mut self,
        maintenance: bool,
        excluded: &[String],
        allow_auto: bool,
    ) -> Result<Option<DueRun>> {
        self.next_due_scoped(maintenance, excluded, allow_auto).await
    }
}

use crate::{
    ReadTx, WriteTx,
    postgres::{PgTx, PgWrite, db_error},
};
use core_domain::{
    CoreError, Result,
    domains::{
        routines::*,
        todos::{invalid, text},
    },
};
use serde_json::{Value, json};
use uuid::Uuid;
mod commands;
mod registration;
mod scheduler;
const LIVE:&str="SELECT to_jsonb(r)-'wid'-'legacy_seq' FROM app.agent_routines r JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id
 WHERE r.wid=$1 AND b.status<>'deleted' AND b.owner_user_id='local-owner'";
const OCC:&str="SELECT (to_jsonb(o)-'wid'-'legacy_seq')||jsonb_build_object('bot_id',r.bot_id,'task_status',t.status)
 FROM app.routine_occurrences o JOIN app.agent_routines r ON o.wid=r.wid AND o.routine_id=r.id
 JOIN app.bots b ON b.wid=r.wid AND b.id=r.bot_id LEFT JOIN app.tasks t ON t.wid=o.wid AND t.id=o.task_id
 WHERE o.wid=$1 AND b.status<>'deleted' AND b.owner_user_id='local-owner'";
fn s<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str().ok_or(CoreError::Internal)
}
fn n(v: &Value, k: &str) -> Result<i64> {
    v[k].as_i64().ok_or(CoreError::Internal)
}
fn publish(o: &mut Value) {
    if matches!(o["status"].as_str(), Some("failed" | "retrying"))
        && let Some(raw) = o["reason"].as_str().filter(|r| !r.is_empty())
    {
        o["reason"] = json!(failure(raw))
    }
}
impl<M: Send> PgTx<M> {
    pub async fn routines(&mut self) -> Result<Vec<Value>> {
        trusted(self.context())?;
        sqlx::query_scalar(&format!(
            "{LIVE} AND r.deleted_at IS NULL ORDER BY r.created_at DESC,r.legacy_seq DESC,r.id"
        ))
        .bind(self.context().wid())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn recent_occurrences(&mut self) -> Result<Vec<Value>> {
        trusted(self.context())?;
        let mut rows: Vec<Value> = sqlx::query_scalar(&format!(
            "{OCC} ORDER BY o.created_at DESC,o.legacy_seq DESC,o.id DESC LIMIT 100"
        ))
        .bind(self.context().wid())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for row in &mut rows {
            publish(row)
        }
        Ok(rows)
    }
    pub async fn occurrence(&mut self, id: &str, reader: &dyn Reader<Self>) -> Result<Value> {
        trusted(self.context())?;
        let wid = self.context().wid();
        let mut row:Value=sqlx::query_scalar(&format!("{OCC} AND o.id=$2 AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=o.wid AND f.task_id=o.task_id)"))
            .bind(wid).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||invalid(MISSING))?;
        publish(&mut row);
        let mut attempts:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(a)-'wid'-'occurrence_id' FROM app.routine_occurrence_attempts a WHERE wid=$1 AND occurrence_id=$2 ORDER BY attempt")
            .bind(wid).bind(id).fetch_all(self.connection()).await.map_err(db_error)?;
        for a in &mut attempts {
            if a["status"] == "failed"
                && let Some(raw) = a["error"].as_str()
            {
                a["error"] = json!(failure(raw))
            }
        }
        let d = if let Some(task) = row["task_id"].as_str() {
            reader.detail(self, task).await?
        } else {
            Detail {
                task: Value::Null,
                messages: vec![],
                steps: vec![],
                streaming: String::new(),
            }
        };
        Ok(
            json!({"occurrence":row,"attempts":attempts,"task":d.task,"messages":d.messages,"steps":d.steps,"streaming":d.streaming}),
        )
    }
}
pub(in crate::domains) enum WorkflowItem<T> {
    Done(T),
    Deferred,
    Failed,
}
impl<T> WorkflowItem<T> {
    pub(in crate::domains) fn failed(&self) -> bool {
        matches!(self, Self::Failed)
    }
}
impl PgWrite {
    /// Integration assertions for callbacks whose caller already holds a
    /// domain row. Acquiring the workflow lock inside the callback is too late.
    pub(in crate::domains) async fn require_workflow(&mut self) -> Result<()> {
        #[cfg(any(test, feature = "test-support"))]
        {
            let held:bool=sqlx::query_scalar("WITH key AS (SELECT hashtextextended('workflow:'||$1::uuid::text,0) AS k)
                SELECT EXISTS(SELECT FROM pg_locks,key WHERE pid=pg_backend_pid() AND locktype='advisory' AND granted AND mode='ExclusiveLock'
                  AND objsubid=1 AND classid::bigint=((k>>32)&4294967295) AND objid::bigint=(k&4294967295))")
                .bind(self.context().wid()).fetch_one(self.connection()).await.map_err(db_error)?;
            assert!(
                held,
                "caller must acquire lock_workflow() before locking business rows"
            );
        }
        self.lock_workflow().await
    }
    /// Only for background batches. Commit successful siblings first, then
    /// tell the job scheduler to apply its normal backoff and warning throttle.
    pub async fn commit_workflow_batch(mut self) -> Result<()> {
        let deferred: bool = sqlx::query_scalar(
            "SELECT current_setting('app.workflow_deferred',true) IS NOT DISTINCT FROM '1'",
        )
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        self.commit().await?;
        if deferred {
            Err(CoreError::Busy)
        } else {
            Ok(())
        }
    }
    // All callers take the workflow lock before opening the first item.
    // PostgreSQL keeps a stack of same-named savepoints for nested settlement.
    pub(in crate::domains) async fn begin_workflow_item(&mut self) -> Result<()> {
        sqlx::query("SAVEPOINT workflow_item")
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub(in crate::domains) async fn finish_workflow_item<T>(
        &mut self,
        result: Result<T>,
    ) -> Result<WorkflowItem<T>> {
        if result.is_err() {
            sqlx::query("ROLLBACK TO SAVEPOINT workflow_item")
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        }
        sqlx::query("RELEASE SAVEPOINT workflow_item")
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        match result {
            Err(CoreError::Busy) => {
                // Transaction-local marker spans nested recovery helpers and
                // cannot leak to the next transaction on the pooled connection.
                sqlx::query("SELECT set_config('app.workflow_deferred','1',true)")
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                Ok(WorkflowItem::Deferred)
            }
            Err(e @ (CoreError::StaleFence | CoreError::Timeout)) => Err(e),
            Err(_) => Ok(WorkflowItem::Failed),
            Ok(value) => Ok(WorkflowItem::Done(value)),
        }
    }
    async fn routines_lock(&mut self) -> Result<i64> {
        trusted(self.context())?;
        self.lock_workflow().await?;
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint")
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
    async fn plan(&mut self, id: &str) -> Result<Option<Value>> {
        sqlx::query_scalar(&format!("{LIVE} AND r.id=$2 FOR UPDATE OF r"))
            .bind(self.context().wid())
            .bind(id)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)
    }
}

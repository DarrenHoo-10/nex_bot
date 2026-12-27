use super::*;
use std::time::Duration;

/// Both variants mean COMMIT succeeded. A delayed retry is scheduling
/// information, independent of whether shutdown races with the return.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkflowBatch {
    Complete,
    Deferred(Duration),
}

/// One ordered lane of a background job. Save the predecessor of the first
/// deferred item, but finish the suffix before returning to that predecessor.
pub(in crate::domains) struct Page {
    lane: &'static str,
    pub(in crate::domains) after: Value,
    retry: Option<Value>,
    existing: bool,
}
impl Page {
    pub(in crate::domains) fn advance<T>(&mut self, key: Value, item: &WorkflowItem<T>) {
        if matches!(item, WorkflowItem::Deferred) && self.retry.is_none() {
            self.retry = Some(self.after.clone());
        }
        self.after = key;
    }
    pub(in crate::domains) async fn finish(mut self, tx: &mut PgWrite, more: bool) -> Result<bool> {
        let wid = tx.context().wid();
        let more = more || tx.batch_full();
        let retry = self.retry.is_some();
        if retry {
            // A successful later page must not reset scheduler backoff while
            // an earlier page still has deferred work.
            tx.defer_batch().await?;
            if !more {
                self.after = self.retry.take().ok_or(CoreError::Internal)?;
            }
        }
        if more || retry {
            sqlx::query(
                "INSERT INTO app.workflow_page(wid,lane,position,retry_from) VALUES($1,$2,$3,$4)
                ON CONFLICT(wid,lane) DO UPDATE SET position=$3,retry_from=$4",
            )
            .bind(wid)
            .bind(self.lane)
            .bind(self.after)
            .bind(self.retry)
            .execute(tx.connection())
            .await
            .map_err(db_error)?;
        } else if self.existing {
            sqlx::query("DELETE FROM app.workflow_page WHERE wid=$1 AND lane=$2")
                .bind(wid)
                .bind(self.lane)
                .execute(tx.connection())
                .await
                .map_err(db_error)?;
        }
        Ok(more || retry)
    }
}
impl PgWrite {
    pub(in crate::domains) async fn workflow_page(&mut self, lane: &'static str) -> Result<Page> {
        let row: Option<(Value, Option<Value>)> = sqlx::query_as(
            "SELECT position,retry_from FROM app.workflow_page WHERE wid=$1 AND lane=$2",
        )
        .bind(self.context().wid())
        .bind(lane)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let existing = row.is_some();
        let (after, retry) = row.unwrap_or_default();
        Ok(Page {
            lane,
            after,
            retry,
            existing,
        })
    }
    pub(in crate::domains) async fn defer_batch(&mut self) -> Result<()> {
        sqlx::query("SELECT set_config('app.workflow_deferred','1',true)")
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    async fn workflow_deferred(&mut self) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT current_setting('app.workflow_deferred',true) IS NOT DISTINCT FROM '1'",
        )
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
    // Multi-transaction jobs carry this bit into their last transaction.
    // Increment the retry delay once per tick, not once per blocked step.
    pub(in crate::domains) async fn commit_workflow_step(mut self) -> Result<bool> {
        let deferred = self.workflow_deferred().await?;
        self.commit().await?;
        Ok(deferred)
    }
    pub async fn commit_workflow_batch(mut self, topic: &'static str) -> Result<WorkflowBatch> {
        let wid = self.context().wid();
        let lane = format!("retry:{topic}");
        let status = if self.workflow_deferred().await? {
            // Store the delay with the cursors so that partial progress on
            // later pages cannot turn a blocked first page into a hot loop.
            let ms:i64=sqlx::query_scalar("INSERT INTO app.workflow_page AS p(wid,lane,position)
                VALUES($1,$2,'250'::jsonb) ON CONFLICT(wid,lane) DO UPDATE
                SET position=to_jsonb(least(p.position::bigint*2,30000)) RETURNING position::bigint")
                .bind(wid).bind(lane).fetch_one(self.connection()).await.map_err(db_error)?;
            WorkflowBatch::Deferred(Duration::from_millis(ms as u64))
        } else {
            sqlx::query("DELETE FROM app.workflow_page WHERE wid=$1 AND lane=$2")
                .bind(wid)
                .bind(lane)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            WorkflowBatch::Complete
        };
        self.commit().await?;
        Ok(status)
    }
    pub(in crate::domains) async fn finish_workflow_item<T>(
        &mut self,
        result: Result<T>,
    ) -> Result<WorkflowItem<T>> {
        self.finish_item(result, |_| Ok(WorkflowItem::Failed)).await
    }
    /// Maintenance has no per-row failure state. Preserve the original error
    /// for every failure except transient contention.
    pub(in crate::domains) async fn finish_maintenance<T>(
        &mut self,
        result: Result<T>,
    ) -> Result<WorkflowItem<T>> {
        self.finish_item(result, Err).await
    }
    async fn finish_item<T>(
        &mut self,
        result: Result<T>,
        failed: impl FnOnce(CoreError) -> Result<WorkflowItem<T>>,
    ) -> Result<WorkflowItem<T>> {
        match self.end_item(result).await? {
            Ok(value) => Ok(WorkflowItem::Done(value)),
            Err(CoreError::Busy | CoreError::Timeout) => {
                self.defer_batch().await?;
                Ok(WorkflowItem::Deferred)
            }
            Err(error) => failed(error),
        }
    }
}

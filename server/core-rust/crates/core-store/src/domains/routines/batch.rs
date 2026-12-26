use super::*;
use tokio_util::sync::CancellationToken;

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
    /// A committed partial batch needs scheduler backoff, not a drain error.
    pub async fn commit_workflow_batch(mut self, stop: &CancellationToken) -> Result<()> {
        let deferred: bool = sqlx::query_scalar(
            "SELECT current_setting('app.workflow_deferred',true) IS NOT DISTINCT FROM '1'",
        )
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        self.commit().await?;
        if deferred && !stop.is_cancelled() {
            Err(CoreError::Busy)
        } else {
            Ok(())
        }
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

//! Items of a background batch. One item can fail and be undone while the
//! items before it still commit. Do not write SAVEPOINT by hand in a domain:
//! undoing one has to restore more than the rows (see `end_item`).
use super::{InputKey, PgWrite, RequestHash, db_error};
use core_domain::{CoreError, Result};
use std::{
    collections::{BTreeSet, HashMap},
    time::Duration,
};

/// Longest a write transaction may live, enforced by the server.
pub(super) const WRITE_LIMIT: Duration = Duration::from_secs(2);
/// A batch holding the workflow lock leaves time for people's own writes.
const BATCH_TIME: Duration = Duration::from_millis(800);
/// Each busy item can cost a full lock timeout.
const BATCH_BUSY: u32 = 3;

/// What this process remembers about a transaction, as of the item's start.
pub(super) struct Item {
    pending: HashMap<InputKey, RequestHash>,
    effects: usize,
    topics: BTreeSet<&'static str>,
    workflow: bool,
}

impl PgWrite {
    /// Start one item. Items may nest. Finish each with `end_item`, otherwise
    /// the transaction refuses to commit.
    pub async fn begin_item(&mut self) -> Result<()> {
        sqlx::query("SAVEPOINT batch_item")
            .execute(&mut *self.sql)
            .await
            .map_err(db_error)?;
        self.mode.items.push(Item {
            pending: self.mode.pending.clone(),
            effects: self.mode.effects.len(),
            topics: self.mode.topics.clone(),
            workflow: self.mode.workflow,
        });
        Ok(())
    }

    /// Keep the item on `Ok`, undo it on `Err`, and hand its result back. An
    /// outer error means the whole transaction is lost and must be dropped.
    pub async fn end_item<T>(&mut self, result: Result<T>) -> Result<Result<T>> {
        let item = self.mode.items.pop().ok_or(CoreError::Internal)?;
        let Err(error) = result else {
            self.release_item().await?;
            return Ok(result);
        };
        if error == CoreError::StaleFence {
            return Err(error);
        }
        let busy = matches!(error, CoreError::Busy | CoreError::Timeout);
        if let Err(lost) = sqlx::query("ROLLBACK TO SAVEPOINT batch_item")
            .execute(&mut *self.sql)
            .await
        {
            // The server already ended a transaction that ran out of time.
            return Err(if busy { error } else { db_error(lost) });
        }
        self.release_item().await?;
        self.mode.pending = item.pending;
        self.mode.effects.truncate(item.effects);
        self.mode.topics = item.topics;
        // An advisory lock taken inside the item went with it.
        self.mode.workflow = item.workflow;
        self.mode.busy += u32::from(busy);
        self.limit_again().await?;
        Ok(Err(error))
    }

    /// Whether a batch should stop taking items, commit what it has and
    /// continue from its cursor in a new transaction. Ask before each item.
    pub fn batch_full(&self) -> bool {
        self.mode.busy >= BATCH_BUSY || self.mode.started.elapsed() >= BATCH_TIME
    }

    async fn release_item(&mut self) -> Result<()> {
        sqlx::query("RELEASE SAVEPOINT batch_item")
            .execute(&mut *self.sql)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    /// PostgreSQL 17 drops every running timer when a statement fails, even
    /// inside a savepoint, and never starts `transaction_timeout` again while
    /// still showing its value. Only a change of the setting starts it, and
    /// not while it is running, so switch it off first.
    async fn limit_again(&mut self) -> Result<()> {
        let left = WRITE_LIMIT.saturating_sub(self.mode.started.elapsed());
        if left.as_millis() == 0 {
            return Err(CoreError::Busy);
        }
        for limit in ["0".to_owned(), format!("{}ms", left.as_millis())] {
            sqlx::query("SELECT set_config('transaction_timeout',$1,true)")
                .bind(limit)
                .execute(&mut *self.sql)
                .await
                .map_err(db_error)?;
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;

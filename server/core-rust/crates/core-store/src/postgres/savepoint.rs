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
    boards: super::boards::Edits,
    pending: HashMap<InputKey, RequestHash>,
    effects: usize,
    topics: BTreeSet<&'static str>,
    workflow: bool,
    busy: u32,
}

impl PgWrite {
    /// Start one item. Items may nest. Finish each with `end_item`, otherwise
    /// the transaction refuses to commit.
    pub async fn begin_item(&mut self) -> Result<()> {
        self.enter()?;
        sqlx::query("SAVEPOINT batch_item")
            .execute(&mut *self.sql)
            .await
            .map_err(db_error)?;
        self.mode.items.push(Item {
            boards: self.board_edits.clone(),
            pending: self.mode.pending.clone(),
            effects: self.mode.effects.len(),
            topics: self.mode.topics.clone(),
            workflow: self.mode.workflow,
            busy: self.mode.busy,
        });
        self.mode.broken = false;
        Ok(())
    }

    /// Keep the item on `Ok`, undo it on `Err`, and hand its result back. An
    /// outer error means the whole transaction is lost: drop it. It refuses to
    /// commit, also when this call was cancelled halfway.
    pub async fn end_item<T>(&mut self, result: Result<T>) -> Result<Result<T>> {
        self.enter()?;
        let item = self.mode.items.pop().ok_or(CoreError::Internal)?;
        let Err(error) = result else {
            self.release_item().await?;
            self.mode.broken = false;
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
            return Err(if self.mode.revoked.is_cancelled() {
                CoreError::StaleFence
            } else if busy {
                error
            } else {
                db_error(lost)
            });
        }
        self.release_item().await?;
        self.board_edits = item.boards;
        self.mode.pending = item.pending;
        self.mode.effects.truncate(item.effects);
        self.mode.topics = item.topics;
        // An advisory lock taken inside the item went with it.
        self.mode.workflow = item.workflow;
        // An inner item may have counted this one already.
        if busy && self.mode.busy == item.busy {
            self.mode.busy += 1;
        }
        self.limit_again().await?;
        self.mode.broken = false;
        Ok(Err(error))
    }

    /// Whether a batch should stop taking items, commit what it has and
    /// continue from its cursor in a new transaction. Ask before each item.
    pub fn batch_full(&self) -> bool {
        self.mode.busy >= BATCH_BUSY || self.mode.started.elapsed() >= BATCH_TIME
    }

    /// From here until the caller clears it, an early return or a cancelled
    /// future leaves the transaction unable to commit.
    fn enter(&mut self) -> Result<()> {
        if std::mem::replace(&mut self.mode.broken, true) {
            return Err(CoreError::Internal);
        }
        Ok(())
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
        sqlx::query(
            "SELECT set_config('transaction_timeout','0',true),set_config('transaction_timeout',$1,true)",
        )
        .bind(format!("{}ms", left.as_millis()))
        .execute(&mut *self.sql)
        .await
        .map_err(db_error)?;
        Ok(())
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;

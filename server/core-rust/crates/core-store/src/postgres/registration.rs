//! Record an already observed external result. There is no transport or
//! service callback in this API. Only repositories can define new writes.

use super::{Attempt, Outcome, PgStore, PgWrite, db_error, number};
use crate::{
    Store, WriteTx,
    events::{Change, RequestHash},
};
use core_domain::{
    CoreError, Result,
    access::{WorkspaceContext, WriteFence},
};
use std::time::Duration;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const ATTEMPTS: u32 = 4;
const BUDGET: Duration = Duration::from_secs(5);

pub(crate) mod sealed {
    pub trait Sealed {}
}

/// Implement inside core-store on data only. Never hold a client, spawn a
/// task, or perform external I/O. A COMMIT may have succeeded even when its
/// acknowledgement was lost. Every implementation **must be idempotent**:
/// check the exact operation/attempt and result, return the stored result on
/// replay, and save the receipt and all business changes in the same write.
/// A different receipt or an obsolete attempt must never overwrite a result.
pub trait Registration: sealed::Sealed + Sync {
    type Output: Send;
    /// Opt in only when the acknowledgement requires a published state cursor.
    /// Explicit events, removals and privacy changes always publish atomically.
    const IMMEDIATE_SYNC: bool = false;
    fn record(&self, tx: &mut PgWrite) -> impl Future<Output = Result<Self::Output>> + Send;
}

impl PgStore {
    /// Run at most four fresh fenced writes within five seconds, including
    /// pool waits, COMMIT and jittered backoff. Await directly within the
    /// worker's drain scope. Dropping this future cancels all remaining work.
    /// On exhaustion return UnknownEffect. Leave the existing in-flight
    /// intent for normal reconciliation and never dispatch the action again.
    ///
    /// ```
    /// # use core_domain::{Result, access::{WorkspaceContext, WriteFence}};
    /// # use core_store::{events::{Change, RequestHash}, postgres::{Attempt, PgStore, registration::*}};
    /// # async fn examples(store: &PgStore, ctx: &WorkspaceContext, fence: &WriteFence,
    /// #     attempt: &Attempt, reply_id: &str, payload: &[u8]) -> Result<()> {
    /// // Outbox confirmation after the peer replied.
    /// store.register_result(ctx, fence, &OutboxResult::Sent(attempt, reply_id)).await?;
    ///
    /// // Apply a business event and its inbound delivery receipt atomically.
    /// let delivery = DeliveryChange {
    ///     source: "updates", event_key: "event-1", hash: RequestHash::of(payload),
    ///     receipt_id: reply_id, change: Change { kind: "update".into(), created_ms: 1 },
    /// };
    /// let receipt = store.register_result(ctx, fence, &delivery).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn register_result<R: Registration>(
        &self,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        record: &R,
    ) -> Result<R::Output> {
        retry(&self.permit.revoked, || {
            self.record_once(ctx, fence, record)
        })
        .await
    }

    async fn record_once<R: Registration>(
        &self,
        ctx: &WorkspaceContext,
        fence: &WriteFence,
        record: &R,
    ) -> Result<R::Output> {
        // Nothing of this attempt is written yet. A server that is still coming
        // back is worth another try within the same budget.
        let mut tx = self.write(ctx, fence).await.map_err(|error| match error {
            CoreError::Internal => CoreError::Busy,
            error => error,
        })?;
        let result = record.record(&mut tx).await?;
        // Only the refresh hint may be deferred. The receipt and business
        // writes remain atomic, including when retrying a lost COMMIT reply.
        tx.commit_with(commit_error, !R::IMMEDIATE_SYNC).await?;
        Ok(result)
    }
}

// Keep this local to the final COMMIT of an idempotent registration.
// A disconnect must not make ordinary writes eligible for replay.
fn commit_error(error: sqlx::Error) -> CoreError {
    if matches!(
        error,
        sqlx::Error::Io(_) | sqlx::Error::Tls(_) | sqlx::Error::Protocol(_)
    ) || error
        .as_database_error()
        .and_then(|e| e.code())
        .is_some_and(|code| {
            code.starts_with("08") || matches!(code.as_ref(), "57P01" | "57P02" | "40003")
        })
    {
        return CoreError::Busy;
    }
    db_error(error)
}

async fn retry<T, F: Future<Output = Result<T>>>(
    revoked: &CancellationToken,
    mut attempt: impl FnMut() -> F,
) -> Result<T> {
    let work = async {
        for n in 0..ATTEMPTS {
            match attempt().await {
                Err(CoreError::Busy | CoreError::Timeout) if n + 1 == ATTEMPTS => break,
                Err(CoreError::Busy | CoreError::Timeout) => {
                    let base = 50_u64 << n;
                    let jitter = Uuid::new_v4().as_u128() as u64 % base;
                    sleep(Duration::from_millis(base + jitter)).await;
                }
                result => return result,
            }
        }
        Err(CoreError::UnknownEffect)
    };
    tokio::select! {
        biased;
        () = revoked.cancelled() => Err(CoreError::StaleFence),
        () = sleep(BUDGET) => Err(CoreError::UnknownEffect),
        result = work => result,
    }
}

/// Terminal outcomes only. Requeuing an attempt is a separate decision.
pub enum OutboxResult<'a> {
    Sent(&'a Attempt, &'a str),
    Failed(&'a Attempt),
    Unknown(&'a Attempt),
}

impl sealed::Sealed for OutboxResult<'_> {}
impl Registration for OutboxResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        let (attempt, state, receipt, outcome) = match *self {
            Self::Sent(a, id) => (a, "sent", Some(id), Outcome::Sent(id)),
            Self::Failed(a) => (a, "failed", None, Outcome::Failed),
            Self::Unknown(a) => (a, "unknown", None, Outcome::Unknown),
        };
        let (current, stored) = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT state, receipt_ref FROM app.outbox
             WHERE wid=$1 AND effect_key=$2 AND attempt_id=$3 AND claim_epoch=$4 FOR UPDATE",
        )
        .bind(tx.context.wid())
        .bind(attempt.key.as_str())
        .bind(attempt.attempt_id)
        .bind(number(tx.fence().epoch())?)
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::StaleFence)?;
        if current == state && stored.as_deref() == receipt {
            return Ok(());
        }
        if current != "sending" {
            return Err(CoreError::Conflict);
        }
        tx.finish(attempt, outcome).await
    }
}

/// The hash must cover the complete, stable input from which the change is derived.
pub struct DeliveryChange<'a> {
    pub source: &'a str,
    pub event_key: &'a str,
    pub hash: RequestHash,
    pub receipt_id: &'a str,
    pub change: Change,
}

impl sealed::Sealed for DeliveryChange<'_> {}
impl Registration for DeliveryChange<'_> {
    type Output = String;
    async fn record(&self, tx: &mut PgWrite) -> Result<String> {
        if let Some(id) = tx
            .accept_delivery(self.source, self.event_key, self.hash, self.receipt_id)
            .await?
        {
            return Ok(id);
        }
        tx.append_event(self.change.clone()).await?;
        Ok(self.receipt_id.to_owned())
    }
}

#[cfg(test)]
mod tests;

use super::{PgWrite, db_error};
use core_domain::{CoreError, Result};

/// Default retention window for terminal queue rows: 7 days.
pub const DEFAULT_QUEUE_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Default rows pruned per table per short maintenance transaction.
pub const DEFAULT_QUEUE_PRUNE_BATCH: u32 = 200;
/// Hard ceiling per call to keep locks and WAL spikes bounded.
pub const MAX_QUEUE_PRUNE_BATCH: u32 = 1000;

/// Summary of one bounded terminal-queue retention pass.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PruneReport {
    pub outbox: u64,
    pub outbox_events: u64,
    pub send_requests: u64,
    /// True if at least one table hit `batch_limit`, signaling another short
    /// transaction can continue draining expired terminal rows.
    pub more: bool,
}

impl PruneReport {
    pub fn total(&self) -> u64 {
        self.outbox + self.outbox_events + self.send_requests
    }
}

pub(crate) fn normalize_prune_args(before_ms: i64, batch_limit: u32) -> Result<(i64, i32)> {
    if before_ms <= 0 || batch_limit == 0 {
        return Err(CoreError::Invalid);
    }
    let limit = batch_limit.min(MAX_QUEUE_PRUNE_BATCH) as i32;
    Ok((before_ms, limit))
}

impl PgWrite {
    /// Prune expired terminal queue rows for the current workspace in a bounded
    /// batch (`ctid IN (SELECT ... LIMIT $batch FOR UPDATE SKIP LOCKED)`).
    ///
    /// Safety guarantees:
    /// - Strictly scoped to `app.current_wid()` (RLS + explicit `wid` predicate).
    /// - Never deletes user chat history (`app.message`), immutable audit logs
    ///   (`app.audit_records`), non-terminal queue rows, or rows still
    ///   referenced by foreign keys / proof tables.
    pub async fn prune_terminal_queue_rows(
        &mut self,
        before_ms: i64,
        batch_limit: u32,
    ) -> Result<PruneReport> {
        let (before_ms, limit) = normalize_prune_args(before_ms, batch_limit)?;

        // 1. Terminal app.outbox rows via SECURITY DEFINER helper (runtime role
        //    has no direct DELETE privilege on app.outbox).
        let outbox: i64 = sqlx::query_scalar(
            "SELECT control.prune_terminal_outbox(to_timestamp($1::bigint / 1000.0), $2)",
        )
        .bind(before_ms)
        .bind(limit)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        let outbox = u64::try_from(outbox).map_err(|_| CoreError::Internal)?;

        // 2. Terminal app.outbox_events rows (`delivered` / `failed`).
        let outbox_events = sqlx::query(
            "DELETE FROM app.outbox_events
             WHERE ctid IN (
               SELECT ctid
               FROM app.outbox_events
               WHERE wid = app.current_wid()
                 AND status IN ('delivered', 'failed')
                 AND created_at < $1
               ORDER BY created_at, id
               LIMIT $2
               FOR UPDATE SKIP LOCKED
             )",
        )
        .bind(before_ms)
        .bind(limit)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();

        // 3. Expired app.cli_agent_send_requests rows whose outbox entry (if
        //    any) is already terminal past the retention window and not
        //    referenced by any active team mail delivery.
        let send_requests = sqlx::query(
            "DELETE FROM app.cli_agent_send_requests
             WHERE ctid IN (
               SELECT r.ctid
               FROM app.cli_agent_send_requests r
               WHERE r.wid = app.current_wid()
                 AND r.created_at < $1
                 AND (
                   r.outbox_id IS NULL
                   OR NOT EXISTS (
                     SELECT 1
                     FROM app.cli_agent_outbox o
                     WHERE o.wid = r.wid
                       AND o.id = r.outbox_id
                       AND (
                         o.status NOT IN ('confirmed', 'withdrawn', 'failed')
                         OR o.updated_at >= $1
                       )
                   )
                 )
                 AND NOT EXISTS (
                   SELECT 1
                   FROM app.cli_team_mail m
                   WHERE m.wid = r.wid
                     AND m.delivery_request_id = r.request_id
                     AND m.status IN ('pending', 'queued', 'held')
                 )
               ORDER BY r.created_at, r.request_id
               LIMIT $2
               FOR UPDATE SKIP LOCKED
             )",
        )
        .bind(before_ms)
        .bind(limit)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();

        let cap = limit as u64;
        Ok(PruneReport {
            outbox,
            outbox_events,
            send_requests,
            more: outbox >= cap || outbox_events >= cap || send_requests >= cap,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_prune_args_rejects_invalid_and_clamps_limit() {
        assert_eq!(normalize_prune_args(0, 100), Err(CoreError::Invalid));
        assert_eq!(normalize_prune_args(-1, 100), Err(CoreError::Invalid));
        assert_eq!(normalize_prune_args(1000, 0), Err(CoreError::Invalid));
        assert_eq!(normalize_prune_args(1000, 50), Ok((1000, 50)));
        assert_eq!(
            normalize_prune_args(1000, MAX_QUEUE_PRUNE_BATCH * 5),
            Ok((1000, MAX_QUEUE_PRUNE_BATCH as i32))
        );
    }

    #[test]
    fn prune_report_sums_deleted_rows() {
        let report = PruneReport {
            outbox: 12,
            outbox_events: 5,
            send_requests: 3,
            more: false,
        };
        assert_eq!(report.total(), 20);
    }
}

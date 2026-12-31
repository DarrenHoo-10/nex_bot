//! Persistent lock-free auto-event aggregation built on optimistic CAS and partial unique indexes.
//!
//! Invariants:
//! - Aggregates BEFORE creating model tasks (`routines::Runtime::start`).
//! - Zero pessimistic locks (`FOR UPDATE`); relies on optimistic `version` CAS, savepoint-guarded
//!   item-first deduplication, and `auto_event_one_pending_per_key` / `auto_event_one_running_per_key`
//!   / `UNIQUE(wid, source_key)`.
//! - At most 1 running + 1 pending batch per `(wid, domain, agg_key)`.
//! - Already-running batches/tasks are never modified or cancelled by new arrivals or monitor edits.
//! - Enforces max wait (`max_wait_at`), batch cap (`max_batch`), lossless overflow rollover, and
//!   bounded `retry_not_before` exponential backoff across all immediate, scan, and wakeup paths.
//! - Re-checks bot activity, monitor enablement & `monitor_version`, connector `connector_version`
//!   & credentials before dispatch; scrubs duplicated item bodies on terminal transition and prunes
//!   expired terminal batches.
use super::*;
use crate::domains::routines::WorkflowItem;
use core_domain::domains::auto_events::{
    AUTO_EVENT_MAX_RETRIES, AUTO_EVENT_RETENTION_MS, AggregationPolicy, AutoEvent, BatchItem,
    DOMAIN_GITHUB_MONITOR, auto_event_retry_backoff_ms, format_merged_batch,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnqueueOutcome {
    /// Policy is `Immediate`; caller should dispatch directly.
    Immediate,
    /// Event `source_key` was already recorded; deduplicated cleanly without mutating batch state.
    Duplicate,
    /// Event was durably buffered into a pending batch.
    Buffered { batch_id: String, flush_now: bool },
}

#[derive(Clone)]
struct PendingBatch {
    id: String,
    domain: String,
    policy: String,
    agg_key: String,
    bot_id: String,
    monitor_id: Option<String>,
    monitor_version: Option<i64>,
    connector_version: Option<i64>,
    max_batch: i32,
    retry_count: i32,
    version: i64,
    first_event_at: i64,
    max_wait_at: i64,
}

impl PgWrite {
    async fn scrub_batch_bodies(&mut self, batch_ids: &[String]) -> Result<()> {
        if batch_ids.is_empty() {
            return Ok(());
        }
        sqlx::query(
            "UPDATE app.auto_event_items
             SET body=''
             WHERE wid=$1 AND batch_id=ANY($2::text[]) AND body<>''",
        )
        .bind(self.context().wid())
        .bind(batch_ids)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    async fn rollback_savepoint(&mut self, name: &str) -> Result<()> {
        sqlx::query(&format!("ROLLBACK TO SAVEPOINT {name}"))
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        sqlx::query(&format!("RELEASE SAVEPOINT {name}"))
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }

    /// Enqueues an auto-event according to its explicit `AggregationPolicy` using optimistic CAS.
    ///
    /// Inserts the item row FIRST inside a savepoint (`ON CONFLICT(wid, source_key) DO NOTHING`)
    /// before superseding older `LatestOnly` items or incrementing `item_count`, guaranteeing
    /// concurrent same-source duplicates can never corrupt batch counters or supersede live items.
    pub async fn enqueue_auto_event(
        &mut self,
        event: &AutoEvent,
        now: i64,
    ) -> Result<EnqueueOutcome> {
        if matches!(event.policy, AggregationPolicy::Immediate) {
            return Ok(EnqueueOutcome::Immediate);
        }
        let wid = self.context().wid();
        let policy_name = event.policy.as_str();
        let window_ms = event.policy.window_ms();
        let max_wait_ms = event.policy.max_wait_ms();
        let max_batch = event.policy.max_batch();
        let immediate_flush =
            event.flush_now || matches!(event.policy, AggregationPolicy::IdempotentDedup);

        for _ in 0..8 {
            let duplicate: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.auto_event_items WHERE wid=$1 AND source_key=$2)",
            )
            .bind(wid)
            .bind(&event.source_key)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if duplicate {
                return Ok(EnqueueOutcome::Duplicate);
            }

            sqlx::query("SAVEPOINT auto_event_enq")
                .execute(self.connection())
                .await
                .map_err(db_error)?;

            type Row = (String, i64, i64, i64, i32, i32, bool);
            let existing: Option<Row> = sqlx::query_as(
                "SELECT id, version, due_at, max_wait_at, max_batch, item_count, flush_now
                 FROM app.auto_event_batches
                 WHERE wid=$1 AND domain=$2 AND agg_key=$3 AND status='pending'",
            )
            .bind(wid)
            .bind(&event.domain)
            .bind(&event.agg_key)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;

            if let Some((
                batch_id,
                version,
                due_at,
                max_wait_at,
                batch_cap,
                item_count,
                cur_flush,
            )) = existing
            {
                let next_seq: i32 = sqlx::query_scalar(
                    "SELECT coalesce(max(seq), 0) + 1 FROM app.auto_event_items WHERE wid=$1 AND batch_id=$2",
                )
                .bind(wid)
                .bind(&batch_id)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;

                // Step 1: Insert item FIRST to win `UNIQUE(wid, source_key)` atomically.
                let inserted = sqlx::query(
                    "INSERT INTO app.auto_event_items(
                        wid, batch_id, seq, event_id, event_kind, title, summary, body, source_key, occurred_at
                     ) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
                     ON CONFLICT(wid, source_key) DO NOTHING",
                )
                .bind(wid)
                .bind(&batch_id)
                .bind(next_seq)
                .bind(&event.event_id)
                .bind(&event.event_kind)
                .bind(&event.title)
                .bind(&event.summary)
                .bind(&event.body)
                .bind(&event.source_key)
                .bind(event.occurred_at)
                .execute(self.connection())
                .await
                .map_err(db_error)?
                .rows_affected();
                if inserted != 1 {
                    self.rollback_savepoint("auto_event_enq").await?;
                    return Ok(EnqueueOutcome::Duplicate);
                }

                // Step 2: Only after item insertion succeeded, apply LatestOnly supersede & CAS batch update.
                let is_latest_only = matches!(event.policy, AggregationPolicy::LatestOnly { .. });
                if is_latest_only {
                    sqlx::query(
                        "UPDATE app.auto_event_items SET superseded=true
                         WHERE wid=$1 AND batch_id=$2 AND seq<>$3 AND NOT superseded",
                    )
                    .bind(wid)
                    .bind(&batch_id)
                    .bind(next_seq)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                }

                let next_count = if is_latest_only { 1 } else { item_count + 1 };
                let flush_now = cur_flush || immediate_flush || next_count >= batch_cap;
                let next_due = if flush_now {
                    now.min(due_at)
                } else {
                    due_at.min(max_wait_at)
                };

                let updated = sqlx::query(
                    "UPDATE app.auto_event_batches
                     SET item_count=$4, due_at=$5, flush_now=$6,
                         monitor_version=coalesce($7, monitor_version),
                         connector_version=coalesce($8, connector_version),
                         updated_at=$9, version=version+1
                     WHERE wid=$1 AND id=$2 AND version=$3 AND status='pending'",
                )
                .bind(wid)
                .bind(&batch_id)
                .bind(version)
                .bind(next_count)
                .bind(next_due)
                .bind(flush_now)
                .bind(event.monitor_version)
                .bind(event.connector_version)
                .bind(now)
                .execute(self.connection())
                .await
                .map_err(db_error)?
                .rows_affected();
                if updated != 1 {
                    self.rollback_savepoint("auto_event_enq").await?;
                    continue;
                }

                sqlx::query("RELEASE SAVEPOINT auto_event_enq")
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                self.notify_on_commit(TICK);
                return Ok(EnqueueOutcome::Buffered {
                    batch_id,
                    flush_now,
                });
            }

            // No pending batch exists yet; insert a new pending batch guarded by partial unique index.
            let batch_id = id();
            let due_at = if immediate_flush {
                now
            } else {
                now.saturating_add(window_ms)
            };
            let max_wait_at = now.saturating_add(max_wait_ms);
            let flush_now = immediate_flush || max_batch <= 1;
            let created: Option<String> = sqlx::query_scalar(
                "INSERT INTO app.auto_event_batches(
                    wid, id, domain, policy, agg_key, bot_id, monitor_id, monitor_version, connector_version,
                    status, first_event_at, due_at, max_wait_at, max_batch, item_count,
                    flush_now, retry_count, retry_not_before, version, created_at, updated_at
                 ) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,'pending',$10,$11,$12,$13,1,$14,0,NULL,1,$15,$15)
                 ON CONFLICT DO NOTHING
                 RETURNING id",
            )
            .bind(wid)
            .bind(&batch_id)
            .bind(&event.domain)
            .bind(policy_name)
            .bind(&event.agg_key)
            .bind(&event.bot_id)
            .bind(event.monitor_id.as_deref())
            .bind(event.monitor_version)
            .bind(event.connector_version)
            .bind(event.occurred_at)
            .bind(due_at)
            .bind(max_wait_at)
            .bind(max_batch)
            .bind(flush_now)
            .bind(now)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
            let Some(batch_id) = created else {
                self.rollback_savepoint("auto_event_enq").await?;
                continue;
            };

            let inserted = sqlx::query(
                "INSERT INTO app.auto_event_items(
                    wid, batch_id, seq, event_id, event_kind, title, summary, body, source_key, occurred_at
                 ) VALUES($1,$2,1,$3,$4,$5,$6,$7,$8,$9)
                 ON CONFLICT(wid, source_key) DO NOTHING",
            )
            .bind(wid)
            .bind(&batch_id)
            .bind(&event.event_id)
            .bind(&event.event_kind)
            .bind(&event.title)
            .bind(&event.summary)
            .bind(&event.body)
            .bind(&event.source_key)
            .bind(event.occurred_at)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
            if inserted != 1 {
                self.rollback_savepoint("auto_event_enq").await?;
                return Ok(EnqueueOutcome::Duplicate);
            }

            sqlx::query("RELEASE SAVEPOINT auto_event_enq")
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            self.notify_on_commit(TICK);
            return Ok(EnqueueOutcome::Buffered {
                batch_id,
                flush_now,
            });
        }
        Err(CoreError::Conflict)
    }

    /// Cancels only pending batches for a disabled/deleted/reconfigured monitor and scrubs their bodies.
    /// Already-running batches and tasks are never modified or cancelled.
    pub async fn cancel_pending_auto_events_for_monitor(
        &mut self,
        monitor_id: &str,
        now: i64,
    ) -> Result<u64> {
        let cancelled: Vec<String> = sqlx::query_scalar(
            "UPDATE app.auto_event_batches
             SET status='cancelled', updated_at=$3, version=version+1
             WHERE wid=$1 AND monitor_id=$2 AND status='pending'
             RETURNING id",
        )
        .bind(self.context().wid())
        .bind(monitor_id)
        .bind(now)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        self.scrub_batch_bodies(&cancelled).await?;
        Ok(cancelled.len() as u64)
    }

    /// Cancels pending batches for all monitors attached to a reconfigured/revoked connector.
    /// Already-running batches and tasks are never modified or cancelled.
    pub async fn cancel_pending_auto_events_for_connector(
        &mut self,
        connector_id: &str,
        now: i64,
    ) -> Result<u64> {
        let wid = self.context().wid();
        let cancelled: Vec<String> = sqlx::query_scalar(
            "UPDATE app.auto_event_batches b
             SET status='cancelled', updated_at=$3, version=b.version+1
             WHERE b.wid=$1 AND b.status='pending'
               AND b.monitor_id IN (
                 SELECT m.id FROM app.personal_connector_monitors m
                 WHERE m.wid=$1 AND m.connector_id=$2
               )
             RETURNING b.id",
        )
        .bind(wid)
        .bind(connector_id)
        .bind(now)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        self.scrub_batch_bodies(&cancelled).await?;
        Ok(cancelled.len() as u64)
    }

    /// Settles a running auto-event batch when its underlying task finishes, scrubs duplicated item
    /// bodies, and wakes `TICK` if an eligible pending batch for the same key can now dispatch.
    pub async fn settle_auto_event_batch(&mut self, task_id: &str) -> Result<()> {
        let wid = self.context().wid();
        let now = self.connector_now().await?;
        let settled: Vec<(String, String, String)> = sqlx::query_as(
            "UPDATE app.auto_event_batches
             SET status='completed', updated_at=$3, version=version+1
             WHERE wid=$1 AND task_id=$2 AND status IN ('dispatching', 'running')
             RETURNING id, domain, agg_key",
        )
        .bind(wid)
        .bind(task_id)
        .bind(now)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if settled.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = settled.iter().map(|(id, _, _)| id.clone()).collect();
        self.scrub_batch_bodies(&ids).await?;
        let mut wake = false;
        for (_, domain, agg_key) in settled {
            let has_pending: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                    SELECT FROM app.auto_event_batches
                    WHERE wid=$1 AND domain=$2 AND agg_key=$3 AND status='pending'
                      AND (retry_not_before IS NULL OR retry_not_before<=$4)
                 )",
            )
            .bind(wid)
            .bind(&domain)
            .bind(&agg_key)
            .bind(now)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if has_pending {
                wake = true;
            }
        }
        if wake {
            self.notify_on_commit(TICK);
        }
        Ok(())
    }

    /// Reconciles any running auto-event batches whose task has already terminated (restart recovery)
    /// and scrubs their duplicated bodies.
    async fn reconcile_finished_auto_event_batches(&mut self, now: i64) -> Result<bool> {
        let wid = self.context().wid();
        let reconciled: Vec<String> = sqlx::query_scalar(
            "UPDATE app.auto_event_batches b
             SET status='completed', updated_at=$2, version=b.version+1
             WHERE b.wid=$1 AND b.status IN ('dispatching', 'running')
               AND (
                 b.task_id IS NULL
                 OR NOT EXISTS(
                   SELECT FROM app.tasks t WHERE t.wid=b.wid AND t.id=b.task_id AND t.ended_at IS NULL
                 )
               )
             RETURNING b.id",
        )
        .bind(wid)
        .bind(now)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        self.scrub_batch_bodies(&reconciled).await?;
        Ok(!reconciled.is_empty())
    }

    /// Bounded lock-free pruning of aged `completed`/`cancelled` auto-event batches (and cascaded items).
    async fn prune_terminal_auto_event_batches(&mut self, now: i64) -> Result<bool> {
        let cutoff = now.saturating_sub(AUTO_EVENT_RETENTION_MS);
        let removed = sqlx::query(
            "DELETE FROM app.auto_event_batches
             WHERE wid=$1 AND id = ANY(ARRAY(
               SELECT id FROM app.auto_event_batches
               WHERE wid=$1 AND status IN ('completed', 'cancelled') AND updated_at < $2
               ORDER BY updated_at ASC LIMIT 200
             ))",
        )
        .bind(self.context().wid())
        .bind(cutoff)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        Ok(removed == 200)
    }

    async fn batch_eligible(&mut self, batch: &PendingBatch) -> Result<bool> {
        let wid = self.context().wid();
        let bot_ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM app.bots
                WHERE wid=$1 AND id=$2 AND status='active'
             )",
        )
        .bind(wid)
        .bind(&batch.bot_id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if !bot_ok {
            return Ok(false);
        }
        if batch.domain == DOMAIN_GITHUB_MONITOR {
            let Some(mid) = batch.monitor_id.as_deref() else {
                return Ok(false);
            };
            // Verify monitor is still enabled, task-mode, same bot, exact `monitor_version`
            // (rejects stale batches after repo/filter/ciMode edits), and connector is enabled
            // with intact credentials and exact `connector_version`.
            let monitor_ok: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                    SELECT FROM app.personal_connector_monitors m
                    JOIN app.personal_connectors c ON (c.wid, c.id) = (m.wid, m.connector_id)
                    JOIN app.bots b ON (b.wid, b.id) = (m.wid, m.bot_id)
                    WHERE m.wid=$1 AND m.id=$2 AND m.enabled=1 AND m.delivery='task'
                      AND m.bot_id=$3 AND b.status='active'
                      AND ($4::bigint IS NULL OR m.version=$4)
                      AND ($5::bigint IS NULL OR c.version=$5)
                      AND c.enabled=1 AND c.provider='github' AND c.credential IS NOT NULL
                 )",
            )
            .bind(wid)
            .bind(mid)
            .bind(&batch.bot_id)
            .bind(batch.monitor_version)
            .bind(batch.connector_version)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            return Ok(monitor_ok);
        }
        Ok(true)
    }

    async fn cancel_pending_batch(&mut self, batch: &PendingBatch, now: i64) -> Result<()> {
        let rows = sqlx::query(
            "UPDATE app.auto_event_batches
             SET status='cancelled', updated_at=$4, version=version+1
             WHERE wid=$1 AND id=$2 AND version=$3 AND status='pending'",
        )
        .bind(self.context().wid())
        .bind(&batch.id)
        .bind(batch.version)
        .bind(now)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if rows == 1 {
            self.scrub_batch_bodies(&[batch.id.clone()]).await?;
        }
        Ok(())
    }

    async fn defer_retry_or_cancel(
        &mut self,
        batch_id: &str,
        next_retry_count: i32,
        now: i64,
        from_running: bool,
    ) -> Result<()> {
        let wid = self.context().wid();
        if next_retry_count > AUTO_EVENT_MAX_RETRIES {
            let status_clause = if from_running {
                "status='running' AND task_id IS NULL"
            } else {
                "status='pending'"
            };
            let rows = sqlx::query(&format!(
                "UPDATE app.auto_event_batches
                 SET status='cancelled', retry_count=$3, updated_at=$4, version=version+1
                 WHERE wid=$1 AND id=$2 AND {status_clause}"
            ))
            .bind(wid)
            .bind(batch_id)
            .bind(next_retry_count)
            .bind(now)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
            if rows == 1 {
                self.scrub_batch_bodies(&[batch_id.to_owned()]).await?;
            }
            return Ok(());
        }
        let backoff = auto_event_retry_backoff_ms(next_retry_count);
        let not_before = now.saturating_add(backoff);
        let status_clause = if from_running {
            "status='running' AND task_id IS NULL"
        } else {
            "status='pending'"
        };
        // Intentionally do NOT notify `TICK` immediately: `next_auto_event_delay` schedules the next
        // wake strictly at `retry_not_before` so busy/failing batches never cause 1ms spin loops.
        sqlx::query(&format!(
            "UPDATE app.auto_event_batches
             SET status='pending', retry_count=$3, retry_not_before=$4,
                 due_at=greatest(due_at, $4), updated_at=$5, version=version+1
             WHERE wid=$1 AND id=$2 AND {status_clause}"
        ))
        .bind(wid)
        .bind(batch_id)
        .bind(next_retry_count)
        .bind(not_before)
        .bind(now)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    /// Attempts to dispatch one pending auto-event batch immediately (if eligible, past
    /// `retry_not_before`, and no running batch exists for the same key).
    pub async fn try_flush_auto_event_batch(
        &mut self,
        svc: &Services<'_>,
        batch_id: &str,
        now: i64,
    ) -> Result<bool> {
        let wid = self.context().wid();
        type BatchRow = (
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            Option<i64>,
            Option<i64>,
            i32,
            i32,
            i64,
            i64,
            i64,
        );
        let row: Option<BatchRow> = sqlx::query_as(
            "SELECT id, domain, policy, agg_key, bot_id, monitor_id, monitor_version, connector_version,
                    max_batch, retry_count, version, first_event_at, max_wait_at
             FROM app.auto_event_batches
             WHERE wid=$1 AND id=$2 AND status='pending'
               AND (retry_not_before IS NULL OR retry_not_before<=$3)",
        )
        .bind(wid)
        .bind(batch_id)
        .bind(now)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((
            id,
            domain,
            policy,
            agg_key,
            bot_id,
            monitor_id,
            monitor_version,
            connector_version,
            max_batch,
            retry_count,
            version,
            first_event_at,
            max_wait_at,
        )) = row
        else {
            return Ok(false);
        };
        let batch = PendingBatch {
            id,
            domain,
            policy,
            agg_key,
            bot_id,
            monitor_id,
            monitor_version,
            connector_version,
            max_batch,
            retry_count,
            version,
            first_event_at,
            max_wait_at,
        };
        self.dispatch_pending_batch(svc, batch, now).await
    }

    async fn dispatch_pending_batch(
        &mut self,
        svc: &Services<'_>,
        batch: PendingBatch,
        now: i64,
    ) -> Result<bool> {
        let wid = self.context().wid();
        if !self.batch_eligible(&batch).await? {
            self.cancel_pending_batch(&batch, now).await?;
            return Ok(false);
        }

        // Optimistic CAS transition pending -> running, guarded by `retry_not_before` and
        // absence of any running batch for the same key.
        let claimed = sqlx::query(
            "UPDATE app.auto_event_batches b
             SET status='running', updated_at=$4, version=b.version+1
             WHERE b.wid=$1 AND b.id=$2 AND b.version=$3 AND b.status='pending'
               AND (b.retry_not_before IS NULL OR b.retry_not_before<=$4)
               AND NOT EXISTS(
                 SELECT FROM app.auto_event_batches r
                 WHERE r.wid=b.wid AND r.domain=b.domain AND r.agg_key=b.agg_key
                   AND r.status IN ('dispatching', 'running')
               )",
        )
        .bind(wid)
        .bind(&batch.id)
        .bind(batch.version)
        .bind(now)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if claimed != 1 {
            return Ok(false);
        }

        type ItemRow = (i32, String, String, String, String, String, i64);
        let raw_items: Vec<ItemRow> = sqlx::query_as(
            "SELECT seq, event_id, event_kind, title, summary, body, occurred_at
             FROM app.auto_event_items
             WHERE wid=$1 AND batch_id=$2 AND NOT superseded
             ORDER BY occurred_at ASC, seq ASC",
        )
        .bind(wid)
        .bind(&batch.id)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;

        let mut items: Vec<BatchItem> = raw_items
            .into_iter()
            .map(
                |(seq, event_id, event_kind, title, summary, body, occurred_at)| BatchItem {
                    seq,
                    event_id,
                    event_kind,
                    title,
                    summary,
                    body,
                    occurred_at,
                },
            )
            .collect();
        if items.is_empty() {
            sqlx::query(
                "UPDATE app.auto_event_batches SET status='completed', updated_at=$3, version=version+1
                 WHERE wid=$1 AND id=$2",
            )
            .bind(wid)
            .bind(&batch.id)
            .bind(now)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            self.scrub_batch_bodies(&[batch.id.clone()]).await?;
            return Ok(false);
        }

        // Lossless overflow slicing in memory first so a Busy delivery can revert cleanly to pending
        // without conflicting with a newly inserted overflow pending batch.
        let cap = usize::try_from(batch.max_batch.max(1)).unwrap_or(1);
        let overflow = if items.len() > cap {
            items.split_off(cap)
        } else {
            Vec::new()
        };

        let (title, content) = format_merged_batch(&batch.domain, &items);
        let source = if batch.domain == DOMAIN_GITHUB_MONITOR {
            format!(
                "github-monitor:{}:batch:{}",
                batch.monitor_id.as_deref().unwrap_or("unknown"),
                batch.id
            )
        } else {
            format!("auto-event:{}:{}", batch.domain, batch.id)
        };
        let delivery = svc
            .port
            .deliver(
                self,
                Delivery {
                    bot: &batch.bot_id,
                    source: &source,
                    title: &title,
                    content: &content,
                    task: true,
                },
            )
            .await;

        match delivery {
            Ok(Some(task_id)) => {
                sqlx::query(
                    "UPDATE app.auto_event_batches
                     SET task_id=$3, item_count=$4, retry_not_before=NULL, updated_at=$5, version=version+1
                     WHERE wid=$1 AND id=$2",
                )
                .bind(wid)
                .bind(&batch.id)
                .bind(&task_id)
                .bind(items.len() as i32)
                .bind(now)
                .execute(self.connection())
                .await
                .map_err(db_error)?;

                // Link ALL merged delivery records in this batch to the single created task_id.
                if batch.domain == DOMAIN_GITHUB_MONITOR
                    && let Some(mid) = batch.monitor_id.as_deref()
                {
                    let fingerprints: Vec<String> =
                        items.iter().map(|i| i.event_id.clone()).collect();
                    sqlx::query(
                        "UPDATE app.personal_connector_deliveries
                         SET task_id=$4
                         WHERE wid=$1 AND monitor_id=$2 AND fingerprint=ANY($3::text[])",
                    )
                    .bind(wid)
                    .bind(mid)
                    .bind(&fingerprints)
                    .bind(&task_id)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                }

                // Roll any overflow items losslessly into a fresh pending batch for the same key.
                if !overflow.is_empty() {
                    let overflow_seqs: Vec<i32> = overflow.iter().map(|i| i.seq).collect();
                    let overflow_id = id();
                    let overflow_first = overflow.first().map(|i| i.occurred_at).unwrap_or(now);
                    let overflow_wait =
                        now.saturating_add((batch.max_wait_at - batch.first_event_at).max(1_000));
                    sqlx::query(
                        "INSERT INTO app.auto_event_batches(
                            wid, id, domain, policy, agg_key, bot_id, monitor_id, monitor_version, connector_version,
                            status, first_event_at, due_at, max_wait_at, max_batch, item_count,
                            flush_now, retry_count, retry_not_before, version, created_at, updated_at
                         ) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,'pending',$10,$11,$12,$13,$14,true,0,NULL,1,$11,$11)",
                    )
                    .bind(wid)
                    .bind(&overflow_id)
                    .bind(&batch.domain)
                    .bind(&batch.policy)
                    .bind(&batch.agg_key)
                    .bind(&batch.bot_id)
                    .bind(batch.monitor_id.as_deref())
                    .bind(batch.monitor_version)
                    .bind(batch.connector_version)
                    .bind(overflow_first)
                    .bind(now)
                    .bind(overflow_wait)
                    .bind(batch.max_batch)
                    .bind(overflow.len() as i32)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;

                    sqlx::query(
                        "WITH ranked AS (
                           SELECT seq, row_number() OVER (ORDER BY occurred_at ASC, seq ASC)::integer AS new_seq
                           FROM app.auto_event_items
                           WHERE wid=$1 AND batch_id=$2 AND seq=ANY($3::integer[])
                         )
                         UPDATE app.auto_event_items i
                         SET batch_id=$4, seq=r.new_seq
                         FROM ranked r
                         WHERE i.wid=$1 AND i.batch_id=$2 AND i.seq=r.seq",
                    )
                    .bind(wid)
                    .bind(&batch.id)
                    .bind(&overflow_seqs)
                    .bind(&overflow_id)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                    self.notify_on_commit(TICK);
                }
                Ok(true)
            }
            Ok(None) => {
                sqlx::query(
                    "UPDATE app.auto_event_batches
                     SET status='completed', updated_at=$3, version=version+1
                     WHERE wid=$1 AND id=$2",
                )
                .bind(wid)
                .bind(&batch.id)
                .bind(now)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
                self.scrub_batch_bodies(&[batch.id.clone()]).await?;
                Ok(true)
            }
            Err(CoreError::Busy) => {
                self.defer_retry_or_cancel(&batch.id, batch.retry_count + 1, now, true)
                    .await?;
                Ok(false)
            }
            Err(CoreError::NotFound | CoreError::Forbidden) => {
                sqlx::query(
                    "UPDATE app.auto_event_batches
                     SET status='cancelled', updated_at=$3, version=version+1
                     WHERE wid=$1 AND id=$2",
                )
                .bind(wid)
                .bind(&batch.id)
                .bind(now)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
                self.scrub_batch_bodies(&[batch.id.clone()]).await?;
                Ok(false)
            }
            Err(err) => Err(err),
        }
    }

    /// Reconciles finished running batches, prunes aged terminal rows, and flushes due pending
    /// batches (respecting `retry_not_before` and ordering fresh batches ahead of retrying ones).
    pub(super) async fn flush_due_auto_events(
        &mut self,
        svc: &Services<'_>,
        now: i64,
    ) -> Result<bool> {
        let wid = self.context().wid();
        let mut more = false;
        self.begin_item().await?;
        let reconciled = self.reconcile_finished_auto_event_batches(now).await;
        if let WorkflowItem::Done(true) = self.finish_maintenance(reconciled).await? {
            more = true;
        }
        if !self.batch_full() {
            self.begin_item().await?;
            let pruned = self.prune_terminal_auto_event_batches(now).await;
            if let WorkflowItem::Done(true) = self.finish_maintenance(pruned).await? {
                more = true;
            }
        }
        if self.batch_full() {
            return Ok(true);
        }

        type Row = (
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            Option<i64>,
            Option<i64>,
            i32,
            i32,
            i64,
            i64,
            i64,
        );
        let due: Vec<Row> = sqlx::query_as(
            "SELECT b.id, b.domain, b.policy, b.agg_key, b.bot_id, b.monitor_id, b.monitor_version, b.connector_version,
                    b.max_batch, b.retry_count, b.version, b.first_event_at, b.max_wait_at
             FROM app.auto_event_batches b
             WHERE b.wid=$1 AND b.status='pending'
               AND (b.flush_now OR b.due_at<=$2 OR b.max_wait_at<=$2)
               AND (b.retry_not_before IS NULL OR b.retry_not_before<=$2)
               AND NOT EXISTS(
                 SELECT FROM app.auto_event_batches r
                 WHERE r.wid=b.wid AND r.domain=b.domain AND r.agg_key=b.agg_key
                   AND r.status IN ('dispatching', 'running')
               )
             ORDER BY b.retry_count ASC, b.flush_now DESC, b.due_at ASC, b.created_at ASC
             LIMIT 16",
        )
        .bind(wid)
        .bind(now)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if due.len() == 16 {
            more = true;
        }
        for (
            id,
            domain,
            policy,
            agg_key,
            bot_id,
            monitor_id,
            monitor_version,
            connector_version,
            max_batch,
            retry_count,
            version,
            first_event_at,
            max_wait_at,
        ) in due
        {
            if self.batch_full() {
                more = true;
                break;
            }
            let batch = PendingBatch {
                id: id.clone(),
                domain,
                policy,
                agg_key,
                bot_id,
                monitor_id,
                monitor_version,
                connector_version,
                max_batch,
                retry_count,
                version,
                first_event_at,
                max_wait_at,
            };
            self.begin_item().await?;
            let result = self.dispatch_pending_batch(svc, batch, now).await;
            let item = self.finish_workflow_item(result).await?;
            if item.failed() {
                // Bounded exponential backoff on transient delivery failures; never spin or starve fresh batches.
                self.defer_retry_or_cancel(&id, retry_count + 1, now, false)
                    .await?;
            }
        }
        Ok(more)
    }

    /// Returns milliseconds until the next dispatchable pending auto-event batch is due,
    /// consistently honoring `retry_not_before` even when `flush_now` is true or `max_wait_at` elapsed.
    pub(super) async fn next_auto_event_delay(&mut self) -> Result<Option<i64>> {
        sqlx::query_scalar(
            "SELECT min(
                greatest(
                  CASE
                    WHEN b.flush_now THEN 0
                    ELSE least(b.due_at, b.max_wait_at) - floor(extract(epoch FROM clock_timestamp())*1000)::bigint
                  END,
                  coalesce(b.retry_not_before - floor(extract(epoch FROM clock_timestamp())*1000)::bigint, 0)
                )
             )
             FROM app.auto_event_batches b
             WHERE b.wid=$1 AND b.status='pending'
               AND NOT EXISTS(
                 SELECT FROM app.auto_event_batches r
                 WHERE r.wid=b.wid AND r.domain=b.domain AND r.agg_key=b.agg_key
                   AND r.status IN ('dispatching', 'running')
               )",
        )
        .bind(self.context().wid())
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
}

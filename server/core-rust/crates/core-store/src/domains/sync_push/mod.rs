mod payloads;
mod push;
mod results;
use crate::{
    ReadTx, Store,
    postgres::{PgStore, PgTx, PgWrite, db_error},
};
use core_domain::{
    Result,
    access::{WorkspaceContext, WriteFence},
    domains::sync_push::Head,
};
use core_wire::domains::sync_push::{Removed, Retention, Snapshot};
pub use payloads::*;
pub use push::*;
pub use results::{PushBindingResult, PushResult};
use sqlx::Row;
use uuid::Uuid;

impl<M: Send> PgTx<M> {
    /// Only one statement per refresh. Both ends of the cursor window and the
    /// bounded removal suffix use (wid,seq) indexes; no business rows are read.
    pub async fn sync_head(&mut self, public: &str, workspace: &str, at: i64) -> Result<Head> {
        let w = self.context().wid();
        let row=sqlx::query("SELECT cursor_value,privacy_epoch,revision,boot_id,gap_epoch,
 greatest(coalesce((SELECT min(seq) FROM app.sync_event WHERE wid=$1),0),resume_floor+1) AS first,
 (SELECT jsonb_agg(jsonb_build_array(r.privacy_epoch,r.removed_id,r.seq,e.created_ms) ORDER BY r.seq DESC,r.removed_id)
 FROM (SELECT seq,removed_id,privacy_epoch FROM app.removal WHERE wid=$1 ORDER BY seq DESC,removed_id LIMIT 51) r
 JOIN app.sync_event e ON e.wid=$1 AND e.seq=r.seq) AS tail,
 (SELECT jsonb_build_object('since',since,'tasks',tasks) FROM app.sync_retention t
 WHERE t.wid=$1 AND t.epoch=h.privacy_epoch) AS retention
 FROM app.sync_head h WHERE wid=$1").bind(w).fetch_one(self.connection()).await.map_err(db_error)?;
        type Removal = (i64, String, i64, i64);
        let tail: Option<sqlx::types::Json<Vec<Removal>>> =
            row.try_get("tail").map_err(db_error)?;
        let retention: Option<sqlx::types::Json<Retention>> =
            row.try_get("retention").map_err(db_error)?;
        let mut removed: Vec<Removed> = vec![];
        let cursor: i64 = row.try_get("cursor_value").map_err(db_error)?;
        let privacy_epoch: i64 = row.try_get("privacy_epoch").map_err(db_error)?;
        let mut unsafe_before: i64 = 0;
        let gap: i64 = row.try_get("gap_epoch").map_err(db_error)?;
        let mut last = retention.as_ref().map_or(privacy_epoch, |r| r.since);
        if !(0..=privacy_epoch).contains(&last) {
            unsafe_before = cursor;
        }
        for (i, (epoch, id, seq, ms)) in tail.into_iter().flat_map(|a| a.0).enumerate() {
            if i == 50 || ms <= at - 600000 {
                let same = removed.last().is_some_and(|r| r.epoch == epoch);
                unsafe_before = unsafe_before.max(if last <= gap || epoch == last || same {
                    seq
                } else {
                    cursor
                });
                last = 0; // all older epochs are behind this boundary
                if removed.last().is_some_and(|r| r.epoch == epoch) {
                    removed.pop();
                }
                break;
            }
            if removed.last().is_none_or(|r| r.epoch != epoch) {
                if last > gap && epoch != last {
                    unsafe_before = cursor;
                }
                last = epoch - 1;
                removed.push(Removed {
                    epoch,
                    ids: vec![id],
                });
            } else if let Some(r) = removed.last_mut() {
                r.ids.push(id)
            }
        }
        removed.reverse();
        // An unaccounted privacy change may be a redaction without a removal id.
        // Conservatively request a window refresh when reconnecting across that gap.
        if last > gap {
            unsafe_before = cursor;
        }
        Ok(Head {
            minimum: row.try_get("first").map_err(db_error)?,
            unsafe_before,
            snapshot: Snapshot {
                cursor,
                privacy_epoch,
                revision: row.try_get("revision").map_err(db_error)?,
                boot_id: row.try_get::<Uuid, _>("boot_id").map_err(db_error)?,
                core_id: public.into(),
                workspace_core_id: (public != workspace).then(|| workspace.into()),
                at,
                removed,
                call_retention: retention.map(|v| v.0),
                reset: None,
            },
        })
    }
}
impl PgStore {
    /// Timer recovery only. Drop the scoped read before opening a fenced
    /// write, including on single-connection pools. The claim stays authoritative.
    pub async fn has_pending_sync(&self, ctx: &WorkspaceContext) -> Result<bool> {
        let mut tx = self.read(ctx).await?;
        sqlx::query_scalar("SELECT control.sync_pending()")
            .fetch_one(tx.connection())
            .await
            .map_err(db_error)
    }

    /// One bounded transaction per batch. The claim, cursor and event are
    /// atomic. Even when COMMIT is ambiguous we can just list again.
    pub async fn publish_sync(&self, ctx: &WorkspaceContext, fence: &WriteFence) -> Result<bool> {
        let mut tx = self.write(ctx, fence).await?;
        let count: i32 = sqlx::query_scalar("SELECT control.publish_sync()")
            .fetch_one(tx.connection())
            .await
            .map_err(db_error)?;
        if count > 0 {
            // Requeueing the publisher's own state event would never drain.
            tx.commit_sync().await?;
        }
        Ok(count == 512)
    }
}

impl PgWrite {
    pub async fn prune_sync(&mut self) -> Result<bool> {
        let wid = self.context().wid();
        let deleted=sqlx::query("DELETE FROM app.sync_event WHERE wid=$1 AND seq IN (
          SELECT seq FROM app.sync_event WHERE wid=$1 AND seq<(SELECT cursor_value-10000 FROM app.sync_head WHERE wid=$1)
          ORDER BY seq LIMIT 512)")
            .bind(wid).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        Ok(deleted == 512)
    }
    /// Called last by the isolated D08 retention transaction. At publication
    /// the writer checks that no other privacy epoch intervened.
    pub async fn record_call_retention(&mut self, tasks: &[String]) -> Result<()> {
        let wid = self.context().wid();
        let previous: i64 = sqlx::query_scalar(
            "SELECT privacy_epoch,set_config('app.retention_epoch',(privacy_epoch+1)::text,true)
                FROM app.sync_head WHERE wid=$1",
        )
        .bind(wid)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "INSERT INTO app.sync_retention AS r(wid,epoch,since,tasks) VALUES($1,$2+1,$2,$3)
 ON CONFLICT(wid) DO UPDATE SET epoch=excluded.epoch,tasks=excluded.tasks,
 since=CASE WHEN r.epoch=excluded.since THEN r.since ELSE excluded.since END",
        )
        .bind(wid)
        .bind(previous)
        .bind(tasks)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
}

/// The process-wide sweep belongs to activation. Routine domain workers
/// must not take locks on deliveries being settled by another service.
#[derive(Clone, Copy)]
pub enum DeliveryQueue {
    Push,
    Devices,
    Attachments,
    Dictation,
}

impl PgWrite {
    pub async fn recover_delivery_page(&mut self, queue: DeliveryQueue) -> Result<bool> {
        let wid = self.context().wid();
        let epoch =
            i64::try_from(self.fence().epoch()).map_err(|_| core_domain::CoreError::Invalid)?;
        let pattern = match queue {
            DeliveryQueue::Push => "push",
            DeliveryQueue::Devices => "device.%",
            DeliveryQueue::Attachments => "attachment.%",
            DeliveryQueue::Dictation => "dictation.%",
        };
        let count=sqlx::query("WITH stale AS (
            SELECT effect_key FROM app.outbox WHERE wid=$1 AND kind LIKE $3 AND state IN ('claimed','sending')
              AND (claim_epoch<>$2 OR claim_until<=clock_timestamp())
            ORDER BY claim_until,effect_key LIMIT 64 FOR UPDATE SKIP LOCKED
        ) UPDATE app.outbox o SET state=CASE WHEN state='sending' THEN 'unknown'
              WHEN kind LIKE 'dictation.%' THEN 'cancelled' ELSE 'ready' END,
            attempt_id=CASE WHEN state='sending' OR kind LIKE 'dictation.%' THEN attempt_id END,
            claim_epoch=CASE WHEN state='sending' OR kind LIKE 'dictation.%' THEN claim_epoch END,claim_until=NULL
            FROM stale WHERE o.wid=$1 AND o.effect_key=stale.effect_key")
            .bind(wid).bind(epoch).bind(pattern).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        Ok(count == 64)
    }
}

impl crate::postgres::PgRead {
    pub async fn state_activity(&mut self, at: i64) -> Result<Vec<serde_json::Value>> {
        core_domain::domains::todos::owner(self.context())?;
        sqlx::query_scalar(include_str!("activity.sql"))
            .bind(at)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;

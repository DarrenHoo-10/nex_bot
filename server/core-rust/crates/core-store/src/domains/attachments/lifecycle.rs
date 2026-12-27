//! D06 drives these steps inside its own lifecycle transaction. The durable
//! association is independent of the chat row, which withdrawal removes.
use super::*;
use crate::postgres::PgRead;
use core_domain::{CoreError, domains::bots};

type Links = dyn References<PgRead, PgWrite>;

// Bound the scan before checking for live attachments. A full page of
// retained uploads must advance the cursor even if DELETE removes nothing.
const CLEAN_ARCHIVES: &str = "WITH scan AS MATERIALIZED (
    SELECT u.id,u.complete FROM app.archive_upload u
    WHERE u.wid=$1 AND u.bot_id=$2 AND u.id>$3
    ORDER BY u.id LIMIT $4 FOR UPDATE OF u),
    live AS MATERIALIZED (
      SELECT c.id FROM app.chat_attachments c WHERE c.wid=$1
        AND c.id=ANY(ARRAY(SELECT id FROM scan WHERE complete))),
    due AS MATERIALIZED (
      SELECT id FROM scan WHERE NOT complete OR id<>ALL(ARRAY(SELECT id FROM live))),
    removed AS (
      DELETE FROM app.archive_upload a WHERE a.wid=$1 AND a.id=ANY(ARRAY(SELECT id FROM due)))
    SELECT id FROM scan ORDER BY id";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentProgress {
    Pending,
    NeedsRetry,
    Complete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectDisposition {
    Managed,
    Shared,
    Unmanaged,
}

/// D06 owns the lifecycle transaction. These callbacks use its existing
/// transaction and the local reference providers only. The phase adapter
/// returns the next cursor, never an object key for D06 to delete.
pub struct AttachmentLifecycle {
    links: std::sync::Arc<Links>,
}
impl bots::Cleaner<PgWrite> for AttachmentLifecycle {
    fn clean<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        page: bots::Cleanup<'a>,
    ) -> bots::Pending<'a, bots::Page> {
        Box::pin(async move {
            let next = self.clean(tx, page).await?;
            Ok(bots::Page { next })
        })
    }

    fn verify<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        operation: &'a str,
        bot: &'a str,
    ) -> bots::Pending<'a, bool> {
        Box::pin(self.verify(tx, operation, bot))
    }
}

impl<M: Send> bots::AttachmentStatus<PgTx<M>> for AttachmentLifecycle {
    fn attachment_status<'a>(
        &'a self,
        tx: &'a mut PgTx<M>,
        operation: &'a str,
        bot: &'a str,
    ) -> bots::Pending<'a, bots::AttachmentState> {
        Box::pin(async move {
            Ok(match tx.attachment_progress(operation, bot).await? {
                AttachmentProgress::Pending => bots::AttachmentState::Pending,
                AttachmentProgress::NeedsRetry => bots::AttachmentState::NeedsRetry,
                AttachmentProgress::Complete => bots::AttachmentState::Complete,
            })
        })
    }
}

impl AttachmentLifecycle {
    pub fn new(links: std::sync::Arc<Links>) -> Self {
        Self { links }
    }

    pub async fn clean(&self, tx: &mut PgWrite, page: bots::Cleanup<'_>) -> Result<Option<String>> {
        if page.phase != bots::Phase::Attachments {
            return Err(CoreError::Invalid);
        }
        tx.clean_attachment_page(
            page.operation,
            page.bot,
            page.cursor,
            64,
            self.links.as_ref(),
        )
        .await
    }

    pub async fn attachment_status<M: Send>(
        &self,
        tx: &mut PgTx<M>,
        operation: &str,
        bot: &str,
    ) -> Result<AttachmentProgress> {
        tx.attachment_progress(operation, bot).await
    }

    pub async fn verify(&self, tx: &mut PgWrite, operation: &str, bot: &str) -> Result<bool> {
        Ok(self.attachment_status(tx, operation, bot).await? == AttachmentProgress::Complete)
    }

    /// D06 passes a cleanup token, not a lifecycle operation. A single
    /// immutable key may have several waiters. D06 forgets *all* waiters
    /// when this returns false, so link all of them in this transaction.
    pub async fn reserve_object(&self, tx: &mut PgWrite, key: &str, token: &str) -> Result<bool> {
        // start_bot_object already holds the claim, cleanup row and key.
        // Never acquire the workflow lock behind them. Recheck the token
        // and take the same row/key pair for direct adapter calls as well.
        let wid = tx.context().wid();
        let operation=sqlx::query_scalar::<_,Option<String>>(
            "SELECT operation_id FROM app.bot_object_cleanup WHERE wid=$1 AND token=$2 AND object_key=$3 FOR UPDATE")
            .bind(wid).bind(token).bind(key).fetch_optional(tx.connection()).await.map_err(db_error)?
            .ok_or(CoreError::Forbidden)?;
        tx.lock_attachment_object(key).await?;
        let disposition = tx.attachment_disposition(key, self.links.as_ref()).await?;
        match disposition {
            Disposition::Unmanaged => Ok(true),
            Disposition::Shared => Ok(false),
            Disposition::Managed { settled } => {
                // Use one set operation under the same object lock as D06.
                // Old avatar rows may not have a lifecycle operation at all.
                sqlx::query("INSERT INTO app.attachment_withdrawals AS a(wid,operation_id,subject_id,object_key,settled_at)
                  SELECT $1,l.id,l.bot_id,$2,$4 FROM (
                    SELECT operation_id FROM app.bot_lifecycle_objects WHERE wid=$1 AND object_key=$2
                    UNION SELECT $3::text WHERE $3::text IS NOT NULL
                  ) waiter JOIN app.bot_lifecycle_operations l ON l.wid=$1 AND l.id=waiter.operation_id
                  ON CONFLICT(wid,operation_id,object_key) DO UPDATE SET settled_at=excluded.settled_at
                  WHERE a.settled_at IS DISTINCT FROM excluded.settled_at")
                  .bind(wid).bind(key).bind(operation).bind(settled.then(now_ms)).execute(tx.connection()).await.map_err(db_error)?;
                if !settled {
                    tx.notify_on_commit("attachments.objects");
                }
                Ok(false)
            }
        }
    }
}

enum Disposition {
    Unmanaged,
    Shared,
    Managed { settled: bool },
}

impl<M: Send> PgTx<M> {
    async fn attachment_operation(&mut self, operation: &str, bot: &str) -> Result<()> {
        if operation.is_empty() || bot.is_empty() {
            return Err(CoreError::Invalid);
        }
        let wid = self.context().wid();
        let found = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM app.bot_lifecycle_operations l
            WHERE l.wid=$1 AND l.id=$2 AND l.bot_id=$3)",
        )
        .bind(wid)
        .bind(operation)
        .bind(bot)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if !found {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }

    pub async fn attachment_progress(
        &mut self,
        operation: &str,
        bot: &str,
    ) -> Result<AttachmentProgress> {
        self.attachment_operation(operation, bot).await?;
        let wid = self.context().wid();
        // Check live effects even if a settlement marker exists. Both
        // state changes must have committed before exposing Complete.
        let (retry, pending) = sqlx::query_as::<_, (bool, bool)>(
            "SELECT
            EXISTS(SELECT FROM app.attachment_withdrawals a
              WHERE wid=$1 AND operation_id=$2 AND subject_id=$3 AND (
                EXISTS(SELECT FROM app.outbox o WHERE o.wid=a.wid AND o.payload_ref=a.object_key
                  AND o.kind IN ('attachment.put','attachment.delete') AND (o.state='unknown'
                    OR o.state='ready' AND o.attempts>0))
                OR a.settled_at IS NULL AND NOT EXISTS(SELECT FROM app.pending_attachment_deletions d
                   WHERE d.wid=a.wid AND d.object_key=a.object_key)
                  AND NOT EXISTS(SELECT FROM app.pending_attachment_uploads u
                    WHERE u.wid=a.wid AND u.object_key=a.object_key))),
            EXISTS(SELECT FROM app.attachment_withdrawals a
              WHERE wid=$1 AND operation_id=$2 AND subject_id=$3 AND (settled_at IS NULL OR EXISTS(
                  SELECT FROM app.pending_attachment_uploads u WHERE u.wid=a.wid AND u.object_key=a.object_key)
                  OR EXISTS(SELECT FROM app.pending_attachment_deletions d WHERE d.wid=a.wid AND d.object_key=a.object_key)
                  OR EXISTS(SELECT FROM app.outbox o WHERE o.wid=a.wid AND o.payload_ref=a.object_key
                  AND o.kind IN ('attachment.put','attachment.delete') AND o.state IN ('claimed','sending'))))
            OR (EXISTS(SELECT FROM app.bots WHERE wid=$1 AND id=$3 AND status='deleted')
              AND (EXISTS(SELECT FROM app.chat_attachments WHERE wid=$1 AND bot_id=$3)
                OR EXISTS(SELECT FROM app.archive_upload WHERE wid=$1 AND bot_id=$3)
                OR EXISTS(SELECT FROM app.file_annotations WHERE wid=$1 AND bot_id=$3)))
            OR EXISTS(SELECT FROM app.attachment_retained r JOIN app.pending_attachment_uploads u USING(wid,attachment_id)
                WHERE r.wid=$1 AND r.operation_id=$2 AND r.subject_id=$3)",
        )
        .bind(wid)
        .bind(operation)
        .bind(bot)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        Ok(if retry {
            AttachmentProgress::NeedsRetry
        } else if pending {
            AttachmentProgress::Pending
        } else {
            AttachmentProgress::Complete
        })
    }
}

impl PgWrite {
    async fn track_withdrawal(
        &mut self,
        op: &str,
        bot: &str,
        key: &str,
        settled: bool,
    ) -> Result<()> {
        let wid = self.context().wid();
        sqlx::query("INSERT INTO app.attachment_withdrawals(wid,operation_id,object_key,subject_id,settled_at)
            VALUES($1,$2,$3,$4,$5) ON CONFLICT(wid,operation_id,object_key) DO UPDATE SET settled_at=excluded.settled_at")
            .bind(wid).bind(op).bind(key).bind(bot).bind(settled.then(now_ms)).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }

    #[cfg(feature = "test-support")]
    pub async fn explain_archive_cleanup(&mut self, bot: &str) -> Result<String> {
        self.lock_workflow().await?;
        let sql = format!("EXPLAIN (ANALYZE, BUFFERS, COSTS OFF) {CLEAN_ARCHIVES}");
        Ok(sqlx::query_scalar::<_, String>(&sql)
            .bind(self.context().wid())
            .bind(bot)
            .bind("")
            .bind(64_i64)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?
            .join("\n"))
    }

    pub async fn clean_attachment_page(
        &mut self,
        operation: &str,
        bot: &str,
        cursor: &str,
        limit: u16,
        links: &Links,
    ) -> Result<Option<String>> {
        self.lock_workflow().await?;
        self.attachment_operation(operation, bot).await?;
        let wid = self.context().wid();
        if !(1..=64).contains(&limit) {
            return Err(CoreError::Invalid);
        }
        let allowed=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.bot_lifecycle_operations l
            JOIN app.bots b ON b.wid=l.wid AND b.id=l.bot_id
            WHERE l.wid=$1 AND l.id=$2 AND l.bot_id=$3 AND l.phase='attachments' AND b.status='deleted')")
            .bind(wid).bind(operation).bind(bot).fetch_one(self.connection()).await.map_err(db_error)?;
        if !allowed {
            return Err(CoreError::Conflict);
        }
        // A page of only fragments/annotations must also advance the
        // cursor. D06 rejects a repeated cursor to prevent cleanup loops.
        let mut remaining = i64::from(limit);
        let mut after = cursor;
        if cursor.is_empty() || cursor.starts_with("archive:") {
            let archives = sqlx::query_scalar::<_, String>(CLEAN_ARCHIVES)
                .bind(wid)
                .bind(bot)
                .bind(cursor.strip_prefix("archive:").unwrap_or(""))
                .bind(remaining)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
            remaining -= archives.len() as i64;
            if remaining == 0 {
                return Ok(Some(format!(
                    "archive:{}",
                    archives.last().ok_or(CoreError::Internal)?
                )));
            }
            after = "";
        }
        if after.is_empty() || after.starts_with("note:") {
            let since = after
                .strip_prefix("note:")
                .unwrap_or("0")
                .parse::<i64>()
                .map_err(|_| CoreError::Invalid)?;
            let notes=sqlx::query_scalar::<_,i64>("WITH page AS MATERIALIZED (
                SELECT legacy_seq FROM app.file_annotations WHERE wid=$1 AND bot_id=$2 AND legacy_seq>$3
                ORDER BY legacy_seq LIMIT $4 FOR UPDATE)
                DELETE FROM app.file_annotations a USING page p
                WHERE a.wid=$1 AND a.legacy_seq=p.legacy_seq RETURNING a.legacy_seq")
                .bind(wid).bind(bot).bind(since).bind(remaining)
                .fetch_all(self.connection()).await.map_err(db_error)?;
            remaining -= notes.len() as i64;
            if remaining == 0 {
                return Ok(Some(format!(
                    "note:{}",
                    notes.into_iter().max().ok_or(CoreError::Internal)?
                )));
            }
            after = "";
        }
        let after = after.strip_prefix("file:").unwrap_or(after);
        let records = sqlx::query(
            "SELECT c.* FROM app.chat_attachments c WHERE wid=$1 AND bot_id=$2 AND id>$3
            ORDER BY id LIMIT $4 FOR UPDATE",
        )
        .bind(wid)
        .bind(bot)
        .bind(after)
        .bind(remaining)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let full = records.len() == remaining as usize;
        let mut last = None;
        for row in records {
            let row = record(row)?;
            if links.retained(self, &row).await? {
                // The old Bot may not remain as an owner after D06's final
                // check. Preserve bytes and metadata for independently
                // authorized references, never the former session's access.
                sqlx::query(
                    "INSERT INTO app.attachment_retained(wid,operation_id,attachment_id,subject_id)
                    VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
                )
                .bind(wid)
                .bind(operation)
                .bind(&row.file.id)
                .bind(bot)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
                sqlx::query("UPDATE app.chat_attachments SET bot_id=NULL,session_id=NULL,message_id=NULL,created_at=NULL
                    WHERE wid=$1 AND bot_id=$2 AND id=$3")
                    .bind(wid).bind(bot).bind(&row.file.id).execute(self.connection()).await.map_err(db_error)?;
                sqlx::query(
                    "UPDATE app.archive_upload SET bot_id=NULL,session_id=''
                    WHERE wid=$1 AND bot_id=$2 AND id=$3 AND complete",
                )
                .bind(wid)
                .bind(bot)
                .bind(&row.file.id)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            } else {
                // The BEFORE DELETE trigger queues exactly this same union.
                let keys=sqlx::query_scalar::<_,String>("SELECT object_key FROM app.attachment_objects WHERE wid=$1 AND attachment_id=$2
                  UNION SELECT object_key FROM app.pending_attachment_uploads WHERE wid=$1 AND attachment_id=$2 ORDER BY object_key")
                    .bind(wid).bind(&row.file.id).fetch_all(self.connection()).await.map_err(db_error)?;
                // Removing an old reference is allowed even if a prior delete
                // still owns the reservation. Only publishers need the guard.
                for key in &keys {
                    self.lock_attachment_object(key).await?;
                }
                self.withdraw_attachment(&row.file.id).await?;
                for key in keys {
                    let settled = sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(SELECT FROM app.outbox WHERE wid=$1 AND payload_ref=$2
                            AND kind='attachment.delete' AND state='sent')
                         AND NOT EXISTS(SELECT FROM app.outbox WHERE wid=$1 AND payload_ref=$2
                            AND kind IN ('attachment.put','attachment.delete')
                            AND state IN ('ready','claimed','sending','unknown'))",
                    )
                    .bind(wid)
                    .bind(&key)
                    .fetch_one(self.connection())
                    .await
                    .map_err(db_error)?;
                    self.track_withdrawal(operation, bot, &key, settled).await?;
                    if settled {
                        // The withdrawal trigger may have just requeued this key.
                        self.deleted_object(&key).await?;
                    }
                }
            }
            last = Some(format!("file:{}", row.file.id));
        }
        Ok(if full { last } else { None })
    }

    /// The caller holds the D06 object lock. The pending table survives
    /// withdrawal of the original row, including lost PUT acknowledgments.
    async fn attachment_disposition(&mut self, key: &str, links: &Links) -> Result<Disposition> {
        let wid = self.context().wid();
        let (pending,deleted,upload)=sqlx::query_as::<_,(bool,bool,bool)>("SELECT
           EXISTS(SELECT FROM app.pending_attachment_deletions WHERE wid=$1 AND object_key=$2)
           OR EXISTS(SELECT FROM app.outbox WHERE wid=$1 AND kind='attachment.delete' AND payload_ref=$2 AND state IN ('ready','claimed','sending','unknown')),
           EXISTS(SELECT FROM app.outbox WHERE wid=$1 AND kind='attachment.delete' AND payload_ref=$2 AND state='sent'),
           EXISTS(SELECT FROM app.outbox WHERE wid=$1 AND kind='attachment.put' AND payload_ref=$2 AND state IN ('ready','claimed','sending','unknown'))")
           .bind(wid).bind(key).fetch_one(self.connection()).await.map_err(db_error)?;
        if pending {
            return Ok(Disposition::Managed { settled: false });
        }
        // An unconfirmed upload is not proof of a usable shared object.
        // The pending key keeps this operation open until PUT is settled.
        if self.object_pending(key).await?.is_some() {
            return Ok(Disposition::Managed { settled: false });
        }
        if upload {
            // A lost PUT after the original row disappeared still belongs
            // to D14. queue_deletions waits for its authoritative outcome.
            sqlx::query(
                "INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at)
                VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
            )
            .bind(wid)
            .bind(key)
            .bind(now_ms())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            return Ok(Disposition::Managed { settled: false });
        }
        if self.object_referenced(key).await?
            || self.avatar_references_attachment(key).await?
            || links.cli_object(self, key).await?
        {
            return Ok(Disposition::Shared);
        }
        Ok(if deleted {
            Disposition::Managed { settled: true }
        } else {
            Disposition::Unmanaged
        })
    }

    pub async fn handoff_attachment_object(
        &mut self,
        operation: &str,
        bot: &str,
        key: &str,
        links: &Links,
    ) -> Result<ObjectDisposition> {
        self.attachment_operation(operation, bot).await?;
        let wid = self.context().wid();
        self.lock_attachment_object(key).await?;
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM app.attachment_withdrawals
            WHERE wid=$1 AND operation_id=$2 AND object_key=$3)",
        )
        .bind(wid)
        .bind(operation)
        .bind(key)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?
        {
            return Ok(ObjectDisposition::Managed);
        }
        match self.attachment_disposition(key, links).await? {
            Disposition::Shared => Ok(ObjectDisposition::Shared),
            Disposition::Unmanaged => Ok(ObjectDisposition::Unmanaged),
            Disposition::Managed { settled } => {
                self.track_withdrawal(operation, bot, key, settled).await?;
                if !settled {
                    self.notify_on_commit("attachments.objects");
                }
                Ok(ObjectDisposition::Managed)
            }
        }
    }
}

impl PgWrite {
    async fn lock_attachment_object(&mut self, key: &str) -> Result<()> {
        if key.is_empty() {
            return Err(CoreError::Invalid);
        }
        // D06 uses seed 607 and the same wid/key concatenation.
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended(app.current_wid()::text||$1,607))",
        )
        .bind(key)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    /// D25 and other publishers must use this in the same transaction as
    /// the new reference, taking the workflow lock before any row locks.
    pub async fn guard_attachment_object_reference(&mut self, key: &str) -> Result<()> {
        self.lock_workflow().await?;
        self.guard_bot_object_reference(key).await?;
        // Imported deletions may not have an outbox row yet. Every round
        // counts, including old unknowns without a durable reservation.
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM app.pending_attachment_deletions
            WHERE wid=app.current_wid() AND object_key=$1
            UNION ALL SELECT FROM app.outbox WHERE wid=app.current_wid()
            AND kind='attachment.delete' AND payload_ref=$1 AND state IN ('ready','claimed','sending','unknown','sent'))",
        )
        .bind(key)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }

    pub async fn reserve_attachment_delete(
        &mut self,
        a: &crate::postgres::Attempt,
    ) -> Result<bool> {
        if a.kind != DELETE {
            return Err(CoreError::Invalid);
        }
        // In both domains, lock the delivery record before the object.
        // A stale claim must never reserve a key on behalf of a new sender.
        let key = &a.payload_ref;
        let epoch = i64::try_from(self.fence().epoch()).map_err(|_| CoreError::Invalid)?;
        sqlx::query(
            "SELECT 1 FROM app.outbox WHERE wid=app.current_wid() AND effect_key=$1
            AND kind='attachment.delete' AND payload_ref=$2 AND attempt_id=$3 AND claim_epoch=$4
            AND state='sending' AND claim_until>clock_timestamp() FOR UPDATE",
        )
        .bind(a.key.as_str())
        .bind(key)
        .bind(a.attempt_id)
        .bind(epoch)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::StaleFence)?;
        self.guard_bot_object_reference(key).await?;
        if self.object_referenced(key).await? || self.avatar_references_attachment(key).await? {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO app.bot_object_reservations(wid,object_key,token)
            VALUES(app.current_wid(),$1,'d14:'||$2::uuid::text)",
        )
        .bind(key)
        .bind(a.attempt_id)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(true)
    }
    pub async fn avatar_references_attachment(&mut self, key: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.bot_avatar_objects WHERE wid=app.current_wid() AND object_key=$1)")
            .bind(key).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn release_attachment_delete(&mut self, a: &crate::postgres::Attempt) -> Result<()> {
        if a.kind != DELETE {
            return Err(CoreError::Invalid);
        }
        self.lock_attachment_object(&a.payload_ref).await?;
        sqlx::query(
            "DELETE FROM app.bot_object_reservations WHERE wid=app.current_wid()
            AND object_key=$1 AND token='d14:'||$2::uuid::text",
        )
        .bind(&a.payload_ref)
        .bind(a.attempt_id)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
}

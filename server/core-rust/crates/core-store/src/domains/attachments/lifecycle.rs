//! D06 drives these steps inside its own lifecycle transaction. The durable
//! association is independent of the chat row, which withdrawal removes.
use super::*;
use crate::postgres::PgRead;
use core_domain::CoreError;

type Links = dyn References<PgRead, PgWrite>;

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
        let (retry, pending) = sqlx::query_as::<_, (bool, bool)>(
            "SELECT
            EXISTS(SELECT FROM app.attachment_withdrawals a
              WHERE wid=$1 AND operation_id=$2 AND subject_id=$3 AND settled_at IS NULL AND (
                EXISTS(SELECT FROM app.outbox o WHERE o.wid=a.wid AND o.payload_ref=a.object_key
                  AND o.kind IN ('attachment.put','attachment.delete') AND o.state='unknown')
                OR NOT EXISTS(SELECT FROM app.pending_attachment_deletions d
                   WHERE d.wid=a.wid AND d.object_key=a.object_key))),
            EXISTS(SELECT FROM app.attachment_withdrawals
              WHERE wid=$1 AND operation_id=$2 AND subject_id=$3 AND settled_at IS NULL)
            OR EXISTS(SELECT FROM app.chat_attachments c WHERE c.wid=$1 AND c.bot_id=$3
                AND NOT EXISTS(SELECT FROM app.attachment_retained r WHERE r.wid=$1
                    AND r.operation_id=$2 AND r.attachment_id=c.id AND r.subject_id=$3))
            OR EXISTS(SELECT FROM app.archive_upload WHERE wid=$1 AND bot_id=$3 AND NOT complete)",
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
    async fn track_withdrawal(&mut self, op: &str, bot: &str, key: &str) -> Result<()> {
        let wid = self.context().wid();
        sqlx::query("INSERT INTO app.attachment_withdrawals(wid,operation_id,object_key,subject_id)
            VALUES($1,$2,$3,$4) ON CONFLICT(wid,operation_id,object_key) DO UPDATE SET settled_at=NULL")
            .bind(wid).bind(op).bind(key).bind(bot).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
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
        let n=sqlx::query("DELETE FROM app.archive_upload WHERE wid=$1 AND id IN
            (SELECT id FROM app.archive_upload WHERE wid=$1 AND bot_id=$2 AND NOT complete ORDER BY id LIMIT $3 FOR UPDATE)")
            .bind(wid).bind(bot).bind(i64::from(limit)).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n == u64::from(limit) {
            return Ok(Some(cursor.to_owned()));
        }
        let remaining = i64::from(limit) - n as i64;
        let records=sqlx::query("SELECT c.* FROM app.chat_attachments c WHERE wid=$1 AND bot_id=$2 AND id>$3
            AND NOT EXISTS (SELECT FROM app.attachment_retained x WHERE x.wid=c.wid AND x.operation_id=$5 AND x.attachment_id=c.id)
            ORDER BY id LIMIT $4 FOR UPDATE")
            .bind(wid).bind(bot).bind(cursor).bind(remaining).bind(operation)
            .fetch_all(self.connection()).await.map_err(db_error)?;
        let full = records.len() == remaining as usize;
        let mut last = None;
        for row in records {
            let row = record(row)?;
            if links.retained(self, &row).await? {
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
            } else {
                // The BEFORE DELETE trigger queues exactly this same union.
                let keys=sqlx::query_scalar::<_,String>("SELECT object_key FROM app.attachment_objects WHERE wid=$1 AND attachment_id=$2
                  UNION SELECT object_key FROM app.pending_attachment_uploads WHERE wid=$1 AND attachment_id=$2 ORDER BY object_key")
                    .bind(wid).bind(&row.file.id).fetch_all(self.connection()).await.map_err(db_error)?;
                for key in keys {
                    self.guard_attachment_key(&key).await?;
                    self.track_withdrawal(operation, bot, &key).await?;
                }
                self.withdraw_attachment(&row.file.id).await?;
            }
            last = Some(row.file.id);
        }
        Ok(if full { last } else { None })
    }

    /// Invoked while D06 holds the same per-object lock. Replaying a
    /// completed transfer cannot authorize a fresh delete by the old owner.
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
        let (owned,pending)=sqlx::query_as::<_,(bool,bool)>("SELECT
          EXISTS(SELECT FROM app.attachment_withdrawals WHERE wid=$1 AND operation_id=$2 AND object_key=$3),
          EXISTS(SELECT FROM app.pending_attachment_deletions WHERE wid=$1 AND object_key=$3)
          OR EXISTS(SELECT FROM app.outbox WHERE wid=$1 AND kind='attachment.delete' AND payload_ref=$3 AND state IN ('ready','claimed','sending','unknown'))")
          .bind(wid).bind(operation).bind(key).fetch_one(self.connection()).await.map_err(db_error)?;
        if owned {
            return Ok(ObjectDisposition::Managed);
        }
        if pending {
            self.track_withdrawal(operation, bot, key).await?;
            self.notify_on_commit("attachments.objects");
            return Ok(ObjectDisposition::Managed);
        }
        if self.object_referenced(key).await? || links.cli_object(self, key).await? {
            return Ok(ObjectDisposition::Shared);
        }
        // A second lifecycle can import the same immutable key after the
        // first operation's queue has already drained. Preserve its receipt.
        let history=sqlx::query("INSERT INTO app.attachment_withdrawals(wid,operation_id,subject_id,object_key,settled_at)
            SELECT $1,$2,$3,$4,$5 WHERE EXISTS(SELECT FROM app.outbox
             WHERE wid=$1 AND kind='attachment.delete' AND payload_ref=$4 AND state='sent')
            ON CONFLICT DO NOTHING")
            .bind(wid).bind(operation).bind(bot).bind(key).bind(now_ms())
            .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        Ok(if history == 1 {
            ObjectDisposition::Managed
        } else {
            ObjectDisposition::Unmanaged
        })
    }
}

// b1417f7be predates D06's inherent method. Keep the compatibility
// implementation local to D14. The D06 method takes precedence on integration.
pub trait BotObjectGuard {
    fn guard_bot_object_reference(&mut self, key: &str) -> impl Future<Output = Result<()>> + Send;
}
impl BotObjectGuard for PgWrite {
    async fn guard_bot_object_reference(&mut self, key: &str) -> Result<()> {
        self.lock_attachment_object(key).await?;
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM app.bot_object_reservations
          WHERE wid=app.current_wid() AND object_key=$1)",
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

    pub(super) async fn guard_attachment_key(&mut self, key: &str) -> Result<()> {
        self.guard_bot_object_reference(key).await?;
        // Includes pre-reservation unknowns recovered from the old queue.
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM app.outbox WHERE wid=app.current_wid()
            AND kind='attachment.delete' AND payload_ref=$1 AND state IN ('sending','unknown'))",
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
        let key = &a.payload_ref;
        self.guard_bot_object_reference(key).await?;
        if self.object_referenced(key).await? || self.avatar_references_attachment(key).await? {
            return Ok(false);
        }
        let inserted=sqlx::query("INSERT INTO app.bot_object_reservations(wid,object_key,token)
            SELECT wid,payload_ref,'d14:'||attempt_id::text FROM app.outbox
            WHERE wid=app.current_wid() AND effect_key=$1 AND kind='attachment.delete' AND payload_ref=$2
             AND attempt_id=$3 AND state='sending' AND claim_until>clock_timestamp() FOR UPDATE")
            .bind(a.key.as_str()).bind(key).bind(a.attempt_id)
            .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if inserted != 1 {
            return Err(CoreError::StaleFence);
        }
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

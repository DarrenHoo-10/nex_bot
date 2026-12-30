use super::*;
use crate::{
    WriteTx,
    events::{Effect, EffectKey},
    postgres::{Attempt, PgRead},
};
use core_domain::{CoreError, legacy_digest::hash};
pub const PUT: &str = "attachment.put";
pub const DELETE: &str = "attachment.delete";
pub fn object_effect(kind: &str, key: &str) -> Result<EffectKey> {
    EffectKey::new(kind, &hash(key), "oss", 0)
}
impl PgWrite {
    /// Pin the D08 attempt before leaving the transaction for an OSS read.
    /// The image write and ToolReceipt must settle this exact attempt together.
    pub async fn chat_image_attempt(
        &mut self,
        op: &core_domain::domains::runtime::Operation,
    ) -> Result<Attempt> {
        use core_domain::domains::runtime::TOOLS;
        let (key, attempt_id): (String, uuid::Uuid) = sqlx::query_as(
            "SELECT o.effect_key,o.attempt_id FROM app.tool_calls c
             JOIN app.outbox o ON (o.wid,o.effect_key,o.payload_ref)=(c.wid,c.effect_key,c.id)
             WHERE c.wid=app.current_wid() AND c.id=$1 AND c.task_id=$2 AND c.version=$3
               AND c.argument_hash=$4 AND c.tool_name=$5 AND c.tool_name IN ('sticker.save','user.avatar')
               AND c.status='executing' AND o.kind=$6 AND o.state='sending' AND o.claim_epoch=$7
               AND o.attempt_id IS NOT NULL AND o.claim_until>clock_timestamp()",
        )
        .bind(&op.call_id)
        .bind(&op.task)
        .bind(op.version)
        .bind(&op.hash)
        .bind(&op.action)
        .bind(TOOLS)
        .bind(self.fence().epoch() as i64)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Forbidden)?;
        Ok(Attempt {
            key: EffectKey::from_stored(&key)?,
            attempt_id,
            kind: TOOLS.into(),
            payload_ref: op.call_id.clone(),
        })
    }
}
// Start from the remaining local copies (including completed multipart files)
// and the orphan index. Published message history need not be scanned again.
// Detached files still have an independent todo/memory owner.
pub(super) const SWEEP_CANDIDATES: &str = r#"FROM (
    SELECT wid,id FROM app.attachment_bytes WHERE $3 AND wid=$1
    UNION SELECT wid,id FROM app.archive_upload WHERE $3 AND wid=$1 AND complete
    UNION SELECT wid,id FROM app.chat_attachments
        WHERE wid=$1 AND message_id IS NULL AND created_at<$2
    UNION SELECT wid,attachment_id FROM app.attachment_retained WHERE wid=$1
 ) c JOIN app.chat_attachments a USING(wid,id)
 LEFT JOIN app.attachment_retained r ON a.bot_id IS NULL AND (r.wid,r.attachment_id)=(a.wid,a.id)
 WHERE a.wid=$1 AND a.sweep_at<=$4 AND
 (r.subject_id IS NOT NULL OR EXISTS(SELECT FROM app.bots b WHERE (b.wid,b.id)=(a.wid,a.bot_id) AND b.status<>'deleted'))
 AND ((a.message_id IS NULL AND (a.created_at<$2 OR r.subject_id IS NOT NULL)) OR (a.archive_error IS NULL AND NOT EXISTS(
    SELECT FROM app.pending_attachment_uploads p JOIN app.outbox o ON o.wid=p.wid AND o.payload_ref=p.object_key
    WHERE p.wid=a.wid AND p.attachment_id=a.id AND o.kind='attachment.put'
    AND o.state IN ('ready','claimed','sending','unknown'))))"#;

pub(super) const STALE_INTENT: &str = "NOT EXISTS(SELECT FROM app.chat_attachments a WHERE a.wid=p.wid AND a.id=p.attachment_id)
 OR EXISTS(SELECT FROM app.attachment_objects o WHERE o.wid=p.wid AND o.attachment_id=p.attachment_id
    AND (o.object_key<>p.object_key OR (
        NOT EXISTS(SELECT FROM app.attachment_bytes b WHERE b.wid=p.wid AND b.id=p.attachment_id)
        AND NOT EXISTS(SELECT FROM app.archive_upload u WHERE u.wid=p.wid AND u.id=p.attachment_id AND u.complete))))";

impl PgRead {
    /// Idle wakeups use a read-only snapshot. These hints
    /// never authorize deletion: the writer repeats the actual predicates.
    pub async fn attachment_sweep_due(&mut self, at: i64, migrate: bool) -> Result<bool> {
        let sql = format!(
            "SELECT EXISTS(SELECT {SWEEP_CANDIDATES})
              OR EXISTS(SELECT FROM app.archive_upload WHERE wid=$1 AND NOT complete AND updated<$5)
              OR ($3 AND EXISTS(SELECT FROM app.pending_attachment_uploads p
                WHERE p.wid=$1 AND ({STALE_INTENT})))"
        );
        sqlx::query_scalar(&sql)
            .bind(self.context().wid())
            .bind(at - 86400000)
            .bind(migrate)
            .bind(at - 60000)
            .bind(at - 3600000)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
}

impl<M: Send> PgTx<M> {
    pub async fn object_referenced(&mut self, key: &str) -> Result<bool> {
        let w = self.context().wid();
        let legacy_id = key
            .rsplit('/')
            .next()
            .and_then(|name| name.strip_suffix(".enc"));
        sqlx::query_scalar("SELECT EXISTS(
            SELECT FROM app.attachment_objects WHERE wid=$1 AND object_key=$2
            UNION ALL SELECT FROM app.pending_attachment_uploads WHERE wid=$1 AND object_key=$2
            UNION ALL SELECT FROM app.group_files WHERE wid=$1 AND (object_key=$2 OR upload_key=$2)
            UNION ALL SELECT FROM app.cli_agent_images WHERE wid=$1 AND upload_key=$2
            UNION ALL SELECT FROM app.archive_upload WHERE wid=$1 AND object_key=$2
            UNION ALL SELECT FROM app.archive_upload WHERE wid=$1 AND object_key IS NULL AND id=$3)")
            .bind(w).bind(key).bind(legacy_id).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn attachment_has_local_copy(&mut self, id: &str) -> Result<bool> {
        let w = self.context().wid();
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.attachment_bytes WHERE wid=$1 AND id=$2
                UNION ALL SELECT FROM app.archive_upload WHERE wid=$1 AND id=$2 AND complete)",
        )
        .bind(w)
        .bind(id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn attachment_migratable(&mut self, id: &str) -> Result<bool> {
        let w = self.context().wid();
        sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM app.chat_attachments a
                WHERE a.wid=$1 AND a.id=$2 AND a.archive_error IS NULL
                  AND (EXISTS(SELECT FROM app.attachment_bytes b WHERE b.wid=a.wid AND b.id=a.id)
                    OR EXISTS(SELECT FROM app.archive_upload u WHERE u.wid=a.wid AND u.id=a.id AND u.complete))
            )",
        )
        .bind(w)
        .bind(id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn object_pending(&mut self, key: &str) -> Result<Option<String>> {
        Ok(self.upload_target(key).await?.map(|(_, id)| id))
    }
    pub async fn active_upload(&mut self, key: &str) -> Result<Option<(EffectKey, bool, bool)>> {
        let w = self.context().wid();
        let row=sqlx::query_as::<_,(String,bool,bool)>("SELECT effect_key,state='ready' AND due_at<=clock_timestamp(),state='unknown'
          FROM app.outbox WHERE wid=$1 AND kind='attachment.put' AND payload_ref=$2 AND state IN ('ready','claimed','sending','unknown')")
            .bind(w).bind(key).fetch_optional(self.connection()).await.map_err(db_error)?;
        row.map(|(k, due, unknown)| Ok((EffectKey::from_stored(&k)?, due, unknown)))
            .transpose()
    }
    pub async fn sealed_hash(&mut self, id: &str) -> Result<Option<String>> {
        let w = self.context().wid();
        sqlx::query_scalar("SELECT sealed_hash FROM app.archive_upload WHERE wid=$1 AND id=$2 AND complete AND sealed_hash IS NOT NULL")
            .bind(w).bind(id).fetch_optional(self.connection()).await.map_err(db_error)
    }
    pub async fn wire_bytes(&mut self, id: &str) -> Result<String> {
        let w = self.context().wid();
        let pieces = sqlx::query_scalar::<_, String>(
            "SELECT wire_piece FROM app.archive_part WHERE wid=$1 AND id=$2 ORDER BY part",
        )
        .bind(w)
        .bind(id)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        Ok(pieces.concat())
    }
}
impl PgWrite {
    /// Only a live attempt can stage bytes. A crash before the final hash
    /// commits leaves no published body and a later attempt can start over.
    pub async fn freeze_piece(
        &mut self,
        a: &Attempt,
        id: &str,
        index: i32,
        piece: &str,
        digest: Option<&str>,
    ) -> Result<()> {
        let w = self.context().wid();
        let epoch = self.fence().epoch() as i64;
        let result=sqlx::query("UPDATE app.archive_part SET wire_piece=$4 WHERE wid=$1 AND id=$2 AND part=$3
          AND EXISTS(SELECT FROM app.outbox WHERE wid=$1 AND effect_key=$5 AND attempt_id=$6 AND claim_epoch=$7
          AND state='sending' AND claim_until>clock_timestamp() FOR UPDATE)
          AND EXISTS(SELECT FROM app.archive_upload WHERE wid=$1 AND id=$2 AND complete AND sealed_hash IS NULL FOR UPDATE)")
          .bind(w).bind(id).bind(index).bind(piece).bind(a.key.as_str()).bind(a.attempt_id).bind(epoch)
          .execute(self.connection()).await.map_err(db_error)?;
        if result.rows_affected() != 1 {
            return Err(CoreError::StaleFence);
        }
        if let Some(hash) = digest {
            let saved=sqlx::query("UPDATE app.archive_upload SET sealed_hash=$3 WHERE wid=$1 AND id=$2 AND sealed_hash IS NULL
              AND NOT EXISTS(SELECT FROM app.archive_part WHERE wid=$1 AND id=$2 AND wire_piece IS NULL)")
              .bind(w).bind(id).bind(hash).execute(self.connection()).await.map_err(db_error)?;
            if saved.rows_affected() != 1 {
                return Err(CoreError::Conflict);
            }
        }
        Ok(())
    }
}

pub struct ObjectProbes {
    wid: uuid::Uuid,
    cut: uuid::Uuid,
    at: i64,
    rows: Vec<(String, uuid::Uuid)>,
}

impl ObjectProbes {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

impl PgRead {
    pub async fn unknown_objects(&mut self, at: i64) -> Result<ObjectProbes> {
        let wid = self.context().wid();
        let rows = sqlx::query_as(
            "SELECT o.effect_key,o.attempt_id
          FROM app.outbox o LEFT JOIN app.attachment_probe p USING(wid,effect_key)
          WHERE o.wid=$1 AND o.kind IN ('attachment.put','attachment.delete') AND o.state='unknown'
          AND (p.attempt_id IS DISTINCT FROM o.attempt_id OR p.next_check<=$2)
          ORDER BY p.next_check NULLS FIRST,o.due_at,o.effect_key LIMIT 16",
        )
        .bind(wid)
        .bind(at)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        Ok(ObjectProbes {
            wid,
            cut: self.cut_id(),
            at,
            rows,
        })
    }
}

impl PgWrite {
    /// Reserve only the same unknown attempts. A concurrent worker that
    /// already started backoff wins, even on simultaneous first insertion.
    pub async fn reserve_object_probes(&mut self, page: ObjectProbes) -> Result<Vec<Attempt>> {
        if page.wid != self.context().wid() || page.cut != self.cut_id() {
            return Err(CoreError::Forbidden);
        }
        let (keys, attempts): (Vec<_>, Vec<_>) = page.rows.into_iter().unzip();
        let boot = self.fence().owner_boot();
        let rows=sqlx::query_as::<_,(String,uuid::Uuid,String,String)>("WITH batch AS MATERIALIZED (
          SELECT o.wid,o.effect_key,o.attempt_id,o.kind,o.payload_ref,p.attempt_id AS previous,p.next_check,p.checks,p.owner_boot,
          CASE WHEN p.attempt_id=o.attempt_id AND p.owner_boot=$3 THEN least(8,p.checks+1) ELSE 1 END n
          FROM unnest($4::text[],$5::uuid[]) c(effect_key,attempt_id)
          JOIN app.outbox o ON o.wid=$1 AND o.effect_key=c.effect_key AND o.attempt_id=c.attempt_id
          LEFT JOIN app.attachment_probe p ON p.wid=o.wid AND p.effect_key=o.effect_key
          WHERE o.kind IN ('attachment.put','attachment.delete') AND o.state='unknown'
          AND (p.attempt_id IS DISTINCT FROM o.attempt_id OR p.next_check<=$2)
        ), reserved AS (
          INSERT INTO app.attachment_probe AS target(wid,effect_key,attempt_id,checks,next_check,owner_boot)
          SELECT wid,effect_key,attempt_id,n,$2+60000*least(60,1<<least(6,n-1)),$3 FROM batch ORDER BY effect_key
          ON CONFLICT(wid,effect_key) DO UPDATE SET checks=excluded.checks,next_check=excluded.next_check,
              attempt_id=excluded.attempt_id,owner_boot=$3
          WHERE EXISTS(SELECT FROM batch b WHERE b.effect_key=target.effect_key AND b.previous=target.attempt_id
              AND b.next_check=target.next_check AND b.checks=target.checks AND b.owner_boot IS NOT DISTINCT FROM target.owner_boot)
          RETURNING effect_key,attempt_id
        ) SELECT effect_key,attempt_id,kind,payload_ref FROM batch JOIN reserved USING(effect_key,attempt_id)")
        .bind(page.wid).bind(page.at).bind(boot).bind(keys).bind(attempts)
        .fetch_all(self.connection()).await.map_err(db_error)?;
        rows.into_iter()
            .map(|(k, attempt_id, kind, payload_ref)| {
                Ok(Attempt {
                    key: EffectKey::from_stored(&k)?,
                    attempt_id,
                    kind,
                    payload_ref,
                })
            })
            .collect()
    }
    pub async fn resume_object_probe(&mut self, key: &EffectKey) -> Result<()> {
        let w = self.context().wid();
        sqlx::query("UPDATE app.attachment_probe SET checks=0,next_check=0 WHERE wid=$1 AND effect_key=$2 AND checks>=8")
            .bind(w).bind(key.as_str()).execute(self.connection()).await.map_err(db_error)?;
        self.notify_on_commit("attachments.archive");
        Ok(())
    }
    pub async fn release_object_claim(&mut self, a: &Attempt) -> Result<()> {
        let w = self.context().wid();
        let epoch = self.fence().epoch() as i64;
        sqlx::query("UPDATE app.outbox SET state='ready',claim_epoch=NULL,attempt_id=NULL,claim_until=NULL
         WHERE wid=$1 AND effect_key=$2 AND attempt_id=$3 AND claim_epoch=$4 AND state='claimed' AND kind IN ('attachment.put','attachment.delete')")
            .bind(w).bind(a.key.as_str()).bind(a.attempt_id).bind(epoch).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn finish_probe(&mut self, a: &Attempt) -> Result<()> {
        let w = self.context().wid();
        sqlx::query(
            "DELETE FROM app.attachment_probe WHERE wid=$1 AND effect_key=$2 AND attempt_id=$3",
        )
        .bind(w)
        .bind(a.key.as_str())
        .bind(a.attempt_id)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
    /// 429 explicitly rejected the operation. Keep the same key and attempts.
    /// This is restricted to idempotent OSS writes and never replays an unknown.
    pub async fn retry_object(&mut self, a: &Attempt) -> Result<()> {
        let w = self.context().wid();
        let epoch = self.fence().epoch() as i64;
        let n=sqlx::query("UPDATE app.outbox SET state='ready',claim_epoch=NULL,attempt_id=NULL,claim_until=NULL
         WHERE wid=$1 AND effect_key=$2 AND attempt_id=$3 AND claim_epoch=$4 AND state='sending' AND kind IN ('attachment.put','attachment.delete')")
         .bind(w).bind(a.key.as_str()).bind(a.attempt_id).bind(epoch).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() != 1 {
            return Err(CoreError::StaleFence);
        }
        Ok(())
    }
    pub(super) async fn enqueue_object(&mut self, kind: &str, key: &str, due: i64) -> Result<()> {
        let w = self.context().wid();
        // Older workers could stop at five rejections. A new round also
        // allows a cancelled deletion to be queued on a later withdrawal.
        let (round,active)=sqlx::query_as::<_,(i64,bool)>("SELECT count(*),coalesce(bool_or(state IN ('ready','claimed','sending','unknown')),false)
          FROM app.outbox WHERE wid=$1 AND kind=$2 AND payload_ref=$3").bind(w).bind(kind).bind(key)
          .fetch_one(self.connection()).await.map_err(db_error)?;
        if !active {
            let effect = EffectKey::new(
                kind,
                &hash(key),
                "oss",
                u32::try_from(round).map_err(|_| CoreError::Invalid)?,
            )?;
            self.enqueue(Effect {
                wid: w,
                key: effect,
                kind: kind.into(),
                payload_ref: key.into(),
                due_ms: due,
            })
            .await?;
            self.notify_on_commit("attachments.objects");
        }
        Ok(())
    }
    pub async fn stage_object(&mut self, id: &str, key: &str, at: i64) -> Result<()> {
        self.guard_attachment_object_reference(key).await?;
        let w = self.context().wid();
        sqlx::query(
            "INSERT INTO app.pending_attachment_uploads VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
        )
        .bind(w)
        .bind(id)
        .bind(key)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.enqueue_object(PUT, key, at).await
    }
    pub async fn confirm_object(&mut self, id: &str, key: &str, digest: &str) -> Result<()> {
        self.guard_attachment_object_reference(key).await?;
        let w = self.context().wid();
        let saved=sqlx::query("INSERT INTO app.attachment_objects(wid,attachment_id,object_key,ciphertext_hash)
 SELECT wid,id,$3,$4 FROM app.chat_attachments a WHERE wid=$1 AND id=$2 AND EXISTS
 (SELECT FROM app.pending_attachment_uploads WHERE wid=$1 AND attachment_id=$2 AND object_key=$3) FOR UPDATE
 ON CONFLICT(wid,attachment_id) DO UPDATE SET ciphertext_hash=excluded.ciphertext_hash
 WHERE attachment_objects.object_key=excluded.object_key")
 .bind(w).bind(id).bind(key).bind(digest).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if saved == 1 {
            // A D06 waiter may have arrived while this PUT was still pending.
            // Publication is evidence of retention, never of an outstanding DELETE.
            sqlx::query("UPDATE app.attachment_withdrawals SET settled_at=$3
                WHERE wid=$1 AND object_key=$2 AND settled_at IS NULL
                AND NOT EXISTS(SELECT FROM app.pending_attachment_deletions WHERE wid=$1 AND object_key=$2)")
                .bind(w).bind(key).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
            sqlx::query("DELETE FROM app.attachment_bytes WHERE wid=$1 AND id=$2")
                .bind(w)
                .bind(id)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            sqlx::query("DELETE FROM app.archive_upload WHERE wid=$1 AND id=$2")
                .bind(w)
                .bind(id)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            sqlx::query(
                "UPDATE app.chat_attachments SET archive_error=NULL
                 WHERE wid=$1 AND id=$2 AND archive_error IS NOT NULL",
            )
            .bind(w)
            .bind(id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        } else {
            sqlx::query("INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
 .bind(w).bind(key).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        }
        sqlx::query("DELETE FROM app.pending_attachment_uploads WHERE wid=$1 AND attachment_id=$2 AND object_key=$3")
 .bind(w).bind(id).bind(key).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    /// A concurrent last withdrawal can upsert the same queue entry just
    /// before cancellation removes it. Recheck after the DELETE. Later
    /// withdrawals insert a new debt once this transaction commits.
    pub(super) async fn cancel_referenced_delete(&mut self, key: &str) -> Result<()> {
        self.deleted_object(key).await?;
        if !self.object_referenced(key).await?
            && !self.avatar_references_attachment(key).await?
            && !self.cli_object(key).await?
        {
            sqlx::query(
                "INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at)
                VALUES(app.current_wid(),$1,$2) ON CONFLICT DO NOTHING",
            )
            .bind(key)
            .bind(now_ms())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            self.notify_on_commit("attachments.objects");
        }
        Ok(())
    }

    pub async fn deleted_object(&mut self, key: &str) -> Result<()> {
        let w = self.context().wid();
        sqlx::query("UPDATE app.attachment_withdrawals SET settled_at=$3 WHERE wid=$1 AND object_key=$2 AND settled_at IS NULL")
            .bind(w).bind(key).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("DELETE FROM app.pending_attachment_deletions WHERE wid=$1 AND object_key=$2")
            .bind(w)
            .bind(key)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub async fn queue_deletions(&mut self, at: i64) -> Result<bool> {
        let w = self.context().wid();
        let keys: Vec<String> = sqlx::query_scalar(
            "SELECT object_key FROM app.pending_attachment_deletions d
          WHERE wid=$1 AND next_retry_at<=$2 AND NOT EXISTS (
          SELECT FROM app.outbox o WHERE o.wid=d.wid AND o.payload_ref=d.object_key AND
           (o.kind='attachment.put' AND o.state IN ('ready','sending','claimed','unknown')
            OR o.kind='attachment.delete' AND o.state IN ('ready','claimed','sending','unknown')))
          ORDER BY next_retry_at,created_at,object_key LIMIT 64 FOR UPDATE SKIP LOCKED",
        )
        .bind(w)
        .bind(at)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let full = keys.len() == 64;
        for key in keys {
            if self.batch_full() {
                return Ok(true);
            }
            self.begin_item().await?;
            let result = self.enqueue_object(DELETE, &key, at).await;
            if self.end_item(result).await?.is_err() {
                // The parent holds the pending row. Back off only this key,
                // including lock timeouts, so it cannot monopolize the page.
                sqlx::query("UPDATE app.pending_attachment_deletions SET next_retry_at=$3 WHERE wid=$1 AND object_key=$2")
                    .bind(w).bind(key).bind(at+60000).execute(self.connection()).await.map_err(db_error)?;
            }
        }
        Ok(full)
    }
    /// Legacy synchronous WeCom upload cleanup. The scheduled archive job
    /// must use PgRead::plan_attachment_sweep instead.
    pub async fn sweep_attachments(&mut self, at: i64, migrate: bool) -> Result<Vec<Record>> {
        let w = self.context().wid();
        sqlx::query(
            "WITH page AS MATERIALIZED (
            SELECT id FROM app.archive_upload WHERE wid=$1 AND NOT complete AND updated<$2
            ORDER BY updated,id LIMIT 64 FOR UPDATE SKIP LOCKED)
            DELETE FROM app.archive_upload a USING page p WHERE a.wid=$1 AND a.id=p.id",
        )
        .bind(w)
        .bind(at - 3600000)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        let sql = format!(
            "SELECT a.id,a.name,a.mime,a.size,a.message_id,coalesce(a.bot_id,r.subject_id) AS bot_id,
                coalesce(a.session_id,'') AS session_id {SWEEP_CANDIDATES}
            ORDER BY a.sweep_at,a.created_at,a.legacy_seq LIMIT 20 FOR UPDATE OF a SKIP LOCKED"
        );
        sqlx::query(&sql)
            .bind(w)
            .bind(at - 86400000)
            .bind(migrate)
            .bind(at - 60000)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?
            .into_iter()
            .map(record)
            .collect()
    }
}
impl<M: Send> PgTx<M> {
    pub async fn attachment_expired(&mut self, id: &str, at: i64) -> Result<bool> {
        let w = self.context().wid();
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.chat_attachments WHERE wid=$1 AND id=$2 AND message_id IS NULL
            AND (created_at<$3 OR bot_id IS NULL AND EXISTS(
            SELECT FROM app.attachment_retained WHERE wid=$1 AND attachment_id=$2)))")
            .bind(w).bind(id).bind(at-86400000).fetch_one(self.connection()).await.map_err(db_error)
    }
}
impl PgWrite {
    /// claim_due is kind-wide. HTTP upload acknowledgements must never process
    /// an unrelated object's pending intent on the user's request.
    pub async fn claim_object(
        &mut self,
        key: &EffectKey,
    ) -> Result<Option<crate::postgres::Attempt>> {
        self.claim_object_at(key, now_ms()).await
    }
    pub async fn claim_object_at(&mut self, key: &EffectKey, at: i64) -> Result<Option<Attempt>> {
        let w = self.context().wid();
        let epoch = self.fence().epoch() as i64;
        let r=sqlx::query_as::<_,(uuid::Uuid,String,String)>("UPDATE app.outbox SET state='claimed',attempt_id=gen_random_uuid(),claim_epoch=$3,claim_until=clock_timestamp()+interval '15 seconds'
 WHERE wid=$1 AND effect_key=$2 AND state='ready' AND kind IN ('attachment.put','attachment.delete') AND due_at<=to_timestamp($4::bigint/1000.0) RETURNING attempt_id,payload_ref,kind")
 .bind(w).bind(key.as_str()).bind(epoch).bind(at).fetch_optional(self.connection()).await.map_err(db_error)?;
        Ok(
            r.map(|(attempt_id, payload_ref, kind)| crate::postgres::Attempt {
                key: key.clone(),
                attempt_id,
                payload_ref,
                kind,
            }),
        )
    }
}

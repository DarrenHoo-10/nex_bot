use super::*;
use crate::{
    WriteTx,
    events::{Effect, EffectKey, EffectState},
};
use core_domain::domains::sync_push::crypto::hash;
pub const PUT: &str = "attachment.put";
pub const DELETE: &str = "attachment.delete";
pub fn object_effect(kind: &str, key: &str) -> Result<EffectKey> {
    EffectKey::new(kind, &hash(key), "oss", 0)
}
impl<M: Send> PgTx<M> {
    pub async fn object_referenced(&mut self, key: &str) -> Result<bool> {
        let w = self.context().wid();
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.attachment_objects WHERE wid=$1 AND object_key=$2 UNION ALL SELECT FROM app.pending_attachment_uploads WHERE wid=$1 AND object_key=$2)")
 .bind(w).bind(key).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn object_pending(&mut self, key: &str) -> Result<Option<String>> {
        let w = self.context().wid();
        sqlx::query_scalar("SELECT attachment_id FROM app.pending_attachment_uploads WHERE wid=$1 AND object_key=$2")
 .bind(w).bind(key).fetch_optional(self.connection()).await.map_err(db_error)
    }
    pub async fn unknown_objects(&mut self) -> Result<Vec<(String, String)>> {
        let w = self.context().wid();
        sqlx::query_as("SELECT kind,payload_ref FROM app.outbox WHERE wid=$1 AND kind IN ($2,$3) AND state='unknown' ORDER BY due_at LIMIT 16")
 .bind(w).bind(PUT).bind(DELETE).fetch_all(self.connection()).await.map_err(db_error)
    }
}
impl PgWrite {
    async fn enqueue_object(&mut self, kind: &str, key: &str, due: i64) -> Result<()> {
        let effect = object_effect(kind, key)?;
        if self.effect_state(&effect).await?.is_none() {
            self.enqueue(Effect {
                wid: self.context().wid(),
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
        let w = self.context().wid();
        let saved=sqlx::query("INSERT INTO app.attachment_objects(wid,attachment_id,object_key,ciphertext_hash)
 SELECT wid,id,$3,$4 FROM app.chat_attachments a WHERE wid=$1 AND id=$2 AND EXISTS
 (SELECT FROM app.pending_attachment_uploads WHERE wid=$1 AND attachment_id=$2 AND object_key=$3) FOR UPDATE")
 .bind(w).bind(id).bind(key).bind(digest).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if saved == 1 {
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
        } else {
            sqlx::query("INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
 .bind(w).bind(key).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        }
        sqlx::query("DELETE FROM app.pending_attachment_uploads WHERE wid=$1 AND attachment_id=$2 AND object_key=$3")
 .bind(w).bind(id).bind(key).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn deleted_object(&mut self, key: &str) -> Result<()> {
        let w = self.context().wid();
        sqlx::query("DELETE FROM app.pending_attachment_deletions WHERE wid=$1 AND object_key=$2")
            .bind(w)
            .bind(key)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    /// An imported pending upload may predate the outbox. Drop stale rows
    /// only after transferring unreferenced objects to the deletion queue.
    pub async fn recover_object_intents(&mut self, at: i64) -> Result<()> {
        let w = self.context().wid();
        sqlx::query("WITH stale AS (
 DELETE FROM app.pending_attachment_uploads AS p WHERE p.wid=$1 AND
 (NOT EXISTS(SELECT FROM app.chat_attachments a WHERE a.wid=p.wid AND a.id=p.attachment_id)
 OR EXISTS(SELECT FROM app.attachment_objects o WHERE o.wid=p.wid AND o.attachment_id=p.attachment_id))
 RETURNING object_key)
 INSERT INTO app.pending_attachment_deletions(wid,object_key,created_at)
 SELECT $1,object_key,$2 FROM stale s WHERE NOT EXISTS
 (SELECT FROM app.attachment_objects o WHERE o.wid=$1 AND o.object_key=s.object_key)
 ON CONFLICT DO NOTHING").bind(w).bind(at).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn queue_deletions(&mut self, at: i64) -> Result<()> {
        let w = self.context().wid();
        let keys:Vec<String>=sqlx::query_scalar("SELECT object_key FROM app.pending_attachment_deletions WHERE wid=$1 AND next_retry_at<=$2 ORDER BY next_retry_at,created_at LIMIT 64")
 .bind(w).bind(at).fetch_all(self.connection()).await.map_err(db_error)?;
        for key in keys {
            if matches!(
                self.effect_state(&object_effect(PUT, &key)?).await?,
                Some(EffectState::Sending | EffectState::Claimed | EffectState::Unknown)
            ) {
                continue;
            }
            self.enqueue_object(DELETE, &key, at).await?;
        }
        Ok(())
    }
    pub async fn sweep_attachments(&mut self, at: i64, migrate: bool) -> Result<Vec<Record>> {
        let w = self.context().wid();
        sqlx::query("DELETE FROM app.archive_upload WHERE wid=$1 AND NOT complete AND updated<$2")
            .bind(w)
            .bind(at - 3600000)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let rows=sqlx::query("SELECT a.* FROM app.chat_attachments a JOIN app.bots b ON b.wid=a.wid AND b.id=a.bot_id AND b.status<>'deleted'
 LEFT JOIN app.attachment_objects o ON o.wid=a.wid AND o.attachment_id=a.id
 WHERE a.wid=$1 AND ((a.message_id IS NULL AND a.created_at<$2) OR ($3 AND o.attachment_id IS NULL AND
 (a.message_id IS NOT NULL OR EXISTS(SELECT FROM app.pending_attachment_uploads u WHERE u.wid=a.wid AND u.attachment_id=a.id))))
 ORDER BY a.sweep_at,a.created_at LIMIT 20 FOR UPDATE OF a SKIP LOCKED")
 .bind(w).bind(at-86400000).bind(migrate).fetch_all(self.connection()).await.map_err(db_error)?.into_iter().map(record).collect::<Result<Vec<_>>>()?;
        let ids: Vec<_> = rows.iter().map(|row| row.file.id.as_str()).collect();
        if !ids.is_empty() {
            sqlx::query("UPDATE app.chat_attachments SET sweep_at=$3 WHERE wid=$1 AND id=ANY($2)")
                .bind(w)
                .bind(ids)
                .bind(at)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        }
        Ok(rows)
    }
}

impl PgWrite {
    pub async fn attachment_expired(&mut self, id: &str, at: i64) -> Result<bool> {
        let w = self.context().wid();
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.chat_attachments WHERE wid=$1 AND id=$2 AND message_id IS NULL AND created_at<$3)").bind(w).bind(id).bind(at-86400000).fetch_one(self.connection()).await.map_err(db_error)
    }
    /// claim_due is kind-wide. HTTP upload acknowledgements must never process
    /// an unrelated object's pending intent on the user's request.
    pub async fn claim_object(
        &mut self,
        key: &EffectKey,
    ) -> Result<Option<crate::postgres::Attempt>> {
        let w = self.context().wid();
        let epoch = self.fence().epoch() as i64;
        let r=sqlx::query_as::<_,(uuid::Uuid,String)>("UPDATE app.outbox SET state='claimed',attempt_id=gen_random_uuid(),claim_epoch=$3,claim_until=clock_timestamp()+interval '15 seconds'
 WHERE wid=$1 AND effect_key=$2 AND state='ready' AND kind='attachment.put' AND due_at<=clock_timestamp() RETURNING attempt_id,payload_ref")
 .bind(w).bind(key.as_str()).bind(epoch).fetch_optional(self.connection()).await.map_err(db_error)?;
        Ok(r.map(|(attempt_id, payload_ref)| crate::postgres::Attempt {
            key: key.clone(),
            attempt_id,
            payload_ref,
            kind: PUT.into(),
        }))
    }
}

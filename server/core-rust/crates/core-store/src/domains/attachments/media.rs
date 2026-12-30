//! Group files and CLI images retain their own ACLs and public IDs. Their
//! encrypted payloads use the same PUT, verification and deletion log as chat.
use super::*;
use core_domain::{CoreError, legacy_digest::hash};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectOwner {
    Chat,
    Group,
    Cli,
}

impl ObjectOwner {
    /// Archive upload IDs are client chosen UUIDs. Keep each additional
    /// namespace distinct even when an imported ID occurs in several tables.
    pub fn object_id(self, id: &str) -> String {
        match self {
            Self::Chat => id.to_owned(),
            Self::Group => hash(&format!("group-file:{id}")),
            Self::Cli => hash(&format!("cli-image:{id}")),
        }
    }
}

const GROUP_LOCAL: &str = "FROM app.group_files
 WHERE wid=app.current_wid() AND upload_key IS NULL AND object_key IS NULL
   AND archive_error IS NULL AND ciphertext<>''";
const CLI_LOCAL: &str = "FROM app.cli_agent_images i
 WHERE i.wid=app.current_wid() AND i.upload_key IS NULL AND i.object_key IS NULL
   AND i.archive_error IS NULL AND i.ciphertext<>'' AND i.ciphertext NOT LIKE 'oss-gcm-v1:%'
   AND NOT EXISTS (SELECT FROM app.cli_bridge_images b WHERE (b.wid,b.id)=(i.wid,i.id))";

impl<M: Send> PgTx<M> {
    pub async fn upload_target(&mut self, key: &str) -> Result<Option<(ObjectOwner, String)>> {
        let rows: Vec<(i32,String)> = sqlx::query_as(
            "SELECT 0,attachment_id FROM app.pending_attachment_uploads WHERE wid=app.current_wid() AND object_key=$1
             UNION ALL SELECT 1,id FROM app.group_files WHERE wid=app.current_wid() AND upload_key=$1
             UNION ALL SELECT 2,id FROM app.cli_agent_images WHERE wid=app.current_wid() AND upload_key=$1 LIMIT 2"
        ).bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        if rows.len() > 1 {
            return Err(CoreError::Conflict);
        }
        Ok(rows.into_iter().next().map(|(kind, id)| {
            (
                match kind {
                    0 => ObjectOwner::Chat,
                    1 => ObjectOwner::Group,
                    _ => ObjectOwner::Cli,
                },
                id,
            )
        }))
    }

    /// Ordinary chat files, CLI images and group uploads all store one
    /// encrypted base64 envelope. Only chat archives can consist of parts.
    pub async fn media_payload(
        &mut self,
        owner: ObjectOwner,
        id: &str,
        key: &str,
    ) -> Result<Option<(String, i64)>> {
        let sql = match owner {
            ObjectOwner::Group => {
                "SELECT ciphertext,size FROM app.group_files WHERE wid=app.current_wid() AND id=$1 AND upload_key=$2"
            }
            ObjectOwner::Cli => {
                "SELECT ciphertext,size FROM app.cli_agent_images WHERE wid=app.current_wid() AND id=$1 AND upload_key=$2"
            }
            ObjectOwner::Chat => {
                "SELECT b.ciphertext,a.size FROM app.attachment_bytes b
                JOIN app.chat_attachments a USING(wid,id)
                JOIN app.pending_attachment_uploads p ON (p.wid,p.attachment_id)=(a.wid,a.id)
                WHERE b.wid=app.current_wid() AND b.id=$1 AND p.object_key=$2"
            }
        };
        let row = sqlx::query_as(sql)
            .bind(id)
            .bind(key)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        if row.is_none() && owner != ObjectOwner::Chat {
            return Err(CoreError::Conflict);
        }
        Ok(row)
    }

    pub async fn attachment_archive_revision(&mut self, id: &str) -> Result<Option<i64>> {
        sqlx::query_scalar(
            "SELECT archive_revision FROM app.chat_attachments WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn media_due(&mut self, at: i64, migrate: bool) -> Result<bool> {
        let sql = format!(
            "SELECT EXISTS(SELECT FROM app.group_files WHERE wid=app.current_wid()
            AND message_id IS NULL AND created_at<$1)
            OR ($2 AND (EXISTS(SELECT {GROUP_LOCAL}) OR EXISTS(SELECT {CLI_LOCAL})))"
        );
        sqlx::query_scalar(&sql)
            .bind(at - 86400000)
            .bind(migrate)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
}

pub struct MediaSweep {
    wid: uuid::Uuid,
    cut: uuid::Uuid,
    at: i64,
    expired: Vec<(String, String)>,
    uploads: Vec<MediaBatch>,
}

struct MediaBatch {
    owner: ObjectOwner,
    ids: Vec<String>,
    stamps: Vec<String>,
    keys: Vec<String>,
}

impl MediaSweep {
    pub fn is_empty(&self) -> bool {
        self.expired.is_empty() && self.uploads.is_empty()
    }
}

impl crate::postgres::PgRead {
    pub async fn plan_media_sweep(
        &mut self,
        at: i64,
        object_key: Option<&(dyn Fn(&str) -> Result<String> + Sync)>,
    ) -> Result<MediaSweep> {
        let expired = sqlx::query_as(
            "SELECT id,xmin::text FROM app.group_files WHERE wid=app.current_wid()
            AND message_id IS NULL AND created_at<$1 ORDER BY created_at,id LIMIT 32",
        )
        .bind(at - 86400000)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut page = MediaSweep {
            wid: self.context().wid(),
            cut: self.cut_id(),
            at,
            expired,
            uploads: vec![],
        };
        let Some(object_key) = object_key else {
            return Ok(page);
        };
        for (kind, source) in [
            (ObjectOwner::Group, GROUP_LOCAL),
            (ObjectOwner::Cli, CLI_LOCAL),
        ] {
            let sql = format!("SELECT id,xmin::text {source} ORDER BY created_at,id LIMIT 8");
            let rows: Vec<(String, String)> = sqlx::query_as(&sql)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
            if !rows.is_empty() {
                let (ids, stamps): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
                let keys = ids
                    .iter()
                    .map(|id| object_key(&kind.object_id(id)))
                    .collect::<Result<Vec<_>>>()?;
                page.uploads.push(MediaBatch {
                    owner: kind,
                    ids,
                    stamps,
                    keys,
                });
            }
        }
        Ok(page)
    }
}

impl PgWrite {
    pub async fn sweep_media(&mut self, page: MediaSweep) -> Result<bool> {
        if page.wid != self.context().wid() || page.cut != self.cut_id() {
            return Err(CoreError::Forbidden);
        }
        let at = page.at;
        let mut more = page.expired.len() == 32;
        if !page.expired.is_empty() {
            let (ids, stamps): (Vec<_>, Vec<_>) = page.expired.into_iter().unzip();
            let expired = sqlx::query(
                "DELETE FROM app.group_files f
              USING unnest($1::text[],$2::text[]) c(id,stamp)
              WHERE f.wid=app.current_wid() AND f.id=c.id AND f.xmin::text=c.stamp
              AND f.message_id IS NULL AND f.created_at<$3",
            )
            .bind(ids)
            .bind(stamps)
            .bind(at - 86400000)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
            if expired > 0 {
                self.notify_on_commit("attachments.objects");
                // A deleted orphan may also have occupied a local upload slot.
                more |= page
                    .uploads
                    .iter()
                    .any(|batch| batch.owner == ObjectOwner::Group && batch.ids.len() == 8);
            }
        }
        for MediaBatch {
            owner,
            ids,
            stamps,
            keys,
        } in page.uploads
        {
            if self.batch_full() {
                return Ok(true);
            }
            let (table, local) = match owner {
                ObjectOwner::Group => (
                    "app.group_files",
                    "f.object_key IS NULL AND f.archive_error IS NULL",
                ),
                ObjectOwner::Cli => (
                    "app.cli_agent_images",
                    "f.object_key IS NULL AND f.archive_error IS NULL AND f.ciphertext NOT LIKE 'oss-gcm-v1:%'
                     AND NOT EXISTS (SELECT FROM app.cli_bridge_images b WHERE (b.wid,b.id)=(f.wid,f.id))",
                ),
                ObjectOwner::Chat => return Err(CoreError::Internal),
            };
            // A competing sweep can publish only the rows it actually changed.
            // Do not send a PUT for an imported deletion already under way.
            let sql = format!(
                "UPDATE {table} f SET upload_key=c.key
                 FROM unnest($1::text[],$2::text[],$3::text[]) c(id,key,stamp)
                 WHERE f.wid=app.current_wid() AND f.id=c.id AND f.xmin::text=c.stamp AND f.upload_key IS NULL
                   AND f.ciphertext<>'' AND {local}
                   AND NOT EXISTS(SELECT FROM app.pending_attachment_deletions d WHERE d.wid=f.wid AND d.object_key=c.key)
                   AND NOT EXISTS(SELECT FROM app.bot_object_reservations b WHERE b.wid=f.wid AND b.object_key=c.key)
                   AND NOT EXISTS(SELECT FROM app.outbox o WHERE o.wid=f.wid AND o.kind='attachment.delete'
                       AND o.payload_ref=c.key AND o.state IN ('ready','claimed','sending','unknown'))
                 RETURNING f.upload_key"
            );
            let staged: Vec<String> = sqlx::query_scalar(&sql)
                .bind(ids)
                .bind(keys)
                .bind(stamps)
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
            more |= staged.len() == 8;
            for key in staged {
                self.enqueue_object(PUT, &key, at).await?;
            }
        }
        Ok(more)
    }

    pub(super) async fn publish_upload(&mut self, id: &str, key: &str, digest: &str) -> Result<()> {
        let Some((owner, current)) = self.upload_target(key).await? else {
            // Withdrawal queued deletion while PUT was in flight.
            return Ok(());
        };
        if current != id {
            return Err(CoreError::Conflict);
        }
        let sql = match owner {
            ObjectOwner::Chat => return self.confirm_object(id,key,digest).await,
            ObjectOwner::Group => "UPDATE app.group_files SET object_key=upload_key,ciphertext_hash=$3,ciphertext='',upload_key=NULL,archive_error=NULL
                WHERE wid=app.current_wid() AND id=$1 AND upload_key=$2",
            ObjectOwner::Cli => "UPDATE app.cli_agent_images SET object_key=upload_key,ciphertext_hash=$3,ciphertext='',upload_key=NULL,archive_error=NULL
                WHERE wid=app.current_wid() AND id=$1 AND upload_key=$2",
        };
        sqlx::query(sql)
            .bind(id)
            .bind(key)
            .bind(digest)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }

    /// Release an unsent staged intent whose key cannot be uploaded (invalid or
    /// mismatched key) without touching the original local bytes.
    pub(super) async fn clear_upload_intent(&mut self, key: &str) -> Result<()> {
        for table in ["app.group_files", "app.cli_agent_images"] {
            let sql = format!(
                "UPDATE {table} SET upload_key=NULL WHERE wid=app.current_wid() AND upload_key=$1"
            );
            sqlx::query(&sql)
                .bind(key)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        }
        sqlx::query(
            "DELETE FROM app.pending_attachment_uploads
             WHERE wid=app.current_wid() AND object_key=$1",
        )
        .bind(key)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "UPDATE app.attachment_withdrawals SET settled_at=$2
             WHERE wid=app.current_wid() AND object_key=$1 AND settled_at IS NULL
               AND NOT EXISTS(SELECT FROM app.pending_attachment_deletions
                              WHERE wid=app.current_wid() AND object_key=$1)",
        )
        .bind(key)
        .bind(now_ms())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    /// Stop retrying deterministically corrupt local media while preserving the
    /// original row and bytes for inspection and later repair.
    pub(super) async fn quarantine_upload(
        &mut self,
        owner: ObjectOwner,
        id: &str,
        key: &str,
        revision: i64,
        reason: &str,
    ) -> Result<()> {
        match owner {
            ObjectOwner::Group => {
                sqlx::query(
                    "UPDATE app.group_files SET upload_key=NULL,archive_error=$3
                     WHERE wid=app.current_wid() AND id=$1 AND upload_key=$2",
                )
                .bind(id)
                .bind(key)
                .bind(reason)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            }
            ObjectOwner::Cli => {
                sqlx::query(
                    "UPDATE app.cli_agent_images SET upload_key=NULL,archive_error=$3
                     WHERE wid=app.current_wid() AND id=$1 AND upload_key=$2",
                )
                .bind(id)
                .bind(key)
                .bind(reason)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            }
            ObjectOwner::Chat => {
                let removed = sqlx::query(
                    "DELETE FROM app.pending_attachment_uploads
                     WHERE wid=app.current_wid() AND attachment_id=$1 AND object_key=$2",
                )
                .bind(id)
                .bind(key)
                .execute(self.connection())
                .await
                .map_err(db_error)?
                .rows_affected();
                sqlx::query(
                    "UPDATE app.attachment_withdrawals SET settled_at=$2
                     WHERE wid=app.current_wid() AND object_key=$1 AND settled_at IS NULL
                       AND NOT EXISTS(SELECT FROM app.pending_attachment_deletions
                                      WHERE wid=app.current_wid() AND object_key=$1)",
                )
                .bind(key)
                .bind(now_ms())
                .execute(self.connection())
                .await
                .map_err(db_error)?;
                if removed == 1 {
                    sqlx::query(
                        "UPDATE app.chat_attachments SET archive_error=$3
                         WHERE wid=app.current_wid() AND id=$1 AND archive_revision=$2
                           AND NOT EXISTS(SELECT FROM app.attachment_objects
                                          WHERE wid=app.current_wid() AND attachment_id=$1)",
                    )
                    .bind(id)
                    .bind(revision)
                    .bind(reason)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                }
            }
        }
        Ok(())
    }

    pub async fn quarantine_attachment_key(&mut self, id: &str, reason: &str) -> Result<()> {
        sqlx::query(
            "UPDATE app.chat_attachments SET archive_error=$2
             WHERE wid=app.current_wid() AND id=$1 AND archive_error IS NULL
               AND NOT EXISTS(SELECT FROM app.attachment_objects
                              WHERE wid=app.current_wid() AND attachment_id=$1)",
        )
        .bind(id)
        .bind(reason)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    /// Recovery channel after repairing local data, workspace keys or storage
    /// configuration. Clears quarantine markers and wakes the archive sweeper.
    pub async fn resume_failed_media(
        &mut self,
        owner: Option<ObjectOwner>,
        id: Option<&str>,
    ) -> Result<u64> {
        let mut resumed = 0u64;
        if matches!(owner, None | Some(ObjectOwner::Chat)) {
            resumed += sqlx::query(
                "UPDATE app.chat_attachments SET archive_error=NULL
                 WHERE wid=app.current_wid() AND archive_error IS NOT NULL
                   AND ($1::text IS NULL OR id=$1)",
            )
            .bind(id)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        }
        if matches!(owner, None | Some(ObjectOwner::Group)) {
            resumed += sqlx::query(
                "UPDATE app.group_files SET archive_error=NULL
                 WHERE wid=app.current_wid() AND archive_error IS NOT NULL
                   AND upload_key IS NULL AND object_key IS NULL
                   AND ($1::text IS NULL OR id=$1)",
            )
            .bind(id)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        }
        if matches!(owner, None | Some(ObjectOwner::Cli)) {
            resumed += sqlx::query(
                "UPDATE app.cli_agent_images SET archive_error=NULL
                 WHERE wid=app.current_wid() AND archive_error IS NOT NULL
                   AND upload_key IS NULL AND object_key IS NULL
                   AND ($1::text IS NULL OR id=$1)",
            )
            .bind(id)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        }
        if resumed > 0 {
            self.notify_on_commit("attachments.archive");
        }
        Ok(resumed)
    }
}

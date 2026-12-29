mod lifecycle;
pub use lifecycle::*;
mod objects;
mod results;
use crate::{
    ReadTx,
    postgres::{PgTx, PgWrite, db_error},
};
use core_domain::{
    Result,
    domains::{
        attachments::*,
        sync_push::{error, now_ms},
    },
    legacy_crypto::WorkspaceCipher,
};
use core_wire::domains::attachments::{Annotation, ArchiveResult, File};
pub use objects::*;
pub use results::{Applied, ObjectProbe, ObjectResult};
use sqlx::{Row, postgres::PgRow};

fn record(r: PgRow) -> Result<Record> {
    Ok(Record {
        file: File {
            id: r.try_get("id").map_err(db_error)?,
            bot_id: r.try_get("bot_id").map_err(db_error)?,
            name: r.try_get("name").map_err(db_error)?,
            mime: r.try_get("mime").map_err(db_error)?,
            size: r.try_get("size").map_err(db_error)?,
        },
        session: r.try_get("session_id").map_err(db_error)?,
        message: r.try_get("message_id").map_err(db_error)?,
    })
}
pub enum Blob {
    Local(Vec<String>),
    Remote { key: String, digest: String },
}
impl<M: Send> PgTx<M> {
    pub async fn check_selected_bot(&mut self, id: &str) -> Result<()> {
        let w = self.context().wid();
        if sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM app.bots WHERE wid=$1 AND id=$2 AND status='deleted')",
        )
        .bind(w)
        .bind(id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?
        {
            return Err(error(404, "助手不存在"));
        }
        Ok(())
    }
    pub async fn attachment_bot(&mut self, id: &str, active: bool) -> Result<bool> {
        let w = self.context().wid();
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.bots WHERE wid=$1 AND id=$2 AND status<>'deleted' AND (NOT $3 OR status='active'))")
 .bind(w).bind(id).bind(active).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn attachment_bot_is_external(&mut self, id: &str) -> Result<bool> {
        let w = self.context().wid();
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.external_bots WHERE wid=$1 AND bot_id=$2)",
        )
        .bind(w)
        .bind(id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn attachment_message_forgotten(&mut self, message_id: &str) -> Result<bool> {
        let w = self.context().wid();
        sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM app.message m
                JOIN app.memory_forgotten_tasks f ON f.wid=m.wid AND f.task_id=m.task_id
                WHERE m.wid=$1 AND m.id=$2 AND NOT f.ordinary_deletion
            )",
        )
        .bind(w)
        .bind(message_id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn attachment_task_active(&mut self, task: &str, bot: &str) -> Result<bool> {
        let w = self.context().wid();
        sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM app.tasks t
                JOIN app.bots b ON (b.wid,b.id)=(t.wid,t.bot_id)
                WHERE t.wid=$1 AND t.id=$2 AND t.bot_id=$3
                  AND t.workspace_id='personal' AND t.owner_user_id='local-owner'
                  AND t.ended_at IS NULL AND b.status='active'
                  AND NOT EXISTS(SELECT FROM app.external_bots e WHERE e.wid=b.wid AND e.bot_id=b.id)
                  AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id)
                  AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE (h.kind='tasks' AND h.id=t.id) OR (h.kind='bots' AND h.id=b.id))
            )",
        )
        .bind(w)
        .bind(task)
        .bind(bot)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn attachment(&mut self, id: &str) -> Result<Option<Record>> {
        let w = self.context().wid();
        sqlx::query(
            "SELECT c.id,c.name,c.mime,c.size,coalesce(c.bot_id,r.subject_id) AS bot_id,
                coalesce(c.session_id,'') AS session_id,c.message_id FROM app.chat_attachments c
                LEFT JOIN app.attachment_retained r ON r.wid=c.wid AND r.attachment_id=c.id AND c.bot_id IS NULL
                WHERE c.wid=$1 AND c.id=$2 AND (c.bot_id IS NOT NULL OR r.subject_id IS NOT NULL)",
        )
        .bind(w)
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .map(record)
        .transpose()
    }
    /// D07 forwarding and D22 receive only metadata for visible messages.
    /// Bound the input page upstream and preserve SQLite row order across it.
    pub async fn message_attachments(
        &mut self,
        bot: &str,
        messages: &[String],
        linked_only: bool,
    ) -> Result<Vec<Record>> {
        let w = self.context().wid();
        sqlx::query("SELECT a.* FROM app.chat_attachments a JOIN app.chat_visible m ON m.id=a.message_id AND m.bot_id=a.bot_id
            WHERE a.wid=$1 AND a.bot_id=$2 AND a.message_id=ANY($3)
            AND (NOT $4 OR strpos(m.content,'/api/attachments/'||a.id)>0)
            AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=a.wid AND f.task_id=m.task_id)
            ORDER BY a.legacy_seq")
            .bind(w).bind(bot).bind(messages).bind(linked_only).fetch_all(self.connection()).await.map_err(db_error)?.into_iter().map(record).collect()
    }
    async fn bot_cli_media_task(&mut self, task: &str, bot: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.tasks t
            JOIN app.bots b ON (b.wid,b.id,b.owner_user_id,b.workspace_id)=(t.wid,t.bot_id,t.owner_user_id,t.workspace_id)
            JOIN app.users u ON (u.wid,u.id)=(t.wid,t.owner_user_id)
            JOIN app.memberships h ON (h.wid,h.workspace_id,h.user_id)=(t.wid,t.workspace_id,t.owner_user_id) AND h.status='active'
            JOIN app.conversations v ON (v.wid,v.id,v.bot_id,v.owner_user_id,v.workspace_id)
                =(t.wid,t.conversation_id,b.id,t.owner_user_id,t.workspace_id)
            WHERE t.wid=app.current_wid() AND t.id=$1 AND t.bot_id=$2 AND t.status='running' AND t.ended_at IS NULL
              AND b.status='active' AND v.status='open' AND u.status='active' AND t.owner_user_id='local-owner'
              AND t.workspace_id='personal' AND coalesce(t.authorized_session_id,'')<>''
              AND NOT EXISTS(SELECT FROM app.chat_erase_batch e WHERE e.wid=t.wid AND
                 ((e.kind='task' AND t.id=ANY(e.ids)) OR (e.kind='closed' AND t.conversation_id=ANY(e.ids))))
              AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid,f.task_id)=(t.wid,t.id)))")
          .bind(task).bind(bot).fetch_one(self.connection()).await.map_err(db_error)
    }

    /// A tool-supplied URL is not authority. Only an existing visible chat
    /// link, generated transcript or assigned live todo authorizes the bytes.
    pub async fn bot_cli_file(
        &mut self,
        id: &str,
        bot: &str,
        task: &str,
    ) -> Result<Option<Record>> {
        if id.is_empty()
            || id.len() > 100
            || !id
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'_' | b'-'))
            || !self.bot_cli_media_task(task, bot).await?
        {
            return Ok(None);
        }
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.chat_attachments a
            JOIN app.tasks t ON t.wid=a.wid AND t.bot_id=$2 AND t.id=$3
            WHERE a.wid=app.current_wid() AND a.id=$1 AND t.ended_at IS NULL
              AND t.workspace_id='personal' AND t.owner_user_id='local-owner'
              AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid,f.task_id)=(t.wid,t.id))
              AND (
              (a.bot_id=t.bot_id AND a.session_id=t.authorized_session_id AND (
                EXISTS(SELECT FROM app.chat_visible m WHERE m.id=a.message_id AND m.bot_id=a.bot_id
                  AND (m.conversation_id,m.task_id,m.owner_user_id,m.workspace_id)=(t.conversation_id,t.id,t.owner_user_id,t.workspace_id)
                  AND ((m.role='user' AND m.kind='message' AND m.source_key LIKE 'agent-input:%')
                       OR (m.role='assistant' AND (m.source_key LIKE 'image:%' OR m.source_key LIKE 'attachment:%')))
                  AND NOT EXISTS(SELECT FROM app.chat_transcript_erase x WHERE x.wid=a.wid AND x.message_id=m.id)
                  AND m.content ~ ('/api/attachments/'||a.id||'([^A-Za-z0-9_-]|$)') AND NOT EXISTS(
                    SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=a.wid AND f.task_id=m.task_id))
                OR (a.message_id IS NULL AND EXISTS(SELECT FROM app.chat_visible_transcript r
                  WHERE (r.wid,r.task_id,r.conversation_id)=(t.wid,t.id,t.conversation_id) AND r.role='assistant'
                    AND (r.source_key LIKE 'image:%' OR r.source_key LIKE 'attachment:%')
                    AND r.content ~ ('/api/attachments/'||a.id||'([^A-Za-z0-9_-]|$)')))))
              OR EXISTS(SELECT FROM app.todo_attachments l JOIN app.todos d ON (d.wid,d.id)=(l.wid,l.todo_id)
                JOIN app.agent_jobs j ON (j.wid,j.todo_id)=(d.wid,d.id)
                WHERE (l.wid,l.attachment_id)=(a.wid,a.id) AND d.deleted_at IS NULL
                AND (j.bot_id,j.conversation_id)=(t.bot_id,t.conversation_id)
                AND (d.workspace_id,d.owner_user_id)=(t.workspace_id,t.owner_user_id)
                AND (d.bot_id=t.bot_id OR (d.bot_id IS NULL AND a.bot_id=t.bot_id)))))")
            .bind(id).bind(bot).bind(task).fetch_one(self.connection()).await.map_err(db_error)?;
        if valid {
            self.attachment(id).await
        } else {
            Ok(None)
        }
    }

    /// An explicit attachment may also refer to an earlier owner turn.
    /// Automatic context selection must use bot_cli_file (current task only).
    pub async fn bot_cli_requested_file(
        &mut self,
        id: &str,
        bot: &str,
        task: &str,
        explicit: bool,
    ) -> Result<Option<Record>> {
        let current = self.bot_cli_file(id, bot, task).await?;
        if current.is_some()
            || !explicit
            || id.is_empty()
            || id.len() > 100
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || !self.bot_cli_media_task(task, bot).await?
        {
            return Ok(current);
        }
        use core_domain::domains::runtime::{catalog::Origin, source::Source};
        let private = |c: &crate::domains::runtime::bridge::Caller| {
            !c.public
                && !c.external
                && c.channel.is_none()
                && c.role == Origin::Owner
                && matches!(c.source, Source::OwnerChat | Source::PrivateTopic)
        };
        let audience = self.tool_caller(task).await?;
        if !private(&audience) {
            return Ok(None);
        }
        let prior:Vec<String>=sqlx::query_scalar(
            "SELECT DISTINCT src.id FROM app.chat_attachments a
            JOIN app.tasks t ON (t.wid,t.bot_id,t.id)=(a.wid,a.bot_id,$3)
            JOIN app.tasks src ON (src.wid,src.bot_id,src.conversation_id,src.owner_user_id,src.workspace_id,src.authorized_session_id)
                 =(t.wid,t.bot_id,t.conversation_id,t.owner_user_id,t.workspace_id,t.authorized_session_id)
            JOIN app.user_sessions u ON (u.wid,u.id,u.workspace_id,u.user_id)=(t.wid,t.authorized_session_id,t.workspace_id,t.owner_user_id)
            WHERE a.wid=app.current_wid() AND a.id=$1 AND a.bot_id=$2 AND a.session_id=u.id
              AND u.protocol='native-v1' AND u.revoked_at IS NULL AND u.expires_at>$4
              AND src.ended_at IS NOT NULL AND src.id<>t.id AND src.created_at<=t.created_at
              AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=src.id)
              AND NOT EXISTS(SELECT FROM app.chat_erase_batch e WHERE e.wid=t.wid AND e.kind='task' AND src.id=ANY(e.ids))
              AND NOT EXISTS(SELECT FROM app.group_conversations g WHERE (g.wid,g.conversation_id)=(t.wid,t.conversation_id))
              AND (EXISTS(SELECT FROM app.chat_visible m WHERE m.id=a.message_id
                    AND (m.bot_id,m.conversation_id,m.task_id,m.workspace_id,m.owner_user_id)
                      =(src.bot_id,src.conversation_id,src.id,src.workspace_id,src.owner_user_id)
                    AND m.sender_bot_id IS NULL AND m.kind='message' AND m.content NOT IN ('[已替换]','[已遗忘]')
                    AND ((m.role='user' AND starts_with(m.source_key,'agent-input:'||a.bot_id||':'))
                      OR (m.role='assistant' AND (m.source_key LIKE 'image:%' OR m.source_key LIKE 'attachment:%')))
                    AND m.content ~ ('/api/attachments/'||a.id||'([^A-Za-z0-9_-]|$)')
                    AND NOT EXISTS(SELECT FROM app.chat_transcript_erase x WHERE x.wid=a.wid AND x.message_id=m.id))
                OR (a.message_id IS NULL AND EXISTS(SELECT FROM app.chat_visible_transcript r
                    WHERE (r.wid,r.task_id,r.conversation_id)=(src.wid,src.id,src.conversation_id) AND r.role='assistant'
                    AND (r.source_key LIKE 'image:%' OR r.source_key LIKE 'attachment:%')
                    AND r.content ~ ('/api/attachments/'||a.id||'([^A-Za-z0-9_-]|$)'))))
            LIMIT 2")
            .bind(id).bind(bot).bind(task).bind(now_ms()).fetch_all(self.connection()).await.map_err(db_error)?;
        let [old] = prior.as_slice() else {
            return Ok(None);
        };
        let source = self.tool_caller(old).await?;
        if !private(&source) || audience.source != source.source || audience.topic != source.topic {
            return Ok(None);
        }
        self.attachment(id).await
    }

    /// A private path is not a grant. A native image must still belong to
    /// this session and a user input or a dispatch for this assistant task.
    pub async fn bot_cli_image(
        &mut self,
        id: &str,
        key: &str,
        bot: &str,
        task: &str,
    ) -> Result<bool> {
        if !self.bot_cli_media_task(task, bot).await? {
            return Ok(false);
        }
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_agent_images i
            JOIN app.cli_agent_sessions s ON (s.wid,s.device_id)=(i.wid,i.device_id)
            JOIN app.tasks t ON t.wid=i.wid AND t.id=$4 AND t.bot_id=$3
            WHERE i.wid=app.current_wid() AND i.id=$1 AND i.published=1 AND s.key=$2 AND s.hidden=0
              AND t.ended_at IS NULL AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid,f.task_id)=(t.wid,t.id))
              AND ((EXISTS(SELECT FROM app.cli_history_images h WHERE (h.wid,h.file_id,h.session_key)=(i.wid,i.id,s.key))
                AND EXISTS(SELECT FROM app.chat_visible m WHERE (m.bot_id,m.task_id,m.conversation_id)=(t.bot_id,t.id,t.conversation_id)
                  AND m.role='user' AND strpos(m.content,'/api/cli-agents/images/'||i.id)>0))
                OR EXISTS(SELECT FROM app.bot_cli_dispatches d,
                  LATERAL jsonb_array_elements(d.shots_json::jsonb) shot
                  WHERE (d.wid,d.session_key,d.bot_id,d.conversation_id,d.delivery_task_id)=(t.wid,s.key,t.bot_id,t.conversation_id,t.id)
                    AND d.group_id IS NULL AND i.id IN (shot->'before'->>'id',shot->'after'->>'id'))))")
          .bind(id).bind(key).bind(bot).bind(task).fetch_one(self.connection()).await.map_err(db_error)
    }

    pub async fn bot_cli_context_ids(&mut self, task: &str, bot: &str) -> Result<Vec<String>> {
        if !self.bot_cli_media_task(task, bot).await? {
            return Ok(Vec::new());
        }
        sqlx::query_scalar("WITH current_task AS (
            SELECT t.* FROM app.tasks t WHERE t.wid=app.current_wid() AND t.id=$1 AND t.bot_id=$2
              AND t.ended_at IS NULL AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid,f.task_id)=(t.wid,t.id))
            ), refs AS (
              SELECT 1 p,a.attachment_id id,a.sort_order n,a.created_at seq FROM current_task t
                JOIN app.agent_jobs j USING(wid,conversation_id,bot_id)
                JOIN app.todos d ON (d.wid,d.id)=(j.wid,j.todo_id) AND d.deleted_at IS NULL
                JOIN app.todo_attachments a ON (a.wid,a.todo_id)=(d.wid,d.id)
              UNION ALL SELECT 2,r[1],m.seq,ord FROM current_task t JOIN app.chat_visible m
                ON (m.task_id,m.bot_id,m.conversation_id)=(t.id,t.bot_id,t.conversation_id),
                LATERAL regexp_matches(m.content,'/api/attachments/([A-Za-z0-9_-]{1,100})','g') WITH ORDINALITY AS hits(r,ord)
                WHERE m.role='user' AND m.kind='message' AND m.source_key LIKE 'agent-input:%'
                   AND NOT EXISTS(SELECT FROM app.chat_transcript_erase x WHERE x.wid=t.wid AND x.message_id=m.id)
              UNION ALL SELECT 3,r[1],m.legacy_seq,ord FROM current_task t JOIN app.chat_visible_transcript m
                ON (m.wid,m.task_id,m.conversation_id)=(t.wid,t.id,t.conversation_id),
                LATERAL regexp_matches(m.content,'/api/attachments/([A-Za-z0-9_-]{1,100})','g') WITH ORDINALITY AS hits(r,ord)
                WHERE m.role='user' AND (m.source_key LIKE 'input:%' OR m.source_key LIKE 'message:%' OR m.source_key LIKE 'agent-input:%'))
            SELECT id FROM refs WHERE p=(SELECT min(p) FROM refs) ORDER BY n,seq")
            .bind(task).bind(bot).fetch_all(self.connection()).await.map_err(db_error)
    }

    pub async fn attachment_blob(&mut self, id: &str) -> Result<Blob> {
        let w = self.context().wid();
        if let Some((key,digest))=sqlx::query_as::<_,(String,String)>("SELECT object_key,ciphertext_hash FROM app.attachment_objects WHERE wid=$1 AND attachment_id=$2")
 .bind(w).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?{return Ok(Blob::Remote{key,digest})}
        let pieces=sqlx::query_scalar::<_,String>("SELECT ciphertext FROM (
 SELECT -1 AS part,ciphertext FROM app.attachment_bytes WHERE wid=$1 AND id=$2 UNION ALL
 SELECT part,ciphertext FROM app.archive_part p JOIN app.archive_upload a USING(wid,id) WHERE p.wid=$1 AND p.id=$2 AND a.complete
 ) b ORDER BY part").bind(w).bind(id).fetch_all(self.connection()).await.map_err(db_error)?;
        if pieces.is_empty() {
            return Err(bad("附件存储不可用"));
        }
        Ok(Blob::Local(pieces))
    }
    pub async fn annotations(
        &mut self,
        bot: &str,
        revision: &str,
        prefix: Option<&str>,
        key: &WorkspaceCipher,
    ) -> Result<Vec<Annotation>> {
        let w = self.context().wid();
        sqlx::query_as::<_,(String,i64,i64,String)>("SELECT id,\"start\",\"end\",ciphertext FROM app.file_annotations WHERE wid=$1 AND bot_id=$2 AND revision IN ($3,$4) ORDER BY legacy_seq")
 .bind(w).bind(bot).bind(revision).bind(prefix.unwrap_or(revision)).fetch_all(self.connection()).await.map_err(db_error)?
 .into_iter().map(|(id,start,end,c)|Ok(Annotation{id,start,end,body:key.decrypt(&c)?.to_string()})).collect()
    }
    pub async fn attachment_revision(&mut self, bot: &str) -> Result<i64> {
        let wid = self.context().wid();
        Ok(sqlx::query_scalar(
            "SELECT revision FROM app.attachment_revision WHERE wid=$1 AND bot_id=$2",
        )
        .bind(wid)
        .bind(bot)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .unwrap_or(0))
    }
}
impl PgWrite {
    pub async fn cancel_archive(&mut self, id: &str, bot: &str, session: &str) -> Result<()> {
        self.lock_workflow().await?;
        let w = self.context().wid();
        sqlx::query("DELETE FROM app.archive_upload WHERE wid=$1 AND id=$2 AND bot_id=$3 AND session_id=$4 AND NOT complete").bind(w).bind(id).bind(bot).bind(session).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    async fn quota(&mut self, size: i64, cli: i64) -> Result<()> {
        let w = self.context().wid();
        let used:i64=sqlx::query_scalar("SELECT ((SELECT coalesce(sum(size),0) FROM app.chat_attachments WHERE wid=$1)+(SELECT coalesce(sum(size),0) FROM app.archive_upload WHERE wid=$1 AND NOT complete))::bigint")
 .bind(w).fetch_one(self.connection()).await.map_err(db_error)?;
        if cli < 0 || size <= 0 || used.saturating_add(cli).saturating_add(size) > 200 * MB as i64 {
            return Err(bad("附件空间已满"));
        }
        Ok(())
    }
    /// D25 also takes lock_workflow before changing the shared byte quota.
    pub async fn save_attachment(
        &mut self,
        upload: Upload,
        session: &str,
        cli: i64,
        object_key: Option<&str>,
    ) -> Result<ArchiveResult> {
        self.lock_workflow().await?;
        let Upload {
            file,
            ciphertext,
            part,
        } = upload;
        let w = self.context().wid();
        let at = now_ms();
        if !self.attachment_bot(&file.bot_id, true).await? {
            return Err(bad("助手不存在"));
        }
        if let Some(key) = object_key {
            // Check every part, including resumption and the last part,
            // before writing any metadata or releasing a local copy.
            self.guard_attachment_object_reference(key).await?;
        }
        if let Some(part) = part {
            let mismatch = || bad("压缩包上传记录不匹配");
            let conflict = || bad("压缩包分片顺序或内容不匹配");
            if let Some(old) = self.attachment(&file.id).await? {
                if old.file != file || old.session != session {
                    return Err(mismatch());
                }
                return Ok(ArchiveResult::Complete { attachment: file });
            }
            let old=sqlx::query("SELECT *,NULL::text AS message_id FROM app.archive_upload WHERE wid=$1 AND id=$2 FOR UPDATE")
 .bind(w).bind(&file.id).fetch_optional(self.connection()).await.map_err(db_error)?;
            if let Some(old) = old {
                let pinned: Option<String> = old.try_get("object_key").map_err(db_error)?;
                if pinned.as_deref().is_some_and(|key| Some(key) != object_key) {
                    return Err(mismatch());
                }
                let old = record(old)?;
                if old.file != file || old.session != session {
                    return Err(mismatch());
                }
            } else {
                if let Some(key) = object_key
                    && sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.outbox
                         WHERE wid=$1 AND payload_ref=$2 AND kind IN ('attachment.put','attachment.delete'))")
                        .bind(w).bind(key).fetch_one(self.connection()).await.map_err(db_error)?
                {
                    return Err(mismatch());
                }
                if part.index != 0 {
                    return Err(bad("请从头重试上传压缩包"));
                }
                self.quota(file.size, cli).await?;
                sqlx::query("INSERT INTO app.archive_upload(wid,id,bot_id,session_id,name,size,mime,updated,object_key) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
 .bind(w).bind(&file.id).bind(&file.bot_id).bind(session).bind(&file.name).bind(file.size).bind(&file.mime).bind(at).bind(object_key).execute(self.connection()).await.map_err(db_error)?;
            }
            let digests: Vec<String> = sqlx::query_scalar(
                "SELECT digest FROM app.archive_part WHERE wid=$1 AND id=$2 ORDER BY part",
            )
            .bind(w)
            .bind(&file.id)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
            let mut next = digests.len() as i32;
            if part.index > next
                || part.index < next && digests.get(part.index as usize) != Some(&part.digest)
            {
                return Err(conflict());
            }
            if part.index == next {
                sqlx::query("INSERT INTO app.archive_part VALUES($1,$2,$3,$4,$5)")
                    .bind(w)
                    .bind(&file.id)
                    .bind(next)
                    .bind(part.digest)
                    .bind(ciphertext)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                next += 1;
            }
            sqlx::query(
                "UPDATE app.archive_upload SET updated=$3,complete=$4 WHERE wid=$1 AND id=$2",
            )
            .bind(w)
            .bind(&file.id)
            .bind(at)
            .bind(next == part.count)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            if next < part.count {
                return Ok(ArchiveResult::Next { next_part: next });
            }
            self.insert_file(&file, session, at).await?;
        } else {
            self.quota(file.size, cli).await?;
            self.insert_file(&file, session, at).await?;
            sqlx::query("INSERT INTO app.attachment_bytes VALUES($1,$2,$3)")
                .bind(w)
                .bind(&file.id)
                .bind(ciphertext)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
        }
        if let Some(key) = object_key {
            self.stage_object(&file.id, key, at).await?
        }
        Ok(ArchiveResult::Complete { attachment: file })
    }
    async fn insert_file(&mut self, f: &File, session: &str, at: i64) -> Result<()> {
        let w = self.context().wid();
        sqlx::query("INSERT INTO app.chat_attachments(wid,id,bot_id,session_id,name,mime,size,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
 .bind(w).bind(&f.id).bind(&f.bot_id).bind(session).bind(&f.name).bind(&f.mime).bind(f.size).bind(at).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn attachment_links(
        &mut self,
        ids: &[String],
        bot: &str,
        session: &str,
    ) -> Result<String> {
        if ids.len() > 5 || ids.iter().collect::<std::collections::HashSet<_>>().len() != ids.len()
        {
            return Err(bad("最多添加 5 个附件"));
        }
        let mut out = vec![];
        for id in ids {
            let r = self
                .attachment(id)
                .await?
                .filter(|r| r.session == session && r.file.bot_id == bot)
                .ok_or(bad("附件不可用，请重新上传"))?;
            out.push(format!(
                "[{}](/api/attachments/{id})",
                r.file.name.replace(['[', ']', '\\'], "_")
            ));
        }
        Ok(out.join("\n"))
    }
    pub async fn bind_attachments(
        &mut self,
        ids: &[String],
        bot: &str,
        session: &str,
        message: &str,
    ) -> Result<()> {
        let w = self.context().wid();
        self.lock_workflow().await?;
        let keys=sqlx::query_scalar::<_,String>("SELECT object_key FROM app.attachment_objects WHERE wid=$1 AND attachment_id=ANY($2)
            UNION SELECT object_key FROM app.pending_attachment_uploads WHERE wid=$1 AND attachment_id=ANY($2) ORDER BY object_key")
            .bind(w).bind(ids).fetch_all(self.connection()).await.map_err(db_error)?;
        for key in keys {
            self.guard_attachment_object_reference(&key).await?;
        }
        let count=sqlx::query("UPDATE app.chat_attachments SET message_id=$5 WHERE wid=$1 AND id=ANY($2) AND bot_id=$3 AND session_id=$4 AND (message_id IS NULL OR message_id=$5)")
 .bind(w).bind(ids).bind(bot).bind(session).bind(message).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if count != ids.len() as u64 {
            return Err(bad("附件消息未保存"));
        }
        Ok(())
    }
    pub async fn withdraw_attachment(&mut self, id: &str) -> Result<()> {
        let w = self.context().wid();
        sqlx::query("DELETE FROM app.chat_attachments WHERE wid=$1 AND id=$2")
            .bind(w)
            .bind(id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        self.notify_on_commit("attachments.objects");
        Ok(())
    }
    pub async fn change_annotation(
        &mut self,
        bot: &str,
        revision: &str,
        prefix: Option<&str>,
        note: Annotation,
        remove: bool,
        key: &WorkspaceCipher,
    ) -> Result<Vec<Annotation>> {
        self.lock_workflow().await?;
        if !self.attachment_bot(bot, false).await? {
            return Err(error(404, "助手不存在"));
        }
        let w = self.context().wid();
        if remove {
            sqlx::query("DELETE FROM app.file_annotations WHERE wid=$1 AND bot_id=$2 AND revision IN ($3,$4) AND id=$5")
 .bind(w).bind(bot).bind(revision).bind(prefix.unwrap_or(revision)).bind(note.id).execute(self.connection()).await.map_err(db_error)?;
        } else if let Some(old) = self
            .annotations(bot, revision, prefix, key)
            .await?
            .into_iter()
            .find(|n| n.id == note.id)
        {
            if old != note {
                return Err(error(409, "同一条注释已保存，请重新打开文件"));
            }
        } else {
            sqlx::query("INSERT INTO app.file_annotations(wid,bot_id,revision,id,\"start\",\"end\",ciphertext) VALUES($1,$2,$3,$4,$5,$6,$7)")
 .bind(w).bind(bot).bind(revision).bind(note.id).bind(note.start).bind(note.end).bind(key.encrypt(&note.body)?).execute(self.connection()).await.map_err(db_error)?;
        }
        self.annotations(bot, revision, prefix, key).await
    }
}

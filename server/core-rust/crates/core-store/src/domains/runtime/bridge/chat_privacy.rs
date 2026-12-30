use super::*;

impl PgWrite {
    pub(super) async fn activate_archive(
        &mut self,
        ws: &Workspace,
        run: &Run,
        c: &Compact,
        summary: &str,
    ) -> Result<Option<String>> {
        use core_domain::domains::memory::{handover_archive, tokens};
        let through = self.assert_run(run).await?;
        let conv = &run.conversation;
        let bot = &run.bot;
        if val!(self, "SELECT app.chat_group_execution($1)", conv) {
            // Group projections have their own lifetime. They must never
            // turn into a private assistant's long-term archive.
            return Ok(None);
        }
        // Prove both endpoints on this branch and reject outstanding
        // redactions even before D07 scrubs their physical payloads.
        let entries:Vec<(String,i64)>=rows!(self,"WITH RECURSIVE branch AS (
            SELECT e.event_id,e.parent_id,e.seq,e.kind,e.created_ms
            FROM app.session_checkpoint cp JOIN app.session_event e
              ON (e.wid,e.conversation_id,e.event_id)=(cp.wid,cp.conversation_id,cp.branch_head)
            WHERE cp.wid=app.current_wid() AND cp.conversation_id=$1 AND cp.through=$2 AND cp.privacy_epoch=$3
            UNION ALL
            SELECT e.event_id,e.parent_id,e.seq,e.kind,e.created_ms FROM branch b JOIN app.session_event e
              ON e.wid=app.current_wid() AND e.conversation_id=$1 AND e.event_id=b.parent_id AND e.seq<b.seq
            WHERE b.event_id<>$4
          ), removed AS (SELECT jsonb_array_elements_text(payload->'event_ids') id FROM app.session_event
              WHERE wid=app.current_wid() AND conversation_id=$1 AND kind='redaction')
          SELECT event_id,created_ms FROM branch WHERE seq<=(SELECT seq FROM branch WHERE event_id=$5)
            AND kind NOT IN ('branch','redaction','session_start')
            AND NOT EXISTS(SELECT FROM removed WHERE id=branch.event_id)
          ORDER BY seq",conv,through,number(c.privacy_epoch)?,&c.first_entry,&c.last_entry);
        let (Some((first, start)), Some((last, end))) = (entries.first(), entries.last()) else {
            return Err(CoreError::StaleFence);
        };
        if first != &c.first_entry || last != &c.last_entry {
            return Err(CoreError::StaleFence);
        }
        let (started, ended) = if matches!(c.compact_mode, CompactMode::ActivatePrepared) {
            get!(self,"SELECT started_at,ended_at FROM app.conversation_handovers WHERE wid=app.current_wid()
                AND conversation_id=$1 AND bot_id=$2 AND first_entry=$3 AND last_entry=$4",conv,bot,first,last)
                .ok_or(CoreError::StaleFence)?
        } else {
            (
                c.started_at.ok_or(CoreError::Invalid)?,
                c.ended_at.ok_or(CoreError::Invalid)?,
            )
        };
        let started = started.min(entries.iter().map(|(_, t)| *t).min().unwrap_or(*start));
        let ended = ended
            .max(entries.iter().map(|(_, t)| *t).max().unwrap_or(*end))
            .max(started);
        let ids: Vec<_> = entries.into_iter().map(|(id, _)| id).collect();
        let safe = self.vault_redact(&ws.vault, summary).await?;
        let archive = handover_archive(&safe, &ids)?;
        // A model can omit all citations. Authorize exclusions using every
        // surviving branch entry instead. Only completed D07 withdrawals or
        // locally fenced edits have a server-issued token. Never extend the
        // exception to a later withdrawal of the same message.
        let omissions: Value = val!(
            self,
            include_str!("archive_omissions.sql"),
            conv,
            started,
            ended,
            &ids,
            &safe
        );
        if omissions.is_null() {
            return Err(CoreError::StaleFence);
        }
        self.remove_chat_archives(std::slice::from_ref(conv), Some(&c.last_entry))
            .await?;
        let key = id();
        exec!(self,"INSERT INTO app.conversation_episodes(wid,id,bot_id,conversation_id,first_entry,last_entry,
          started_at,ended_at,title,summary,open_items,refs_json,tokens,created_at,brief,detail_json,archive_events,archive_omissions)
          SELECT app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,
            greatest($13,coalesce(max(created_at)+1,0)),$14,$15,$16,$17
          FROM app.conversation_episodes WHERE wid=app.current_wid() AND bot_id=$2",
          &key,bot,conv,&c.first_entry,&c.last_entry,started,ended,&archive.title,&archive.summary,
          json!(archive.open).to_string(),json!(archive.refs).to_string(),tokens(&archive.summary) as i64,
          now(),&archive.brief,archive.detail.to_string(),&ids,omissions);
        if !self.archive_visible(bot, &key).await? {
            return Err(CoreError::StaleFence);
        }
        if c.is_episode_boundary == Some(true) {
            self.consume_opening(run, &c.last_entry, through).await?;
        }
        self.notify_on_commit("memory.due");
        Ok(Some(key))
    }

    pub(super) async fn delete_chat_image(
        &mut self,
        bot: &str,
        message: &str,
        file: &str,
    ) -> Result<Value> {
        use core_domain::domains::conversations::{invalid, without_attachment_reference};
        let owner = self.authorize_inbox(bot).await?;
        let ids = [message.to_owned()];
        // Match the source-before-message order used for forwarding and
        // withdrawal. Recheck visibility and membership in the next query.
        self.advance_forward_sources(bot, &owner, &ids).await?;
        let missing = || invalid("图片不存在或已删除");
        let (body,busy):(String,bool)=get!(self,"SELECT m.content,
          EXISTS(SELECT FROM app.tasks t WHERE t.wid=m.wid AND t.id=m.task_id AND t.ended_at IS NULL)
           OR EXISTS(SELECT FROM app.agent_topic_inputs i WHERE i.wid=m.wid AND i.message_id=m.id AND i.status='pending')
          FROM app.message m JOIN app.chat_attachments a ON (a.wid,a.bot_id,a.message_id)=(m.wid,m.bot_id,m.id)
          WHERE m.wid=app.current_wid() AND m.bot_id=$1 AND m.id=$2 AND a.id=$3
            AND (a.mime LIKE 'image/%' OR a.mime LIKE 'video/%' OR (a.mime='application/octet-stream' AND a.name ILIKE '%.gif'))
            AND EXISTS(SELECT FROM app.chat_visible v WHERE v.id=m.id AND v.content NOT IN ('[已遗忘]','[已替换]'))
            AND NOT app.chat_group_execution(m.conversation_id)
          FOR UPDATE OF m,a",bot,message,file).ok_or_else(missing)?;
        if busy {
            return Err(invalid("正在处理，稍后再删除"));
        }
        let rest = without_attachment_reference(&body, file)?.ok_or_else(missing)?;
        self.withdraw_chat_files(bot, &ids, (!rest.is_empty()).then_some(file))
            .await?;
        // A generated image shares a task with the user's question. Removing
        // the image never withdraws that entire task or another attachment.
        exec!(
            self,
            "UPDATE app.message SET content=$2,deleted_ms=$3,archive_redaction='image:'||gen_random_uuid()
             WHERE wid=app.current_wid() AND id=$1",
            message,
            if rest.is_empty() {
                "[已遗忘]"
            } else {
                &rest
            },
            rest.is_empty().then(now)
        );
        self.fence_chat_edit(message, Some(file)).await?;
        self.memory_revoke_messages(bot, &ids).await?;
        Ok(json!({"deleted":true,"messageDeleted":rest.is_empty()}))
    }

    /// A live todo owns a separate reference. Detach it before deleting
    /// anything else. D05's BEFORE DELETE trigger stages every object key,
    /// including variants and uploads, for post-commit removal.
    pub(super) async fn withdraw_chat_files(
        &mut self,
        bot: &str,
        messages: &[String],
        only: Option<&str>,
    ) -> Result<()> {
        exec!(self,"UPDATE app.chat_attachments a SET message_id=NULL
            WHERE a.wid=app.current_wid() AND a.bot_id=$1 AND a.message_id=ANY($2) AND ($3::text IS NULL OR a.id=$3)
            AND EXISTS(SELECT FROM app.todo_attachments ta JOIN app.todos t ON (t.wid,t.id)=(ta.wid,ta.todo_id)
              WHERE ta.wid=a.wid AND ta.attachment_id=a.id AND t.deleted_at IS NULL)",bot,messages,only);
        if exec!(
            self,
            "DELETE FROM app.chat_attachments WHERE wid=app.current_wid()
           AND bot_id=$1 AND message_id=ANY($2) AND ($3::text IS NULL OR id=$3)",
            bot,
            messages,
            only
        ) > 0
        {
            self.notify_on_commit("attachments.objects");
        }
        Ok(())
    }
}

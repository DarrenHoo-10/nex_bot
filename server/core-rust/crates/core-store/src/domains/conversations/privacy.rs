use super::*;
use std::collections::BTreeMap;

mod cleanup;
const PAGE: usize = 64;

#[derive(Default)]
struct Frozen<'a> {
    tasks: &'a [String],
    conversations: &'a [String],
}

#[derive(Default)]
struct Work {
    pages: Vec<Value>,
    count: usize,
}

impl Work {
    fn add(&mut self, kind: &str, scope: &str, ids: &[String]) {
        self.count += ids.len();
        for page in ids.chunks(PAGE) {
            self.pages
                .push(json!({"kind":kind,"scope":scope,"ids":page}));
        }
    }
}

impl PgWrite {
    pub async fn delete_topic(&mut self, bot: &str, conv: &str, hooks: &Services) -> Result<Value> {
        let owner = self.authorize_inbox(bot).await?;
        // Close the topic in the same order as admission. Repeated deletes
        // see the committed tombstone and never schedule a second job.
        if exec!(
            self,
            "UPDATE app.conversations c SET version=c.version+1
            FROM app.agent_topics p WHERE (p.wid,p.conversation_id,p.bot_id)=(c.wid,c.id,c.bot_id)
              AND c.id=$1 AND c.bot_id=$2 AND c.owner_user_id=$3 AND c.status<>'deleted'",
            conv,
            bot,
            &owner
        ) == 1
        {
            self.stop_chat(bot, Some(conv), None, hooks).await?;
            let closed: Vec<String> = val!(self,"SELECT ARRAY(SELECT $1::text UNION
                SELECT conversation_id FROM app.agent_topic_children WHERE root_conversation_id=$1)",conv);
            exec!(
                self,
                "UPDATE app.conversations SET status='deleted',title='[已遗忘]',version=version+1 WHERE id=ANY($1)",
                &closed
            );
            exec!(
                self,
                "UPDATE app.agent_topics SET source_context='{}' WHERE conversation_id=ANY($1)",
                &closed
            );
            self.revoke_selected(bot, &[], false, &closed, None, hooks)
                .await?;
            self.finance_topic_deleted(bot, conv).await?;
            hooks.remove_topic(self, bot, conv).await?;
        } else {
            let deleted: bool = val!(
                self,
                "SELECT EXISTS(SELECT FROM app.conversations c
                JOIN app.agent_topics p ON (p.wid,p.conversation_id,p.bot_id)=(c.wid,c.id,c.bot_id)
                WHERE c.id=$1 AND c.bot_id=$2 AND c.owner_user_id=$3 AND c.status='deleted')",
                conv,
                bot,
                owner
            );
            if !deleted {
                return Err(error(404, "话题不存在"));
            }
        }
        Ok(json!({"deleted":true,"conversationId":conv}))
    }

    pub async fn revoke_chat(
        &mut self,
        bot: &str,
        requested: &[String],
        delete: bool,
        hooks: &Services,
    ) -> Result<Value> {
        self.authorize_inbox(bot).await?;
        Ok(
            match self
                .revoke_selected(bot, requested, delete, &[], None, hooks)
                .await?
            {
                Some(job) => json!({"ok":true,"jobId":job}),
                None => json!({"ok":true}),
            },
        )
    }

    /// D27 calls once per bot, in the transaction freezing these identifiers.
    /// None means there is nothing to erase. For Some(id), the only completion
    /// receipt is app.message_deletion_jobs.completed_at IS NOT NULL for this
    /// workspace and id. Neither fence publication nor the first page suffices.
    /// Never close or re-enumerate a live conversation from a later worker.
    pub async fn forget_chat(
        &mut self,
        bot: &str,
        task_ids: &[String],
        conversation_ids: &[String],
        message_ids: &[String],
        hooks: &Services,
    ) -> Result<Option<String>> {
        self.authorize_inbox(bot).await?;
        let frozen = Frozen {
            tasks: task_ids,
            conversations: conversation_ids,
        };
        self.revoke_selected(bot, message_ids, false, &[], Some(frozen), hooks)
            .await
    }

    // A forward normally advances every ancestor conversation. Imported
    // messages (and main-inbox copies) can have neither a task nor a
    // conversation. In that case a later generation of copies can race
    // withdrawal even after the selected originals have become stable.
    async fn withdrawal_messages(
        &mut self,
        originals: &[String],
        tasks: &[String],
        closed: &[String],
        advanced: &mut Vec<String>,
        job: &str,
    ) -> Result<Vec<(String, Vec<String>)>> {
        let legacy: bool = val!(
            self,
            "SELECT EXISTS(
            SELECT FROM app.message m JOIN app.chat_copies c ON c.original=m.id
             WHERE m.id=ANY($1) AND m.conversation_id IS NULL AND m.task_id IS NULL)",
            originals
        );
        loop {
            let targets: Vec<(String, Vec<String>)> = rows!(
                self,
                "WITH RECURSIVE erased(id) AS (
                SELECT unnest($1::text[]) UNION SELECT id FROM app.message WHERE task_id=ANY($2)
                UNION SELECT id FROM app.message WHERE conversation_id=ANY($3)
                UNION SELECT c.copy FROM app.chat_copies c JOIN erased e ON e.id=c.original)
                SELECT m.bot_id,array_agg(m.id) FROM erased e JOIN app.message m ON m.id=e.id
                GROUP BY m.bot_id ORDER BY m.bot_id",
                originals,
                tasks,
                closed
            );
            if !legacy {
                return Ok(targets);
            }
            let ids: Vec<_> = targets.iter().flat_map(|(_, ids)| ids).collect();
            // Establish the destination conversations before touching their
            // messages. A merged copy can have several independent parents.
            let additional: Vec<String> = val!(
                self,
                "WITH changed AS (
                UPDATE app.conversations SET version=version+1
                 WHERE status<>'deleted' AND NOT id=ANY($2)
                   AND id IN (SELECT conversation_id FROM app.message WHERE id=ANY($1))
                RETURNING id
              ) SELECT ARRAY(SELECT id FROM changed)",
                &ids,
                &*advanced
            );
            advanced.extend(additional);
            // Only unscoped descendants lack a conversation version. Record
            // the pending redaction on these actual source rows. The scrub
            // page replaces this token with the final job id and clears the
            // body. Forwarding rechecks visibility after reading its sources.
            exec!(
                self,
                "UPDATE app.message SET archive_redaction=$3
                WHERE id=ANY($1) AND conversation_id IS NULL AND task_id IS NULL
                  AND id NOT IN (SELECT unnest($2::text[]))
                  AND archive_redaction IS DISTINCT FROM $3",
                &ids,
                originals,
                format!("pending:{job}")
            );
            // A writer ahead of either update may have added an edge. Only
            // rescan if that happened, always within this same transaction.
            let grew: bool = val!(
                self,
                "SELECT EXISTS(
                SELECT FROM app.chat_copies WHERE original=ANY($1)
                  AND copy NOT IN (SELECT unnest($1::text[])))",
                &ids
            );
            if !grew {
                return Ok(targets);
            }
        }
    }

    // Publish the visibility change once. Queue immutable IDs, never a
    // mutable range in a live chat that might capture a subsequent turn.
    async fn revoke_selected(
        &mut self,
        bot: &str,
        requested: &[String],
        delete: bool,
        closed: &[String],
        frozen: Option<Frozen<'_>>,
        hooks: &Services,
    ) -> Result<Option<String>> {
        let forgetting = frozen.is_some();
        let frozen = frozen.unwrap_or_default();
        // The initial lookup is for conversation identities only. In
        // particular, a queued input may gain a task while we wait. Read
        // message/task associations again after advancing the conversations.
        // Do not widen D27's frozen set to every task in those conversations.
        let mut advanced: Vec<String> = if requested.is_empty()
            && frozen.tasks.is_empty()
            && frozen.conversations.is_empty()
        {
            vec![]
        } else {
            val!(self,"WITH selected AS MATERIALIZED (
                SELECT id,conversation_id,task_id FROM app.message
                WHERE bot_id=$1 AND id=ANY($2) AND (deleted_ms IS NULL OR $5)
              ), sources(id) AS (
                SELECT conversation_id FROM selected
                UNION ALL SELECT p.conversation_id FROM selected m
                  JOIN app.agent_topic_inputs p ON p.message_id=m.id AND p.bot_id=$1
                UNION ALL SELECT t.conversation_id FROM app.tasks t JOIN selected m ON t.id=m.task_id
                  WHERE t.bot_id=$1
                UNION ALL SELECT t.conversation_id FROM app.tasks t WHERE t.bot_id=$1 AND t.id=ANY($3)
                UNION ALL SELECT unnest($4::text[])
                UNION ALL SELECT a.conversation_id FROM app.assistant_conversations a
                  WHERE a.bot_id=$1 AND EXISTS(SELECT FROM selected WHERE conversation_id IS NULL AND task_id IS NULL)
              ), changed AS (
                UPDATE app.conversations SET version=version+1
                 WHERE bot_id=$1 AND status<>'deleted' AND id IN (SELECT id FROM sources)
                 RETURNING id
              ) SELECT ARRAY(SELECT id FROM changed)",bot,requested,frozen.tasks,frozen.conversations,forgetting)
        };
        let originals: Vec<String> = val!(
            self,
            "SELECT ARRAY(SELECT id FROM app.message WHERE bot_id=$1 AND id=ANY($2)
             AND (deleted_ms IS NULL OR $4) AND ($3 OR content<>'[已遗忘]') ORDER BY seq FOR UPDATE)",
            bot,
            requested,
            delete,
            forgetting
        );
        let scoped: Vec<String> = if frozen.conversations.is_empty() {
            vec![]
        } else {
            val!(self,"SELECT ARRAY(SELECT c.id FROM app.conversations c
                WHERE c.id=ANY($1) AND c.bot_id=$2 AND (c.title NOT IN ('','[已遗忘]')
                 OR EXISTS(SELECT FROM app.conversation_handovers WHERE conversation_id=c.id)
                 OR EXISTS(SELECT FROM app.context_checkpoints WHERE conversation_id=c.id)
                 OR EXISTS(SELECT FROM app.session_event e WHERE e.conversation_id=c.id AND e.kind IN ('summary','handover'))
                 OR EXISTS(SELECT FROM app.chat_unowned u WHERE u.conversation_id=c.id))
                ORDER BY c.id)",frozen.conversations,bot)
        };
        if originals.is_empty() && closed.is_empty() && frozen.tasks.is_empty() && scoped.is_empty()
        {
            if !frozen.conversations.is_empty() {
                let bot_convs: Vec<String> = val!(
                    self,
                    "SELECT ARRAY(SELECT id FROM app.conversations WHERE id=ANY($1) AND bot_id=$2)",
                    frozen.conversations,
                    bot
                );
                self.purge_feishu_chat_history(&bot_convs, &[], &[]).await?;
            }
            return Ok(None);
        }
        let tasks:Vec<String>=val!(self,"SELECT ARRAY(
          SELECT task_id FROM app.message WHERE id=ANY($1) AND task_id IS NOT NULL
          UNION SELECT t.id FROM app.agent_topic_inputs p
                    JOIN app.tasks t ON (t.id,t.bot_id,t.conversation_id)=(p.task_id,p.bot_id,p.conversation_id)
                    WHERE p.bot_id=$4 AND p.message_id=ANY($1)
          UNION SELECT id FROM app.tasks WHERE conversation_id=ANY($2)
          UNION SELECT task_id FROM app.message WHERE conversation_id=ANY($2) AND task_id IS NOT NULL
          UNION SELECT id FROM app.tasks WHERE id=ANY($3) AND bot_id=$4)",&originals,closed,frozen.tasks,bot);
        if originals.is_empty() && closed.is_empty() && tasks.is_empty() && scoped.is_empty() {
            if !frozen.conversations.is_empty() {
                let bot_convs: Vec<String> = val!(
                    self,
                    "SELECT ARRAY(SELECT id FROM app.conversations WHERE id=ANY($1) AND bot_id=$2)",
                    frozen.conversations,
                    bot
                );
                self.purge_feishu_chat_history(&bot_convs, &[], &[]).await?;
            }
            return Ok(None);
        }
        // Report publishers can name only the task, including a task which
        // already finished. Order them here before enumerating messages.
        // D06 may show a cancelling objective until runtime settlement.
        if !tasks.is_empty() {
            exec!(
                self,
                "UPDATE app.tasks SET version=version+1,
                    objective=CASE WHEN ended_at IS NULL THEN '[已遗忘]' ELSE objective END
                  WHERE id=ANY($1)",
                &tasks
            );
        }
        let job = id();
        let targets = self
            .withdrawal_messages(&originals, &tasks, closed, &mut advanced, &job)
            .await?;
        let ids: Vec<_> = targets.iter().flat_map(|(_, ids)| ids).collect();
        let mut purged_convs: Vec<String> = closed.to_vec();
        purged_convs.extend(scoped.iter().cloned());
        if !frozen.conversations.is_empty() {
            let bot_convs: Vec<String> = val!(
                self,
                "SELECT ARRAY(SELECT id FROM app.conversations WHERE id=ANY($1) AND bot_id=$2)",
                frozen.conversations,
                bot
            );
            purged_convs.extend(bot_convs);
        }
        purged_convs.sort();
        purged_convs.dedup();
        let message_ids: Vec<String> = ids.iter().map(|id| (*id).clone()).collect();
        // Purge cached Feishu history entries in the same transaction before
        // source rows are scrubbed or removed, preventing orphaned re-exposure.
        self.purge_feishu_chat_history(&purged_convs, &tasks, &message_ids)
            .await?;
        let transcripts: Vec<(String, String)> = rows!(
            self,
            "WITH links AS MATERIALIZED (
             SELECT message_id,transcript_id,conversation_id FROM app.chat_transcript_sources
              WHERE message_id=ANY($1)),
             fenced AS (INSERT INTO app.chat_transcript_erase(wid,transcript_id,message_id)
              SELECT app.current_wid(),transcript_id,message_id FROM links ON CONFLICT DO NOTHING)
             SELECT DISTINCT transcript_id,conversation_id FROM links",
            &ids
        );
        let mut refs: Vec<_> = ids
            .iter()
            .flat_map(|id| [(*id).clone(), format!("message:{id}")])
            .collect();
        refs.extend(transcripts.iter().map(|(id, _)| format!("transcript:{id}")));
        let linked: Vec<_> = transcripts.iter().map(|(_, conv)| conv).collect();
        let conversations:Vec<String>=val!(self,"WITH affected AS (
             SELECT unnest($4::text[]) AS conversation_id
             UNION ALL SELECT unnest($5::text[])
             UNION ALL SELECT unnest($6::text[])
             UNION ALL SELECT conversation_id FROM app.tasks WHERE id=ANY($1)
             UNION ALL SELECT conversation_id FROM app.session_event WHERE source_ref=ANY($2)
             UNION ALL SELECT conversation_id FROM app.message WHERE id=ANY($3)
             UNION ALL SELECT a.conversation_id FROM app.message m
               JOIN app.assistant_conversations a ON a.bot_id=m.bot_id
               WHERE m.id=ANY($3) AND m.conversation_id IS NULL AND m.task_id IS NULL
             UNION ALL SELECT conversation_id FROM app.chat_provenance WHERE task_id=ANY($1))
           SELECT ARRAY(SELECT id FROM app.conversations WHERE id IN (SELECT conversation_id FROM affected)
               ORDER BY id)",&tasks,&refs,&ids,closed,linked,&scoped);
        // Provenance, legacy transcript aliases or a main-conversation
        // fallback can name sessions without a direct message reference.
        exec!(
            self,
            "UPDATE app.conversations SET version=version+1
              WHERE id=ANY($1) AND NOT id=ANY($2) AND status<>'deleted'",
            &conversations,
            &advanced
        );
        let in_flight: Vec<String> = val!(
            self,
            "SELECT ARRAY(SELECT id FROM app.tasks
            WHERE conversation_id=ANY($1) AND ended_at IS NULL AND status<>'cancelling'
              AND (NOT $2 OR id=ANY($3)))",
            &conversations,
            forgetting,
            &tasks
        );
        self.stop_tasks(&in_flight, "会话内容已撤回", hooks).await?;
        if delete {
            exec!(
                self,
                "UPDATE app.message SET deleted_ms=$2 WHERE id=ANY($1) AND deleted_ms IS NULL",
                &originals,
                now()
            );
        }
        exec!(
            self,
            "UPDATE app.agent_topic_inputs SET status='cancelled' WHERE status='pending'
            AND (message_id=ANY($1) OR task_id=ANY($2) OR conversation_id=ANY($3))",
            &ids,
            &tasks,
            closed
        );
        exec!(
            self,
            // A permanent withdrawal wins in either order. All D07, file and
            // delivery checks continue to test membership, regardless of cause.
            "INSERT INTO app.memory_forgotten_tasks AS f(wid,task_id,ordinary_deletion)
           SELECT app.current_wid(),unnest($1::text[]),$2
           ON CONFLICT (wid,task_id) DO UPDATE SET ordinary_deletion=false
             WHERE f.ordinary_deletion AND NOT excluded.ordinary_deletion",
            &tasks,
            delete && !forgetting && closed.is_empty()
        );
        exec!(self,"UPDATE app.conversations SET title='[已遗忘]',version=version+1 WHERE id IN
             (SELECT conversation_id FROM app.conversation_inputs WHERE task_id=ANY($1) AND input_seq=1)
             AND status<>'deleted'",&tasks);
        if !scoped.is_empty() {
            exec!(
                self,
                "UPDATE app.conversations SET title='[已遗忘]',version=version+1
                WHERE id=ANY($1) AND title NOT IN ('','[已遗忘]')",
                &scoped
            );
        }

        let mut work = Work::default();
        // Revoke task-level permissions once, including tasks without
        // messages. Only file and index links follow message pagination.
        if !tasks.is_empty() {
            hooks
                .change(
                    self,
                    Change::RevokeMessages {
                        bot,
                        ids: &[],
                        tasks: &tasks,
                    },
                )
                .await?;
        }
        for (owner, messages) in &targets {
            work.add("message", owner, messages);
            for page in messages.chunks(PAGE) {
                hooks
                    .change(
                        self,
                        Change::RevokeMessages {
                            bot: owner,
                            ids: page,
                            tasks: &[],
                        },
                    )
                    .await?;
            }
        }
        work.add("task", bot, &tasks);
        // The job insertion also advances privacy for an empty topic or
        // when no live message still names the withdrawn content.
        let epoch = self.next_session_epoch(&conversations).await?;
        if !refs.is_empty() && !conversations.is_empty() {
            // Purge note/rule items (and their verbatim quotes) referencing withdrawn messages
            // even when the rule item was edited in a later surviving task.
            exec!(
                self,
                "DELETE FROM app.conversation_note_items
                 WHERE conversation_id=ANY($1) AND (source=ANY($2) OR delete_source=ANY($2))",
                &conversations,
                &refs
            );
        }
        exec!(
            self,
            "INSERT INTO app.message_deletion_jobs(wid,id,bot_id,message_ids,created_at)
            VALUES(app.current_wid(),$1,$2,$3,$4)",
            &job,
            bot,
            json!(originals).to_string(),
            now()
        );
        let live: Vec<_> = conversations
            .iter()
            .filter(|c| !closed.contains(c))
            .collect();
        let events: Vec<(String, Vec<String>)> = if live.is_empty() {
            vec![]
        } else {
            rows!(
                self,
                include_str!("withdrawal_targets.sql"),
                live,
                &refs,
                &tasks
            )
        };
        let mut hits: BTreeMap<_, _> = events.into_iter().collect();
        if !scoped.is_empty() {
            // Explicit conversation scope includes a surviving summary even
            // when its last source event was removed by earlier compaction.
            let detached: Vec<(String, String)> = rows!(
                self,
                "SELECT conversation_id,event_id FROM app.session_event
                 WHERE conversation_id=ANY($1) AND kind IN ('summary','handover') ORDER BY seq",
                &scoped
            );
            let mut present = std::collections::HashSet::new();
            for (conv, ids) in &hits {
                present.extend(ids.iter().map(|event| (conv.clone(), event.clone())));
            }
            for (conv, event) in detached {
                if !present.contains(&(conv.clone(), event.clone())) {
                    hits.entry(conv).or_default().push(event);
                }
            }
        }
        // The deleted conversation itself is the permanent read fence.
        // Keep a small tail if possible, in one bounded read across children.
        let tails: Vec<(String, Vec<String>)> = if closed.is_empty() {
            vec![]
        } else {
            rows!(
                self,
                "SELECT conv,ARRAY(SELECT event_id FROM app.session_event
                 WHERE conversation_id=conv AND kind NOT IN ('session_start','branch','redaction')
                 ORDER BY seq LIMIT $2) FROM unnest($1::text[]) AS a(conv)",
                closed,
                PAGE as i64 + 1
            )
        };
        for (conv, small) in tails {
            if small.len() <= PAGE {
                if !small.is_empty() {
                    hits.insert(conv.clone(), small);
                }
            } else {
                work.count += PAGE;
            }
            work.add("closed", &conv, std::slice::from_ref(&conv));
        }
        self.fence_sessions(&conversations, &tasks, epoch).await?;
        for (conv, targets) in hits {
            let tail = self
                .publish_withdrawal(&conv, &targets, delete, epoch)
                .await?;
            work.add("event", &conv, &targets);
            if targets.len() > PAGE {
                work.pages.last_mut().ok_or(CoreError::Invalid)?["tail"] = Value::String(tail);
            }
        }
        exec!(
            self,
            "INSERT INTO app.chat_erase_batch(wid,job_id,part,kind,scope,ids,epoch,hard,tail_id)
            SELECT app.current_wid(),$1,part,item->>'kind',item->>'scope',
            ARRAY(SELECT jsonb_array_elements_text(item->'ids')),$3,$4,item->>'tail'
            FROM jsonb_array_elements($2) WITH ORDINALITY AS e(item,part)",
            &job,
            json!(work.pages),
            epoch,
            delete
        );
        if work.count <= PAGE && work.pages.len() <= 5 {
            for _ in &work.pages {
                if !self.erase_page(&job).await? {
                    break;
                }
            }
        }
        if !self.finish_erasure(&job).await? {
            self.notify_on_commit(DUE);
        }
        Ok(Some(job))
    }

    /// The caller freezes dedicated group conversations
    /// before the group membership and live projection rows cascade.
    pub(in crate::domains) async fn close_group_chats(
        &mut self,
        bot: &str,
        ids: &[String],
        hooks: &Services,
    ) -> Result<()> {
        let closed:Vec<String>=val!(self,"WITH closed AS (
            UPDATE app.conversations SET status='deleted',title='[群已解散]',version=version+1
              WHERE wid=app.current_wid() AND bot_id=$1 AND id=ANY($2) AND app.chat_group_execution(id) RETURNING wid,id
          ), marked AS (INSERT INTO app.chat_group_executions SELECT wid,id FROM closed ON CONFLICT DO NOTHING)
          SELECT ARRAY(SELECT id FROM closed)",bot,ids);
        if closed.len() != ids.len() {
            return Err(CoreError::StaleFence);
        }
        exec!(
            self,
            "UPDATE app.agent_topics SET source_context='{}' WHERE wid=app.current_wid() AND conversation_id=ANY($1)",
            &closed
        );
        self.revoke_selected(bot, &[], false, &closed, None, hooks)
            .await?
            .ok_or(CoreError::StaleFence)?;
        Ok(())
    }

    pub(in crate::domains) async fn reset_stock_history(&mut self, conv: &str) -> Result<()> {
        self.reset_chat_projection(conv).await?;
        exec!(
            self,
            "DELETE FROM app.stock_history_compactions WHERE conversation_id=$1",
            conv
        );
        Ok(())
    }

    /// After an upstream edit the projection no longer proves what is in
    /// the original. Keep the conversation open but revoke its old entries.
    pub(in crate::domains) async fn reset_chat_projection(&mut self, conv: &str) -> Result<()> {
        exec!(self, "SELECT control.mark_sync_privacy()");
        let conversations = [conv.to_owned()];
        let epoch = self.next_session_epoch(&conversations).await?;
        if !refs.is_empty() && !conversations.is_empty() {
            // Purge note/rule items (and their verbatim quotes) referencing withdrawn messages
            // even when the rule item was edited in a later surviving task.
            exec!(
                self,
                "DELETE FROM app.conversation_note_items
                 WHERE conversation_id=ANY($1) AND (source=ANY($2) OR delete_source=ANY($2))",
                &conversations,
                &refs
            );
        }
        let ids:Vec<String>=val!(self,"SELECT ARRAY(SELECT event_id FROM app.session_event
            WHERE conversation_id=$1 AND kind NOT IN ('session_start','branch','redaction') ORDER BY seq)",conv);
        self.fence_sessions(&conversations, &[], epoch).await?;
        if !ids.is_empty() {
            self.publish_withdrawal(conv, &ids, true, epoch).await?;
            for chunk in ids.chunks(PAGE) {
                self.scrub_events(conv, chunk, epoch, true).await?;
            }
        }
        exec!(
            self,
            "DELETE FROM app.conversation_note_item_history WHERE conversation_id=$1",
            conv
        );
        exec!(
            self,
            "DELETE FROM app.conversation_note_items WHERE conversation_id=$1",
            conv
        );
        Ok(())
    }

    // Single-image deletion and replacement of an unstarted input are
    // local edits. Do not revoke the rest of the task. Invalidate older
    // handovers and remove the edited entry and any dependent excerpts.
    pub(in crate::domains) async fn fence_chat_edit(
        &mut self,
        message: &str,
        file: Option<&str>,
    ) -> Result<()> {
        let Some((conv,epoch)):Option<(String,i64)>=get!(self,
          "SELECT m.conversation_id,greatest(s.privacy_epoch,cp.privacy_epoch)+1
           FROM app.message m JOIN app.sync_head s ON s.wid=m.wid
           JOIN app.session_checkpoint cp ON cp.wid=m.wid AND cp.conversation_id=m.conversation_id
           WHERE m.wid=app.current_wid() AND m.id=$1 ORDER BY cp.through DESC LIMIT 1 FOR UPDATE OF cp",message)
          else{return Ok(())};
        let ids:Vec<String>=val!(self,"WITH RECURSIVE touched(id) AS (
          SELECT e.event_id FROM app.session_event e WHERE e.wid=app.current_wid() AND e.conversation_id=$1
            AND e.kind NOT IN ('session_start','branch','redaction')
            AND (e.event_id=$2 OR e.source_ref IN ($2,'message:'||$2)
              OR e.source_ref IN (SELECT 'transcript:'||t.transcript_id FROM app.chat_transcript_sources t
                     WHERE t.wid=e.wid AND t.message_id=$2)
              OR ($3::text IS NOT NULL AND (EXISTS (SELECT FROM regexp_matches(e.payload::text,
                     '/api/attachments/([A-Za-z0-9_-]+)','g') path WHERE path[1]=$3)
                     OR strpos(e.payload::text,to_jsonb($3::text)::text)>0)))
          UNION SELECT e.event_id FROM touched a JOIN app.session_event e ON e.wid=app.current_wid()
            AND e.conversation_id=$1 AND e.kind='excerpt' AND e.payload->>'target_id'=a.id
        ) SELECT ARRAY(SELECT id FROM touched UNION SELECT event_id FROM app.session_event
            WHERE wid=app.current_wid() AND conversation_id=$1 AND kind IN ('summary','handover')
              AND ($3 IS NOT NULL OR EXISTS(SELECT FROM touched)))", &conv,message,file);
        self.fence_sessions(std::slice::from_ref(&conv), &[], epoch)
            .await?;
        if !ids.is_empty() {
            self.publish_withdrawal(&conv, &ids, true, epoch).await?;
            for page in ids.chunks(PAGE) {
                self.scrub_events(&conv, page, epoch, true).await?;
            }
        }
        Ok(())
    }

    // Session checkpoints only fence their own conversation. Two unrelated
    // withdrawals can use the same local epoch. The deferred privacy event
    // assigns the workspace epoch in commit order without pinning sync_head
    // during graph traversal, redaction or cleanup.
    async fn next_session_epoch(&mut self, conversations: &[String]) -> Result<i64> {
        let latest: i64 = val!(
            self,
            "SELECT greatest(h.privacy_epoch, (
                 SELECT max(head.privacy_epoch) FROM unnest($1::text[]) AS a(id)
                 CROSS JOIN LATERAL (
                    SELECT privacy_epoch FROM app.session_checkpoint
                    WHERE wid=h.wid AND conversation_id=a.id ORDER BY through DESC LIMIT 1
                 ) head
             )) FROM app.sync_head h WHERE wid=app.current_wid()",
            conversations
        );
        latest.checked_add(1).ok_or(CoreError::Invalid)
    }

    async fn fence_sessions(
        &mut self,
        conversations: &[String],
        tasks: &[String],
        epoch: i64,
    ) -> Result<()> {
        self.invalidate_runtime();
        // Old checkpoints are immutable history. Only the current head
        // authorizes an append, and maintenance is fenced even on no hit.
        let (selected, changed): (i64,i64) = sqlx::query_as(
            "WITH heads AS MATERIALIZED (
               SELECT DISTINCT a.conv, h.through, h.privacy_epoch
               FROM unnest($1::text[]) AS a(conv)
               CROSS JOIN LATERAL (
                 SELECT through,privacy_epoch FROM app.session_checkpoint
                 WHERE wid=app.current_wid() AND conversation_id=a.conv ORDER BY through DESC LIMIT 1
               ) h
             ), updated AS (
               UPDATE app.session_checkpoint cp SET privacy_epoch=$2,summary_id=NULL,first_kept=0,
                 pending_input_ids=ARRAY(SELECT unnest(cp.pending_input_ids)
                     EXCEPT SELECT id FROM app.conversation_inputs WHERE task_id=ANY($3))
               FROM heads h WHERE cp.wid=app.current_wid() AND cp.conversation_id=h.conv
                 AND cp.through=h.through AND cp.privacy_epoch=h.privacy_epoch AND cp.privacy_epoch<$2
               RETURNING cp.conversation_id
             )
             SELECT (SELECT count(*) FROM heads), (SELECT count(*) FROM updated)"
        ).bind(conversations).bind(epoch).bind(tasks).fetch_one(self.connection()).await.map_err(db_error)?;
        if selected != changed {
            return Err(CoreError::Conflict);
        }
        exec!(
            self,
            "DELETE FROM app.context_checkpoints WHERE conversation_id=ANY($1)",
            conversations
        );
        exec!(
            self,
            "DELETE FROM app.conversation_handovers WHERE conversation_id=ANY($1)",
            conversations
        );
        exec!(
            self,
            "UPDATE app.maintenance_runs SET status='interrupted',ended_at=$2
            WHERE conversation_id=ANY($1) AND status='active'",
            conversations,
            now()
        );
        exec!(
            self,
            "DELETE FROM app.run_lease WHERE conversation_id=ANY($1) AND task_id IS NULL",
            conversations
        );
        Ok(())
    }

    async fn publish_withdrawal(
        &mut self,
        conv: &str,
        targets: &[String],
        delete: bool,
        epoch: i64,
    ) -> Result<String> {
        // The tail is authoritative before physical erasure, for both
        // load_run and entry: search. Later appends never inherit old work.
        let redaction = id();
        let (through, parent, branch): (i64, String, String) = get!(
            self,
            "SELECT through,branch_head,branch_id FROM app.session_checkpoint
            WHERE conversation_id=$1 ORDER BY through DESC LIMIT 1 FOR UPDATE",
            conv
        )
        .ok_or(CoreError::Invalid)?;
        let next = through.checked_add(1).ok_or(CoreError::Invalid)?;
        exec!(self,"INSERT INTO app.session_event(wid,conversation_id,seq,event_id,parent_id,schema_version,kind,payload,created_ms)
            VALUES(app.current_wid(),$1,$2,$3,$4,1,'redaction',$5,$6)",conv,next,&redaction,&parent,
            json!({"event_ids":targets,"privacy_epoch":epoch,"reason":if delete{"deleted"}else{"forgotten"}}),now());
        exec!(self,"INSERT INTO app.session_checkpoint(wid,conversation_id,through,branch_head,model,pending_input_ids,privacy_epoch,branch_id)
            SELECT wid,conversation_id,$3,$4,model,pending_input_ids,privacy_epoch,branch_id
            FROM app.session_checkpoint WHERE conversation_id=$1 AND through=$2",conv,through,next,&redaction);
        exec!(
            self,
            "DELETE FROM app.pending_tool WHERE conversation_id=$1 AND through=$2 AND event_id=ANY($3)",
            conv,
            through,
            targets
        );
        exec!(
            self,
            "UPDATE app.pending_tool SET through=$3 WHERE conversation_id=$1 AND through=$2",
            conv,
            through,
            next
        );
        exec!(
            self,
            "UPDATE app.session_branch SET head_id=$3 WHERE conversation_id=$1 AND branch_id=$2",
            conv,
            &branch,
            &redaction
        );
        Ok(redaction)
    }
}

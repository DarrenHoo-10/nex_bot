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
        self.lock_workflow().await?;
        self.lock_inbox(bot).await?;
        let state:Option<(String,)>=get!(self,"SELECT c.status FROM app.conversations c JOIN app.agent_topics p ON p.conversation_id=c.id
            WHERE c.id=$1 AND p.bot_id=$2 FOR UPDATE OF c",conv,bot);
        let (status,) = state.ok_or_else(|| error(404, "话题不存在"))?;
        if status != "deleted" {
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
        self.lock_workflow().await?;
        self.lock_inbox(bot).await?;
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
        self.lock_workflow().await?;
        self.lock_inbox(bot).await?;
        let frozen = Frozen {
            tasks: task_ids,
            conversations: conversation_ids,
        };
        self.revoke_selected(bot, message_ids, false, &[], Some(frozen), hooks)
            .await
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
            return Ok(None);
        }
        let tasks:Vec<String>=val!(self,"SELECT ARRAY(
          SELECT task_id FROM app.message WHERE id=ANY($1) AND task_id IS NOT NULL
          UNION SELECT id FROM app.tasks WHERE conversation_id=ANY($2)
          UNION SELECT task_id FROM app.message WHERE conversation_id=ANY($2) AND task_id IS NOT NULL
          UNION SELECT id FROM app.tasks WHERE id=ANY($3) AND bot_id=$4)",&originals,closed,frozen.tasks,bot);
        if originals.is_empty() && closed.is_empty() && tasks.is_empty() && scoped.is_empty() {
            return Ok(None);
        }
        // The graph is stable under the workflow lock. Only collect keys;
        // no large message, tool or transcript body is read here.
        let targets:Vec<(String,Vec<String>)>=rows!(self,"WITH RECURSIVE erased(id) AS (
            SELECT unnest($1::text[]) UNION SELECT id FROM app.message WHERE task_id=ANY($2)
            UNION SELECT id FROM app.message WHERE conversation_id=ANY($3)
            UNION SELECT c.copy FROM app.chat_copies c JOIN erased e ON e.id=c.original)
            SELECT m.bot_id,array_agg(m.id) FROM erased e JOIN app.message m ON m.id=e.id GROUP BY m.bot_id ORDER BY m.bot_id",
            &originals,&tasks,closed);
        let ids: Vec<_> = targets.iter().flat_map(|(_, ids)| ids).collect();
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
               ORDER BY id FOR UPDATE)",&tasks,&refs,&ids,closed,linked,&scoped);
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
        // D06 can display the objective of a cancelling task until the
        // runtime settles it. Never leave that field waiting for the scrub.
        exec!(
            self,
            "UPDATE app.tasks SET objective='[已遗忘]' WHERE id=ANY($1) AND ended_at IS NULL",
            &tasks
        );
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
            "INSERT INTO app.memory_forgotten_tasks(wid,task_id)
           SELECT app.current_wid(),unnest($1::text[]) ON CONFLICT DO NOTHING",
            &tasks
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
        let mut task_pages = tasks.chunks(PAGE);
        for (owner, messages) in &targets {
            work.add("message", owner, messages);
            // File and index permissions must change with the fence.
            for page in messages.chunks(PAGE) {
                hooks
                    .change(
                        self,
                        Change::RevokeMessages {
                            bot: owner,
                            ids: page,
                            tasks: if owner == bot {
                                task_pages.next().unwrap_or_default()
                            } else {
                                &[]
                            },
                        },
                    )
                    .await?;
            }
        }
        // A topic can contain tasks without any published message. Copies
        // on other bots never need another pass over the source bot's tasks.
        for page in task_pages {
            hooks
                .change(
                    self,
                    Change::RevokeMessages {
                        bot,
                        ids: &[],
                        tasks: page,
                    },
                )
                .await?;
        }
        work.add("task", bot, &tasks);
        // The job insertion also advances privacy for an empty topic or
        // when no live message still names the withdrawn content.
        let job = id();
        let epoch: i64 = val!(
            self,
            "SELECT privacy_epoch+1 FROM app.sync_head WHERE wid=app.current_wid() FOR UPDATE"
        );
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
        for conv in closed {
            // A deleted conversation is itself the permanent read fence.
            // Avoid loading its entire event history to write a tail.
            let small: Vec<String> = val!(
                self,
                "SELECT ARRAY(SELECT event_id FROM app.session_event
                WHERE conversation_id=$1 AND kind NOT IN ('session_start','branch','redaction')
                ORDER BY seq LIMIT $2)",
                conv,
                PAGE as i64 + 1
            );
            if small.len() <= PAGE {
                if !small.is_empty() {
                    hits.insert(conv.clone(), small);
                }
            } else {
                work.count += PAGE;
            }
            work.add("closed", conv, std::slice::from_ref(conv));
        }
        self.fence_sessions(&conversations, &tasks, epoch).await?;
        for (conv, targets) in hits {
            self.publish_withdrawal(&conv, &targets, delete, epoch)
                .await?;
            work.add("event", &conv, &targets);
        }
        exec!(
            self,
            "INSERT INTO app.chat_erase_batch(wid,job_id,part,kind,scope,ids,epoch,hard)
            SELECT app.current_wid(),$1,part,item->>'kind',item->>'scope',
            ARRAY(SELECT jsonb_array_elements_text(item->'ids')),$3,$4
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

    async fn fence_sessions(
        &mut self,
        conversations: &[String],
        tasks: &[String],
        epoch: i64,
    ) -> Result<()> {
        // Old checkpoints are immutable history. Only the current head
        // authorizes an append, and maintenance is fenced even on no hit.
        exec!(self,"UPDATE app.session_checkpoint cp SET privacy_epoch=$2,summary_id=NULL,first_kept=0,
            pending_input_ids=ARRAY(SELECT unnest(cp.pending_input_ids) EXCEPT SELECT id FROM app.conversation_inputs WHERE task_id=ANY($3))
            FROM unnest($1::text[]) AS a(conv) WHERE cp.conversation_id=a.conv AND cp.through=(
              SELECT through FROM app.session_checkpoint WHERE conversation_id=a.conv ORDER BY through DESC LIMIT 1)",conversations,epoch,tasks);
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
    ) -> Result<()> {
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
        Ok(())
    }
}

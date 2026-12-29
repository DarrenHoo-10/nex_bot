use super::*;
use crate::domains::identity::protection::{Action as ProtectionAction, Protection, ProtectionLog};
use std::{collections::BTreeMap, sync::Arc};

// Message content and attachment ownership have independent indexes.
// 0401 disallows a message_id on attachments with no bot_id.
pub(super) const CLEANUP_REMAINS: &str = "SELECT EXISTS(SELECT FROM app.message m WHERE m.wid=app.current_wid() AND m.bot_id=$1
           AND (m.deleted_ms IS NULL OR m.content<>'[已遗忘]'))
      OR EXISTS(SELECT FROM app.chat_attachments WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1 AND
          (ended_at IS NULL OR objective NOT IN ('','[已遗忘]') OR result_summary IS NOT NULL))
      OR EXISTS(SELECT FROM app.conversation_inputs WHERE wid=app.current_wid() AND bot_id=$1
          AND (status<>'discarded' OR content_json<>'{}'))
      OR EXISTS(SELECT FROM app.conversation_note_items WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.conversation_note_item_history WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.context_checkpoints WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.conversation_handovers WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.tool_calls WHERE wid=app.current_wid() AND bot_id=$1
          AND (arguments_json<>'{}' OR canonical_envelope<>'{}' OR authorization_snapshot_json IS NOT NULL
               OR result_artifact_id IS NOT NULL OR (result_json IS NOT NULL AND result_json<>'null')))
      OR EXISTS(SELECT FROM app.inbox WHERE wid=app.current_wid() AND bot_id=$1 AND active_task_id IS NOT NULL)
      OR EXISTS(SELECT FROM app.conversations WHERE wid=app.current_wid() AND bot_id=$1
          AND (status<>'deleted' OR title NOT IN ('','[已遗忘]')))
      OR EXISTS(SELECT FROM app.session_event e JOIN app.conversations c ON (c.wid,c.id)=(e.wid,e.conversation_id)
          WHERE c.wid=app.current_wid() AND c.bot_id=$1 AND e.kind NOT IN ('session_start','branch','redaction'))
      OR EXISTS(SELECT FROM app.chat_dispatch d JOIN app.tasks t ON (t.wid,t.id)=(d.wid,d.task_id)
          WHERE t.wid=app.current_wid() AND t.bot_id=$1 AND d.stream_text<>'')
      OR EXISTS(SELECT FROM app.archive_upload WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.file_annotations WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.agent_routines WHERE wid=app.current_wid() AND bot_id=$1 AND (deleted_at IS NULL OR enabled=1))
      OR EXISTS(SELECT FROM app.agent_jobs WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.job_splits WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.job_archive_batches WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.agent_approval_rules WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.agent_approval_settings WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.device_grants WHERE wid=app.current_wid() AND bot_id=$1 AND status='active')
      OR EXISTS(SELECT FROM app.todos WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.agent_topics WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.agent_topic_inputs WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.agent_topic_edits WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.assistant_conversations WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.agent_journal WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.personal_feishu_apps WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.feishu_shared_apps WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.feishu_reply_cursors WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.feishu_tool_results r JOIN app.tool_calls t ON (t.wid,t.id)=(r.wid,r.call_id)
          WHERE r.wid=app.current_wid() AND t.bot_id=$1)
      OR EXISTS(SELECT FROM app.personal_connector_monitors WHERE wid=app.current_wid() AND bot_id=$1 AND enabled=1)
      OR EXISTS(SELECT FROM app.vault_wakeups WHERE wid=app.current_wid() AND target_kind='bot' AND target_id=$1 AND status='pending')
      OR EXISTS(SELECT FROM app.group_dispatch_waits WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.group_members WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.external_bot_delegations WHERE wid=app.current_wid() AND bot_id=$1 AND closed_at IS NULL)
      OR EXISTS(SELECT FROM app.kb_books WHERE wid=app.current_wid() AND bot_id=$1
          AND (scope<>'bot' OR status<>'deleted' OR title NOT IN ('','[已遗忘]') OR description<>''
               OR index_document_id IS NOT NULL OR cover IS NOT NULL OR slug NOT LIKE 'redacted-%'))
      OR EXISTS(SELECT FROM app.kb_links WHERE wid=app.current_wid()
          AND book_id IN (SELECT id FROM app.kb_books WHERE wid=app.current_wid() AND scope='bot' AND bot_id=$1))
      OR EXISTS(SELECT FROM app.library_reading WHERE wid=app.current_wid()
          AND book_id IN (SELECT id FROM app.kb_books WHERE wid=app.current_wid() AND scope='bot' AND bot_id=$1))
      OR EXISTS(SELECT FROM app.organizer_tasks WHERE wid=app.current_wid() AND bot_id=$1 AND outcome IS NULL)
      OR EXISTS(SELECT FROM app.organizer_requests WHERE wid=app.current_wid() AND bot_id=$1 AND status IN ('waiting','open'))
      OR EXISTS(SELECT FROM app.memory_documents WHERE wid=app.current_wid() AND scope='bot' AND bot_id=$1
          AND (status<>'deleted' OR title NOT IN ('','[已遗忘]') OR summary<>'' OR storage_key<>''
               OR book_id IS NOT NULL OR source_json<>'{}'))
      OR EXISTS(SELECT FROM app.workspace_memories WHERE wid=app.current_wid() AND scope='bot' AND bot_id=$1
          AND (status<>'deleted' OR title<>'[已遗忘]' OR content<>''))
      OR EXISTS(SELECT FROM app.assistant_memories m WHERE m.wid=app.current_wid() AND m.bot_id=$1
          AND NOT EXISTS(SELECT FROM app.assistant_topics t WHERE t.wid=m.wid AND t.topic_id=m.id AND t.owner='user'))
      OR EXISTS(SELECT FROM app.conversation_episodes WHERE wid=app.current_wid() AND bot_id=$1)
      OR EXISTS(SELECT FROM app.memory_work WHERE wid=app.current_wid() AND (bot_id=$1 OR organizer=$1))
      OR EXISTS(SELECT FROM app.transcript r JOIN app.conversations c ON (c.wid,c.id)=(r.wid,r.conversation_id)
                WHERE c.wid=app.current_wid() AND c.bot_id=$1)";

/// Construct at startup. Every phase is mandatory even when its tables are
/// currently empty. Missing adapters cannot be represented by an empty page.
pub struct Cleaners(BTreeMap<CleanupOwner, Arc<dyn Cleaner<PgWrite>>>);
impl Cleaners {
    pub fn new(
        items: impl IntoIterator<Item = (CleanupOwner, Arc<dyn Cleaner<PgWrite>>)>,
    ) -> Result<Self> {
        let mut handlers = BTreeMap::new();
        for (owner, cleaner) in items {
            if handlers.insert(owner, cleaner).is_some() {
                return Err(CoreError::Conflict);
            }
        }
        let mut phase = Phase::References;
        loop {
            if !phase
                .owners()
                .iter()
                .all(|owner| handlers.contains_key(owner))
            {
                return Err(CoreError::MissingService);
            }
            if phase == Phase::Finish {
                break;
            }
            phase = Phase::parse(phase.next())?;
        }
        Ok(Self(handlers))
    }
}

pub struct Work {
    pub id: String,
    pub bot: String,
    phase: String,
    cursor: String,
    step: i16,
}
/// Read all three exact counts and their revision on one MVCC snapshot.
/// A different bot or a concurrent scope mutation invalidates this result.
pub struct PreviewHistory {
    bot: String,
    revision: Option<i64>,
    conversations: i64,
    messages: i64,
    todos: i64,
}
impl crate::postgres::PgRead {
    pub async fn bot_preview_history(&mut self, id: &str) -> Result<PreviewHistory> {
        let (revision,conversations,messages,todos)=sqlx::query_as::<_,(Option<i64>,i64,i64,i64)>(
            "SELECT (SELECT revision FROM app.bot_lifecycle_revisions WHERE wid=app.current_wid() AND bot_id=$1),
                    (SELECT count(*) FROM app.conversations WHERE wid=app.current_wid() AND bot_id=$1 AND status<>'deleted'),
                    (SELECT count(*) FROM app.message WHERE wid=app.current_wid() AND bot_id=$1 AND deleted_ms IS NULL),
                    (SELECT count(*) FROM app.todos WHERE wid=app.current_wid() AND bot_id=$1)")
            .bind(id).fetch_one(self.connection()).await.map_err(db_error)?;
        Ok(PreviewHistory {
            bot: id.into(),
            revision,
            conversations,
            messages,
            todos,
        })
    }
}
struct Snapshot {
    scope_revision: Option<i64>,
    revision: String,
    memories: i64,
    routines: i64,
    blockers: Vec<String>,
    stoppable: bool,
}
impl PgWrite {
    async fn bot_scope(&mut self, links: &Ports, b: &Profile, action: &str) -> Result<Snapshot> {
        if b.status != "active" {
            return Err(missing());
        }
        let impact = links.inspect(self, &b.id).await?;
        let (revision,open)=sqlx::query_as::<_,(Option<i64>,i64)>(
            "SELECT (SELECT revision FROM app.bot_lifecycle_revisions WHERE wid=app.current_wid() AND bot_id=$1),
                    (SELECT count(*) FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1 AND ended_at IS NULL)")
            .bind(&b.id).fetch_one(self.connection()).await.map_err(db_error)?;
        let mut scope = json!({"bot":b.id,"action":action,"target":{"name":b.name,"version":b.version,"revision":revision}});
        if !impact.revision.is_empty() {
            scope["related"] = json!(impact.revision)
        }
        let (status, objective) = if open > 0 {
            sqlx::query_as::<_,(String,String)>("SELECT status,coalesce(to_jsonb(t)->>'objective','') FROM app.tasks t
            WHERE wid=app.current_wid() AND bot_id=$1 AND ended_at IS NULL ORDER BY created_at,id LIMIT 1").bind(&b.id).fetch_one(self.connection()).await.map_err(db_error)?
        } else {
            Default::default()
        };
        Ok(Snapshot {
            revision: hash(&canonical(&scope)),
            scope_revision: revision,
            memories: impact.memories,
            routines: impact.routines,
            blockers: impact.blockers(open, &status, &objective),
            stoppable: (open > 0 || impact.pending > 0) && impact.attachments == 0,
        })
    }
    pub async fn preview_bot(
        &mut self,
        links: &Ports,
        access: &Access,
        action: &str,
        id: &str,
        history: PreviewHistory,
    ) -> Result<Preview> {
        self.lock_workflow().await?;
        if !matches!(action, "delete" | "reset_memory" | "archive") {
            return Err(fail("无效操作"));
        }
        if action == "reset_memory" {
            local(access.platform.is_some())?
        }
        let bot = self.lock_bot(id).await?;
        let s = self.bot_scope(links, &bot, action).await?;
        if history.bot != id || s.scope_revision != history.revision {
            return Err(changed());
        }
        let ticket = Uuid::new_v4().to_string();
        let boot = self.fence().owner_boot();
        sqlx::query("INSERT INTO app.bot_previews(wid,id,bot_id,action,revision,owner_boot,expires_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6)")
        .bind(&ticket).bind(id).bind(action).bind(&s.revision).bind(boot).bind(now()+60000).execute(self.connection()).await.map_err(db_error)?;
        Ok(Preview {
            preview_id: ticket,
            name: bot.name,
            counts: Counts {
                conversations: history.conversations,
                messages: history.messages,
                todos: history.todos,
                memories: s.memories,
                routines: s.routines,
            },
            blocked: !s.blockers.is_empty(),
            blockers: s.blockers,
            stoppable: s.stoppable,
        })
    }
    /// Old clients supply only a version. No separately committed ticket,
    /// no implicit preview and no dependency on other preview-only blockers.
    pub async fn archive_bot(
        &mut self,
        links: &Ports,
        log: &ProtectionLog,
        id: &str,
        data: &Value,
        operation: &str,
    ) -> Result<()> {
        self.lock_workflow().await?;
        let bot = self.lock_bot(id).await?;
        if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.tasks WHERE wid=app.current_wid() AND bot_id=$1 AND ended_at IS NULL)")
            .bind(id).fetch_one(self.connection()).await.map_err(db_error)?{
            return Err(fail("请先停止并核对该助手的未结束工作"));
        }
        if bot.status != "active" || editor_version(data) != Some(bot.version) {
            return Err(fail("助手已变化，请刷新"));
        }
        sqlx::query(
            "INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at,phase)
            VALUES(app.current_wid(),$1,'legacy:'||$1,$2,$3,'done')",
        )
        .bind(operation)
        .bind(id)
        .bind(now())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.archive_locked(links, &bot).await?;
        self.protect_retirement(log, &bot, operation, "archive")
            .await
    }
    // Last operation before commit on both retirement paths. The shared
    // journal seals the event in this same transaction after syncing the file.
    async fn protect_retirement(
        &mut self,
        log: &ProtectionLog,
        bot: &Profile,
        operation: &str,
        action: &str,
    ) -> Result<()> {
        let kind = match action {
            "archive" => ProtectionAction::BotArchive,
            "delete" => ProtectionAction::BotDelete,
            "reset_memory" => ProtectionAction::BotMemoryReset,
            _ => return Err(CoreError::Invalid),
        };
        let version = bot
            .version
            .checked_add(1)
            .filter(|v| *v >= 1)
            .ok_or(CoreError::Invalid)?;
        self.protect_changes(
            log,
            operation,
            vec![Protection::new(kind, &bot.id, version)],
        )
        .await
    }
    async fn archive_locked(&mut self, links: &Ports, bot: &Profile) -> Result<()> {
        links.update(self, &bot.id, Update::Archive).await?;
        sqlx::query("UPDATE app.bots SET status='archived',version=version+1 WHERE wid=app.current_wid() AND id=$1")
            .bind(&bot.id).execute(self.connection()).await.map_err(db_error)?;
        self.bot_change(
            links,
            &bot.id,
            "agent.archive",
            json!({"version":bot.version+1}),
        )
        .await
    }
    pub async fn execute_bot(
        &mut self,
        links: &Ports,
        log: &ProtectionLog,
        request: &str,
        ticket: &str,
        archive_id: Option<&str>,
    ) -> Result<Operation> {
        self.lock_workflow().await?;
        if let Some((previous,owner))=sqlx::query_as::<_,(String,String)>("SELECT preview_id,bot_id FROM app.bot_lifecycle_operations WHERE wid=app.current_wid() AND id=$1")
        .bind(request).fetch_optional(self.connection()).await.map_err(db_error)?{
        if previous!=ticket||archive_id.is_some_and(|id|owner!=id){return Err(error(409,"操作标识已使用"))}
        return self.bot_operation(request,links).await
    }
        let expired = || error(409, "确认已过期，请重新打开菜单");
        let boot = self.fence().owner_boot();
        let (id,action,revision,expires)=sqlx::query_as::<_,(String,String,String,i64)>("SELECT bot_id,action,revision,expires_at FROM app.bot_previews WHERE wid=app.current_wid() AND id=$1 AND owner_boot=$2 FOR UPDATE")
        .bind(ticket).bind(boot).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(expired)?;
        if expires <= now() {
            return Err(expired());
        }
        if archive_id.is_some_and(|bot| action != "archive" || bot != id) {
            return Err(changed());
        }
        let bot = self.lock_bot(&id).await?;
        // A ticket identifies the target. Recheck the actual resource, even
        // when the original HTTP request only carried opaque operation IDs.
        let operation = if archive_id.is_some() {
            Action::Archive
        } else {
            Action::Execute
        };
        let access = links.authorize(self, operation, Some(&id)).await?;
        access.check(operation, "POST", Some(&id))?;
        if action == "reset_memory" {
            local(access.platform.is_some())?
        }
        let current = self.bot_scope(links, &bot, &action).await?;
        if current.revision != revision || !current.blockers.is_empty() {
            return Err(changed());
        }
        if expires <= now() {
            return Err(expired());
        }
        let archive = action == "archive";
        sqlx::query(
            "INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at,phase)
        VALUES(app.current_wid(),$1,$2,$3,$4,$5)",
        )
        .bind(request)
        .bind(ticket)
        .bind(&id)
        .bind(now())
        .bind(if archive { "done" } else { "references" })
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        if archive {
            self.archive_locked(links, &bot).await?;
        } else {
            let replacement = if action == "reset_memory" {
                Some(self.replace_bot(links, &bot).await?)
            } else {
                None
            };
            links
                .update(
                    self,
                    &id,
                    Update::Retire {
                        operation: request,
                        replacement: replacement.as_deref(),
                    },
                )
                .await?;
            sqlx::query("UPDATE app.bots SET status='deleted',version=version+1,memory_epoch=memory_epoch+1 WHERE wid=app.current_wid() AND id=$1")
            .bind(&id).execute(self.connection()).await.map_err(db_error)?;
            if let Some(fresh) = &replacement {
                sqlx::query("UPDATE app.bot_lifecycle_operations SET replacement_id=$2 WHERE wid=app.current_wid() AND id=$1")
                .bind(request).bind(fresh).execute(self.connection()).await.map_err(db_error)?;
            } else {
                sqlx::query(
                    "DELETE FROM app.agent_roles WHERE wid=app.current_wid() AND bot_id=$1",
                )
                .bind(&id)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            }
            self.bot_change(
                links,
                &id,
                &format!("agent.{action}"),
                json!({"operationId":request,"replacement":replacement}),
            )
            .await?;
            self.notify_on_commit(SWEEP);
        }
        sqlx::query("DELETE FROM app.bot_previews WHERE wid=app.current_wid() AND id=$1")
            .bind(ticket)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let result = self.bot_operation(request, links).await?;
        self.protect_retirement(log, &bot, request, &action).await?;
        Ok(result)
    }
    async fn replace_bot(&mut self, links: &Ports, old: &Profile) -> Result<String> {
        let instructions = sqlx::query_scalar::<_, String>(
            "SELECT instructions FROM app.bots WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(&old.id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        // create_bot initializes app.inbox for the replacement bot in this same
        // transaction; never reassign the retired bot's inbox row.
        let id = self
            .create_bot(
                links,
                &json!({"name":old.name,"instructions":instructions}),
                false,
            )
            .await?;
        sqlx::query("UPDATE app.bots b SET model_connection_id=o.model_connection_id,model_id=o.model_id,created_at=o.created_at
        FROM app.bots o WHERE o.wid=app.current_wid() AND b.wid=o.wid AND o.id=$1 AND b.id=$2").bind(&old.id).bind(&id).execute(self.connection()).await.map_err(db_error)?;
        for table in [
            "bot_policies",
            "bot_public_profiles",
            "bot_appearance",
            "agent_model_settings",
            "bot_skills",
            "agent_roles",
            "bot_projects",
        ] {
            sqlx::query(&format!(
                "DELETE FROM app.{table} WHERE wid=app.current_wid() AND bot_id=$1"
            ))
            .bind(&id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            sqlx::query(&format!(
                "UPDATE app.{table} SET bot_id=$2 WHERE wid=app.current_wid() AND bot_id=$1"
            ))
            .bind(&old.id)
            .bind(&id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        Ok(id)
    }
    pub async fn next_cleanup(&mut self) -> Result<Option<Work>> {
        self.lock_workflow().await?;
        let row=sqlx::query_as::<_,(String,String,String,String,i16)>("SELECT id,bot_id,phase,page_cursor,cleanup_step FROM app.bot_lifecycle_operations
      WHERE wid=app.current_wid() AND phase<>'done' AND retry_at<=$1 ORDER BY retry_at,created_at,id LIMIT 1 FOR UPDATE SKIP LOCKED")
        .bind(now()).fetch_optional(self.connection()).await.map_err(db_error)?;
        Ok(row.map(|(id, bot, phase, cursor, step)| Work {
            step,
            id,
            bot,
            phase,
            cursor,
        }))
    }
    /// The page transaction has rolled back. Persist which adapter was
    /// blocked, let later adapters release their references, then retry
    /// from a fresh cursor. CAS protects an already committed page.
    pub async fn retry_cleanup(&mut self, w: &Work) -> Result<()> {
        self.lock_workflow().await?;
        let phase = Phase::parse(&w.phase)?;
        let step = usize::try_from(w.step).map_err(|_| CoreError::Invalid)?;
        let (next, index) = if step + 1 < phase.owners().len() {
            (w.phase.as_str(), w.step + 1)
        } else {
            (phase.next(), 0)
        };
        let end = next == "done";
        sqlx::query("UPDATE app.bot_lifecycle_operations SET
            deferred_steps=array_append(array_remove(deferred_steps,$6),$6),
            phase=$7,cleanup_step=$8,page_cursor='',retry_at=$9
            WHERE wid=app.current_wid() AND id=$1 AND bot_id=$2 AND phase=$3 AND page_cursor=$4 AND cleanup_step=$5")
            .bind(&w.id).bind(&w.bot).bind(&w.phase).bind(&w.cursor).bind(w.step)
            .bind(format!("{}:{}",w.phase,w.step)).bind(if end{"references"}else{next})
            .bind(index).bind(if end{now()+15000}else{0})
            .execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn clean_bot(&mut self, cleaners: &Cleaners, w: &Work) -> Result<()> {
        self.lock_workflow().await?;
        let phase = Phase::parse(&w.phase)?;
        let retired = sqlx::query_scalar::<_, String>(
            "SELECT status FROM app.bots WHERE wid=app.current_wid() AND id=$1 FOR UPDATE",
        )
        .bind(&w.bot)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if retired != "deleted" {
            return Err(CoreError::Conflict);
        }
        sqlx::query("SELECT set_config('app.bot_cleanup_operation',$1,true)")
            .bind(&w.id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let step = usize::try_from(w.step).map_err(|_| CoreError::Invalid)?;
        let owner = phase.owners().get(step).ok_or(CoreError::Invalid)?;
        let page = cleaners
            .0
            .get(owner)
            .ok_or(CoreError::MissingService)?
            .clean(
                self,
                Cleanup {
                    operation: &w.id,
                    bot: &w.bot,
                    phase,
                    cursor: &w.cursor,
                },
            )
            .await?;
        // Immutable input receipts and copy provenance pin physical rows.
        // After D07 has withdrawn content and projections, scrub any anchors
        // still holding text. Repeat only the final page until exhausted.
        if phase == Phase::Messages && page.next.is_none() {
            let erased = sqlx::query(
                "WITH page AS (
                SELECT wid,id FROM app.message WHERE wid=app.current_wid() AND bot_id=$1
                 AND (deleted_ms IS NULL OR content<>'[已遗忘]') ORDER BY seq LIMIT 256 FOR UPDATE)
                UPDATE app.message m SET content='[已遗忘]', deleted_ms=coalesce(m.deleted_ms,$2)
                FROM page WHERE (m.wid,m.id)=(page.wid,page.id)",
            )
            .bind(&w.bot)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
            if erased == 256 {
                return Ok(());
            }
        }
        let (next, cursor, next_step) = match page.next {
            Some(cursor) if cursor == w.cursor => return Err(CoreError::Conflict),
            Some(cursor) => (w.phase.as_str(), cursor, w.step),
            None if step + 1 < phase.owners().len() => {
                (w.phase.as_str(), String::new(), w.step + 1)
            }
            None => (phase.next(), String::new(), 0),
        };
        let marker = format!("{}:{}", w.phase, w.step);
        let restart=next=="done" && sqlx::query_scalar::<_,bool>(
            "SELECT cardinality(array_remove(deferred_steps,$2))>0 FROM app.bot_lifecycle_operations
                WHERE wid=app.current_wid() AND id=$1")
            .bind(&w.id).bind(&marker).fetch_one(self.connection()).await.map_err(db_error)?;
        if next == "done" && !restart {
            for handler in cleaners.0.values() {
                if !handler.verify(self, &w.id, &w.bot).await? {
                    return Err(CoreError::Conflict);
                }
            }
            self.finish_bot(&w.bot, &w.id).await?;
        }
        let n=sqlx::query("UPDATE app.bot_lifecycle_operations SET phase=$4,page_cursor=$5,retry_at=$8,cleanup_step=$6,
            deferred_steps=CASE WHEN $5='' THEN array_remove(deferred_steps,$9) ELSE deferred_steps END WHERE wid=app.current_wid() AND id=$1 AND phase=$2 AND page_cursor=$3 AND cleanup_step=$7")
        .bind(&w.id).bind(&w.phase).bind(&w.cursor).bind(if restart{"references"}else{next}).bind(cursor).bind(next_step).bind(w.step)
        .bind(if restart{now()+15_000}else{0}).bind(marker).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    async fn finish_bot(&mut self, bot: &str, operation: &str) -> Result<()> {
        // Never report completion if an adapter advanced without draining its
        // visible messages or a new task raced the retirement barrier.
        let blocked = sqlx::query_scalar::<_, bool>(CLEANUP_REMAINS)
            .bind(bot)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        if blocked {
            return Err(CoreError::Conflict);
        }
        let old=sqlx::query_scalar::<_,String>("DELETE FROM app.bot_appearance WHERE wid=app.current_wid() AND bot_id=$1 RETURNING appearance_json")
        .bind(bot).fetch_optional(self.connection()).await.map_err(db_error)?;
        for table in [
            "bot_skills",
            "bot_projects",
            "bot_policies",
            "bot_public_profiles",
            "agent_model_settings",
        ] {
            sqlx::query(&format!(
                "DELETE FROM app.{table} WHERE wid=app.current_wid() AND bot_id=$1"
            ))
            .bind(bot)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        if let Some(value) = old.and_then(|s| serde_json::from_str(&s).ok())
            && let Some(id) = custom(&value)
        {
            self.drop_avatar(id, Some(operation)).await?;
        }
        sqlx::query("UPDATE app.bots SET name='',instructions='',model_connection_id=NULL,model_id=NULL WHERE wid=app.current_wid() AND id=$1 AND status='deleted'")
        .bind(bot).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
impl<M: Send> PgTx<M> {
    pub async fn bot_cleanup_due(&mut self) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.bot_lifecycle_operations
            WHERE wid=app.current_wid() AND phase<>'done' AND retry_at<=$1)",
        )
        .bind(now())
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn bot_operation(
        &mut self,
        request: &str,
        attachments: &dyn AttachmentStatus<Self>,
    ) -> Result<Operation> {
        let (bot,replacement_id,phase,retry,pending,failed)=sqlx::query_as::<_,(String,Option<String>,String,i64,bool,bool)>(
        "SELECT bot_id,replacement_id,phase,retry_at,
         EXISTS(SELECT FROM app.bot_lifecycle_objects WHERE wid=o.wid AND operation_id=o.id),
         cardinality(o.deferred_steps)>0 OR EXISTS(SELECT FROM app.bot_lifecycle_objects WHERE wid=o.wid AND operation_id=o.id AND enqueue_at>0)
         OR EXISTS(SELECT FROM app.bot_lifecycle_objects waiting
          JOIN app.bot_object_cleanup c USING(wid,object_key) JOIN app.outbox x ON x.wid=c.wid AND x.effect_key=c.effect_key
          WHERE waiting.wid=o.wid AND waiting.operation_id=o.id AND (x.state IN ('unknown','failed') OR x.state='ready' AND (x.attempts>0 OR c.checks>0)))
        FROM app.bot_lifecycle_operations o WHERE wid=app.current_wid() AND id=$1")
        .bind(request).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(||error(404,"操作不存在"))?;
        let files = attachments.attachment_status(self, request, &bot).await?;
        let status = if phase == "done" && !pending && files == AttachmentState::Complete {
            "completed"
        } else if retry != 0 || failed || files == AttachmentState::NeedsRetry {
            "needs_retry"
        } else {
            "cleaning"
        };
        Ok(Operation {
            operation_id: request.into(),
            replacement_id,
            status,
        })
    }
}

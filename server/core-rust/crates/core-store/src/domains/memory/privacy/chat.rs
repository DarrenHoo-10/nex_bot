//! D07 owns both the immediate chat fence and physical deletion. Only
//! immutable identifiers cross the boundary. Do not reselect a live chat
//! on a retry or count a still-running D07 job as a failed D27 page.
use super::steps::STEPS;
use super::*;

// D07 posts one Change::RevokeMessages callback per 64 messages. Retain
// each page's exact receipt and idempotency key, but flush them in one SQL
// statement before returning to the caller. This scope is limited to the
// borrowed writer and the current future. It cannot cross a task boundary.
#[derive(Default)]
struct Reviews {
    writer: usize,
    keys: Vec<String>,
    bots: Vec<String>,
    messages: Vec<String>,
}
tokio::task_local! {
    static REVIEWS: std::cell::RefCell<Reviews>;
}

impl PgWrite {
    pub(in crate::domains::memory) fn batch_memory_review(
        &self,
        key: &str,
        bot: &str,
        messages: &str,
    ) -> bool {
        REVIEWS
            .try_with(|pending| {
                let mut batch = pending.borrow_mut();
                if batch.writer != std::ptr::from_ref(self).addr() {
                    return false;
                }
                batch.keys.push(key.to_owned());
                batch.bots.push(bot.to_owned());
                batch.messages.push(messages.to_owned());
                true
            })
            .unwrap_or(false)
    }
}

impl ForgetChat for PgWrite {
    type Chat = Services;
    fn withdraw<'a>(
        &'a mut self,
        scope: ChatScope<'a>,
        chat: Option<&'a Services>,
    ) -> Reply<'a, Option<String>> {
        Box::pin(async move {
            let chat = chat.ok_or(CoreError::MissingService)?;
            let reviews = Reviews {
                writer: std::ptr::from_ref(&*self).addr(),
                ..Default::default()
            };
            let (result, batch) = REVIEWS
                .scope(std::cell::RefCell::new(reviews), async {
                    let result = self
                        .revoke_chat(scope.bot, scope.messages, false, chat)
                        .await?;
                    Ok::<_, CoreError>((result, REVIEWS.with(|buffer| buffer.take())))
                })
                .await?;
            if !batch.keys.is_empty() {
                exec!(self,"INSERT INTO app.message_deletion_jobs(wid,id,bot_id,message_ids,created_at)
                 SELECT app.current_wid(),key,bot,ids,$4 FROM unnest($1::text[],$2::text[],$3::text[]) pages(key,bot,ids)
                 ON CONFLICT DO NOTHING",&batch.keys,&batch.bots,&batch.messages,now());
                self.notify_on_commit("memory.due");
            }
            if result["ok"] != true {
                return Err(CoreError::Conflict);
            }
            Ok(result
                .get("jobId")
                .and_then(Value::as_str)
                .map(str::to_owned))
        })
    }
}

impl PgWrite {
    /// Must run while inserting the rule, before the caller commits. A
    /// failed withdrawal aborts the caller's entire transaction. Keep
    /// task-only scopes explicit so missing coverage cannot look complete.
    pub(super) async fn bind_forget_chat(
        &mut self,
        key: &str,
        chat: Option<&Services>,
        hooks: Option<&Erasers>,
    ) -> Result<()> {
        type Group = (String, Vec<String>, Vec<String>, Vec<String>);
        let groups:Vec<Group>=sqlx::query_as("WITH targets AS MATERIALIZED (
                SELECT kind,target_id FROM app.memory_pending_targets WHERE wid=app.current_wid()
                AND rule_id=$1 AND kind IN ('tasks','messages','bots','conversations')
            ), selected AS MATERIALIZED (
                SELECT t.bot_id,t.id FROM app.tasks t WHERE t.wid=app.current_wid()
                AND t.id IN (SELECT target_id FROM targets WHERE kind='tasks')
            ), messages AS (
                SELECT m.bot_id,m.id FROM app.message m JOIN targets p ON p.kind='messages' AND p.target_id=m.id
                WHERE m.wid=app.current_wid() AND m.deleted_ms IS NULL AND m.content IS DISTINCT FROM '[已遗忘]'
                UNION
                -- One live seed per task suffices. D07 expands it to all
                -- task messages and copies before publishing its fence.
                SELECT seed.bot_id,seed.id FROM selected t CROSS JOIN LATERAL (
                  SELECT m.bot_id,m.id FROM app.message m
                  WHERE m.wid=app.current_wid() AND m.task_id=t.id AND m.deleted_ms IS NULL
                    AND m.content IS DISTINCT FROM '[已遗忘]' ORDER BY m.id LIMIT 1
                ) seed
            ), targets_by_bot AS (
                SELECT bot_id,array_agg(id ORDER BY id) tasks FROM selected GROUP BY bot_id
            ), messages_by_bot AS (
                SELECT bot_id,array_agg(id ORDER BY id) ids FROM messages GROUP BY bot_id
            ), sessions AS (
                SELECT c.bot_id,c.id FROM app.conversations c JOIN targets p ON c.id=p.target_id AND p.kind='conversations'
                 WHERE c.wid=app.current_wid()
                UNION SELECT h.bot_id,h.conversation_id FROM app.conversation_handovers h JOIN targets p ON p.kind='bots' AND h.bot_id=p.target_id
                 WHERE h.wid=app.current_wid()
                UNION SELECT c.bot_id,c.conversation_id FROM app.context_checkpoints c JOIN targets p ON p.kind='bots' AND c.bot_id=p.target_id
                 WHERE c.wid=app.current_wid()
            ), sessions_by_bot AS (
                SELECT bot_id,array_agg(id ORDER BY id) chats FROM sessions GROUP BY bot_id
            ) SELECT bot_id,coalesce(ids,'{}'),coalesce(tasks,'{}'),coalesce(chats,'{}')
              FROM targets_by_bot FULL JOIN messages_by_bot USING(bot_id) FULL JOIN sessions_by_bot USING(bot_id) ORDER BY bot_id")
            .bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        let mut jobs = Vec::new();
        for (bot, messages, tasks, conversations) in groups {
            let scope = ChatScope {
                bot: &bot,
                messages: &messages,
                tasks: &tasks,
                conversations: &conversations,
            };
            if let Some(job) = hooks
                .ok_or(CoreError::MissingService)?
                .revoke_chat(self, scope, chat)
                .await?
            {
                if !val!(
                    self,
                    "SELECT EXISTS(SELECT FROM app.message_deletion_jobs WHERE wid=app.current_wid() AND id=$1 AND bot_id=$2)",
                    &job,
                    &bot
                ) {
                    return Err(CoreError::Conflict);
                }
                jobs.push(job);
            } else if !messages.is_empty() {
                return Err(CoreError::Conflict);
            }
            // D07 removes handovers and obsolete context in the same
            // transaction. A message-free legacy session may require
            // the provider's task/session adapter, not a successful no-op.
            if !conversations.is_empty()
                && val!(
                    self,
                    "SELECT EXISTS(SELECT FROM app.conversation_handovers
                WHERE conversation_id=ANY($1)) OR EXISTS(SELECT FROM app.context_checkpoints
                WHERE conversation_id=ANY($1))",
                    &conversations
                )
            {
                return Err(CoreError::MissingService);
            }
            // A task with no surviving message is not necessarily covered
            // by the message-based D07 entry point. Fail closed in that case.
            if !tasks.is_empty() && val!(self,"SELECT EXISTS(SELECT FROM unnest($1::text[]) t(id) WHERE NOT EXISTS(
                SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=app.current_wid() AND f.task_id=t.id))",&tasks) {
                return Err(CoreError::MissingService);
            }
        }
        exec!(
            self,
            "UPDATE app.memory_forget_rules SET chat_bound=true, chat_jobs=chat_jobs||$2::text[] WHERE id=$1",
            key,
            &jobs
        );
        // Only the small projections belong in this transaction. Any tail
        // stays at the head of STEPS and is verified again before release.
        let mut remaining = 64;
        for step in STEPS.iter().take_while(|step| step.name != "task_recall") {
            if remaining == 0 {
                break;
            }
            let (count, _) = step.run(self, key, "", remaining).await?;
            remaining -= count;
        }
        Ok(())
    }

    pub(super) async fn chat_outstanding(&mut self, key: &str) -> Result<bool> {
        let (missing, pending): (bool, bool) = sqlx::query_as(
            "SELECT count(*)<>count(j.id), count(*)<>count(j.completed_at)
            FROM app.memory_forget_rules f CROSS JOIN LATERAL unnest(f.chat_jobs) x(id)
            LEFT JOIN app.message_deletion_jobs j ON j.wid=f.wid AND j.id=x.id WHERE f.id=$1",
        )
        .bind(key)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        // A missing receipt is not pending work. Enter visible retry
        // rather than suppressing the rule forever or reissuing deletion.
        if missing {
            return Err(CoreError::Conflict);
        }
        Ok(pending)
    }
}

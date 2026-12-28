//! Privacy-checked reads and synchronous purge helpers for `app.feishu_chat_history`.
//!
//! `feishu_chat_history` caches both unrouted group messages (which have no local
//! conversation/task/message) and routed inbound/outbound Feishu messages. Whenever
//! a cached entry maps to a local receipt (`personal_feishu_messages`,
//! `feishu_delivery_parts`, or `feishu_task_actions`) by `(wid, app_id, chat_id, message_id)`,
//! read paths verify the local conversation, task, and message are still visible, and
//! privacy deletions/revocations/forgetting purge matching cache entries synchronously
//! before local source rows can disappear.
use super::*;

macro_rules! visible_history_filter {
    () => {
        "AND NOT EXISTS (
            SELECT FROM app.personal_feishu_messages m
            WHERE (m.wid, m.app_id, m.chat_id, m.message_id) = (h.wid, h.app_id, h.chat_id, h.message_id)
              AND (
                  (m.conversation_id IS NOT NULL AND (
                      EXISTS (SELECT FROM app.conversations c WHERE (c.wid, c.id) = (m.wid, m.conversation_id) AND c.status = 'deleted')
                      OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = m.wid AND e.kind = 'closed' AND m.conversation_id = ANY(e.ids))
                  ))
                  OR (m.task_id IS NOT NULL AND (
                      EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid, f.task_id) = (m.wid, m.task_id))
                      OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = m.wid AND e.kind = 'task' AND m.task_id = ANY(e.ids))
                  ))
                  OR (m.client_id IS NOT NULL AND (
                      EXISTS (
                          SELECT FROM app.agent_topic_inputs ati
                          WHERE (ati.wid, ati.client_id) = (m.wid, m.client_id)
                            AND (
                                ati.status = 'cancelled'
                                OR ati.content IN ('[已遗忘]', '[已替换]')
                                OR EXISTS (SELECT FROM app.conversations c WHERE (c.wid, c.id) = (ati.wid, ati.conversation_id) AND c.status = 'deleted')
                                OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = ati.wid AND e.kind = 'closed' AND ati.conversation_id = ANY(e.ids))
                                OR (ati.task_id IS NOT NULL AND (
                                    EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid, f.task_id) = (ati.wid, ati.task_id))
                                    OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = ati.wid AND e.kind = 'task' AND ati.task_id = ANY(e.ids))
                                ))
                                OR EXISTS (
                                    SELECT FROM app.message msg
                                    WHERE (msg.wid, msg.id) = (ati.wid, ati.message_id)
                                      AND (
                                          msg.deleted_ms IS NOT NULL
                                          OR msg.content IN ('[已遗忘]', '[已替换]')
                                          OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = msg.wid AND e.kind = 'message' AND msg.id = ANY(e.ids))
                                      )
                                )
                            )
                      )
                      OR EXISTS (
                          SELECT FROM app.message msg
                          WHERE msg.wid = m.wid
                            AND msg.source_key = 'agent-input:' || msg.bot_id || ':' || m.client_id
                            AND (
                                msg.deleted_ms IS NOT NULL
                                OR msg.content IN ('[已遗忘]', '[已替换]')
                                OR (msg.conversation_id IS NOT NULL AND (
                                    EXISTS (SELECT FROM app.conversations c WHERE (c.wid, c.id) = (msg.wid, msg.conversation_id) AND c.status = 'deleted')
                                    OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = msg.wid AND e.kind = 'closed' AND msg.conversation_id = ANY(e.ids))
                                ))
                                OR (msg.task_id IS NOT NULL AND (
                                    EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid, f.task_id) = (msg.wid, msg.task_id))
                                    OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = msg.wid AND e.kind = 'task' AND msg.task_id = ANY(e.ids))
                                ))
                                OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = msg.wid AND e.kind = 'message' AND msg.id = ANY(e.ids))
                            )
                      )
                  ))
              )
        )
        AND NOT EXISTS (
            SELECT FROM app.feishu_delivery_parts p
            WHERE p.message_id IS NOT NULL
              AND (p.wid, p.app_id, p.chat_id, p.message_id) = (h.wid, h.app_id, h.chat_id, h.message_id)
              AND (
                  EXISTS (SELECT FROM app.conversations c WHERE (c.wid, c.id) = (p.wid, p.conversation_id) AND c.status = 'deleted')
                  OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = p.wid AND e.kind = 'closed' AND p.conversation_id = ANY(e.ids))
                  OR (
                      (p.source_key LIKE 'reply:%' OR p.source_key LIKE 'feishu-private-error:%')
                      AND EXISTS (
                          SELECT FROM app.message msg
                          WHERE msg.wid = p.wid
                            AND msg.source_key = CASE
                                WHEN p.source_key LIKE 'reply:%' THEN substring(p.source_key FROM 7)
                                ELSE substring(p.source_key FROM 22)
                            END
                            AND (
                                msg.deleted_ms IS NOT NULL
                                OR msg.content IN ('[已遗忘]', '[已替换]')
                                OR (msg.conversation_id IS NOT NULL AND (
                                    EXISTS (SELECT FROM app.conversations c WHERE (c.wid, c.id) = (msg.wid, msg.conversation_id) AND c.status = 'deleted')
                                    OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = msg.wid AND e.kind = 'closed' AND msg.conversation_id = ANY(e.ids))
                                ))
                                OR (msg.task_id IS NOT NULL AND (
                                    EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid, f.task_id) = (msg.wid, msg.task_id))
                                    OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = msg.wid AND e.kind = 'task' AND msg.task_id = ANY(e.ids))
                                ))
                                OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = msg.wid AND e.kind = 'message' AND msg.id = ANY(e.ids))
                            )
                      )
                  )
                  OR (
                      p.source_key LIKE 'tool:%'
                      AND (
                          EXISTS (
                              SELECT FROM app.feishu_task_actions a
                              WHERE a.wid = p.wid AND a.id = substring(p.source_key FROM 6)
                                AND (
                                    EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid, f.task_id) = (a.wid, a.task_id))
                                    OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = a.wid AND e.kind = 'task' AND a.task_id = ANY(e.ids))
                                )
                          )
                          OR EXISTS (
                              SELECT FROM app.tool_calls tc
                              WHERE tc.wid = p.wid AND tc.id = substring(p.source_key FROM 6)
                                AND (
                                    EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid, f.task_id) = (tc.wid, tc.task_id))
                                    OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = tc.wid AND e.kind = 'task' AND tc.task_id = ANY(e.ids))
                                    OR EXISTS (SELECT FROM app.conversations c WHERE (c.wid, c.id) = (tc.wid, tc.conversation_id) AND c.status = 'deleted')
                                    OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = tc.wid AND e.kind = 'closed' AND tc.conversation_id = ANY(e.ids))
                                )
                          )
                      )
                  )
              )
        )
        AND NOT EXISTS (
            SELECT FROM app.feishu_task_actions a
            WHERE a.message_id IS NOT NULL
              AND (a.wid, a.app_id, a.chat_id, a.message_id) = (h.wid, h.app_id, h.chat_id, h.message_id)
              AND (
                  EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid, f.task_id) = (a.wid, a.task_id))
                  OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = a.wid AND e.kind = 'task' AND a.task_id = ANY(e.ids))
                  OR EXISTS (
                      SELECT FROM app.tasks t
                      WHERE (t.wid, t.id) = (a.wid, a.task_id)
                        AND (
                            EXISTS (SELECT FROM app.conversations c WHERE (c.wid, c.id) = (t.wid, t.conversation_id) AND c.status = 'deleted')
                            OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = t.wid AND e.kind = 'closed' AND t.conversation_id = ANY(e.ids))
                        )
                  )
              )
        )"
    };
}

pub(in crate::domains) type FeishuPromptHistoryRow =
    (String, String, String, i64, String, String, Option<String>);

impl<M: Send> PgTx<M> {
    /// Returns recent visible Feishu chat history for model prompt construction
    /// (`feishuMessage.recentMessages`), excluding entries whose local topic,
    /// task, or message has been deleted, revoked, forgotten, or queued for erasure.
    pub(in crate::domains) async fn feishu_visible_prompt_history(
        &mut self,
        app_id: &str,
        chat_id: &str,
        exclude_message_id: &str,
        limit: i64,
    ) -> Result<Vec<FeishuPromptHistoryRow>> {
        let w = self.context().wid();
        sqlx::query_as(concat!(
            "SELECT h.message_id, h.sender_name, h.sender_open_id, h.is_bot, h.msg_type, h.text_content, h.parent_id
             FROM app.feishu_chat_history h
             WHERE h.wid = $1 AND h.app_id = $2 AND h.chat_id = $3 AND h.message_id <> $4 ",
            visible_history_filter!(),
            " ORDER BY h.created_at DESC, h.legacy_seq DESC
              LIMIT $5"
        ))
        .bind(w)
        .bind(app_id)
        .bind(chat_id)
        .bind(exclude_message_id)
        .bind(limit)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }

    /// Returns recent visible Feishu chat history for Jev interaction judgment
    /// (`feishu_judge_input`), applying the same local visibility boundary as
    /// model prompt construction.
    pub(super) async fn feishu_visible_judge_history(
        &mut self,
        app_id: &str,
        chat_id: &str,
        exclude_message_id: &str,
        limit: i64,
    ) -> Result<Vec<Value>> {
        let w = self.context().wid();
        Ok(list!(
            self,
            concat!(
                "SELECT jsonb_build_object('sender',h.sender_name,'is_assistant',h.is_bot=1,'text',h.text_content,'mentions',h.mentions_json::jsonb,'has_image',h.image_key IS NOT NULL)
                 FROM app.feishu_chat_history h
                 WHERE h.wid=$1 AND h.app_id=$2 AND h.chat_id=$3 AND h.message_id<>$4 ",
                visible_history_filter!(),
                " ORDER BY h.created_at DESC,h.legacy_seq DESC LIMIT $5"
            ),
            w,
            app_id,
            chat_id,
            exclude_message_id,
            limit
        ))
    }

    /// Guards outbound `record_feishu_delivery` writes to `app.feishu_chat_history`
    /// so a late delivery settlement cannot re-populate cached text for a topic,
    /// task, or message that was already deleted, revoked, or forgotten.
    pub(super) async fn feishu_delivery_history_visible(&mut self, p: &Part) -> Result<bool> {
        let w = self.context().wid();
        let hidden: bool = val!(
            self,
            "SELECT
                EXISTS (SELECT FROM app.conversations c WHERE (c.wid, c.id) = ($1, $2) AND c.status = 'deleted')
                OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = $1 AND e.kind = 'closed' AND $2 = ANY(e.ids))
                OR (
                    ($3 LIKE 'reply:%' OR $3 LIKE 'feishu-private-error:%')
                    AND EXISTS (
                        SELECT FROM app.message msg
                        WHERE msg.wid = $1
                          AND msg.source_key = CASE
                              WHEN $3 LIKE 'reply:%' THEN substring($3 FROM 7)
                              ELSE substring($3 FROM 22)
                          END
                          AND (
                              msg.deleted_ms IS NOT NULL
                              OR msg.content IN ('[已遗忘]', '[已替换]')
                              OR (msg.conversation_id IS NOT NULL AND (
                                  EXISTS (SELECT FROM app.conversations c WHERE (c.wid, c.id) = (msg.wid, msg.conversation_id) AND c.status = 'deleted')
                                  OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = msg.wid AND e.kind = 'closed' AND msg.conversation_id = ANY(e.ids))
                              ))
                              OR (msg.task_id IS NOT NULL AND (
                                  EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid, f.task_id) = (msg.wid, msg.task_id))
                                  OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = msg.wid AND e.kind = 'task' AND msg.task_id = ANY(e.ids))
                              ))
                              OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = msg.wid AND e.kind = 'message' AND msg.id = ANY(e.ids))
                          )
                    )
                )
                OR (
                    $3 LIKE 'tool:%'
                    AND (
                        EXISTS (
                            SELECT FROM app.feishu_task_actions a
                            WHERE a.wid = $1 AND a.id = substring($3 FROM 6)
                              AND (
                                  EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid, f.task_id) = (a.wid, a.task_id))
                                  OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = a.wid AND e.kind = 'task' AND a.task_id = ANY(e.ids))
                              )
                        )
                        OR EXISTS (
                            SELECT FROM app.tool_calls tc
                            WHERE tc.wid = $1 AND tc.id = substring($3 FROM 6)
                              AND (
                                  EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid, f.task_id) = (tc.wid, tc.task_id))
                                  OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = tc.wid AND e.kind = 'task' AND tc.task_id = ANY(e.ids))
                                  OR EXISTS (SELECT FROM app.conversations c WHERE (c.wid, c.id) = (tc.wid, tc.conversation_id) AND c.status = 'deleted')
                                  OR EXISTS (SELECT FROM app.chat_erase_batch e WHERE e.wid = tc.wid AND e.kind = 'closed' AND tc.conversation_id = ANY(e.ids))
                              )
                        )
                    )
                )",
            w,
            &p.conversation_id,
            &p.source_key
        );
        Ok(!hidden)
    }
}

impl PgWrite {
    /// Synchronously removes `app.feishu_chat_history` cache rows linked to the
    /// affected conversations, tasks, or messages while local source links are
    /// still intact. Scoped strictly by `(wid, app_id, chat_id, message_id)` so
    /// unrouted group history and unrelated apps/chats are preserved.
    pub(in crate::domains) async fn purge_feishu_chat_history(
        &mut self,
        conversations: &[String],
        tasks: &[String],
        messages: &[String],
    ) -> Result<()> {
        if conversations.is_empty() && tasks.is_empty() && messages.is_empty() {
            return Ok(());
        }
        let w = self.context().wid();
        exec!(
            self,
            "DELETE FROM app.feishu_chat_history h
             WHERE h.wid = $1
               AND (
                   EXISTS (
                       SELECT FROM app.personal_feishu_messages m
                       WHERE (m.wid, m.app_id, m.chat_id, m.message_id) = (h.wid, h.app_id, h.chat_id, h.message_id)
                         AND (
                             (m.conversation_id IS NOT NULL AND m.conversation_id = ANY($2))
                             OR (m.task_id IS NOT NULL AND m.task_id = ANY($3))
                             OR (m.client_id IS NOT NULL AND (
                                 EXISTS (
                                     SELECT FROM app.agent_topic_inputs ati
                                     WHERE (ati.wid, ati.client_id) = (m.wid, m.client_id)
                                       AND (
                                           ati.conversation_id = ANY($2)
                                           OR (ati.task_id IS NOT NULL AND ati.task_id = ANY($3))
                                           OR ati.message_id = ANY($4)
                                       )
                                 )
                                 OR EXISTS (
                                     SELECT FROM app.message msg
                                     WHERE msg.wid = m.wid
                                       AND msg.id = ANY($4)
                                       AND msg.source_key = 'agent-input:' || msg.bot_id || ':' || m.client_id
                                 )
                             ))
                         )
                   )
                   OR EXISTS (
                       SELECT FROM app.feishu_delivery_parts p
                       WHERE p.message_id IS NOT NULL
                         AND (p.wid, p.app_id, p.chat_id, p.message_id) = (h.wid, h.app_id, h.chat_id, h.message_id)
                         AND (
                             p.conversation_id = ANY($2)
                             OR (
                                 (p.source_key LIKE 'reply:%' OR p.source_key LIKE 'feishu-private-error:%')
                                 AND EXISTS (
                                     SELECT FROM app.message msg
                                     WHERE msg.wid = p.wid
                                       AND msg.id = ANY($4)
                                       AND msg.source_key = CASE
                                           WHEN p.source_key LIKE 'reply:%' THEN substring(p.source_key FROM 7)
                                           ELSE substring(p.source_key FROM 22)
                                       END
                                 )
                             )
                             OR (
                                 p.source_key LIKE 'tool:%'
                                 AND (
                                     EXISTS (
                                         SELECT FROM app.feishu_task_actions a
                                         WHERE a.wid = p.wid AND a.id = substring(p.source_key FROM 6)
                                           AND a.task_id = ANY($3)
                                     )
                                     OR EXISTS (
                                         SELECT FROM app.tool_calls tc
                                         WHERE tc.wid = p.wid AND tc.id = substring(p.source_key FROM 6)
                                           AND (tc.task_id = ANY($3) OR tc.conversation_id = ANY($2))
                                     )
                                 )
                             )
                         )
                   )
                   OR EXISTS (
                       SELECT FROM app.feishu_task_actions a
                       WHERE a.message_id IS NOT NULL
                         AND (a.wid, a.app_id, a.chat_id, a.message_id) = (h.wid, h.app_id, h.chat_id, h.message_id)
                         AND a.task_id = ANY($3)
                   )
               )",
            w,
            conversations,
            tasks,
            messages
        );
        Ok(())
    }
}

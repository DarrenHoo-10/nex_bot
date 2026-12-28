//! D07 evidence for memory tools. Select the projected branch before
//! hydrating an event, even for an exact ID or a rule's source reference.
use super::*;
use core_domain::domains::memory::{error, now, string, validate_content};

impl PgWrite {
    async fn tool_entry(
        &mut self,
        bot: &str,
        id: &str,
        conversation: Option<&str>,
        public: bool,
    ) -> Result<Option<(String, bool, String)>> {
        let scope: Option<history::EntryScope> =
            get!(self, include_str!("history_entry.sql"), id, bot);
        let Some(scope) = scope else { return Ok(None) };
        if conversation.is_some_and(|c| c != scope.0) {
            return Ok(None);
        }
        let allowed:bool=val!(self,"SELECT
          (NOT $3 OR EXISTS(SELECT FROM app.agent_topics t WHERE t.audience='public' AND t.conversation_id=coalesce(
            (SELECT root_conversation_id FROM app.agent_topic_children WHERE conversation_id=$1),$1)))
          AND NOT EXISTS(SELECT FROM app.chat_provenance p WHERE p.conversation_id=$1 AND p.event_id=$2
              AND (EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=p.task_id)
                OR EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=p.task_id)))",
            &scope.0,id,public);
        if !allowed {
            return Ok(None);
        }
        let conv = scope.0.clone();
        Ok(self
            .projected_entry(scope, id)
            .await?
            .map(|(text, user)| (text, user, conv)))
    }
    pub async fn memory_entry(
        &mut self,
        bot: &str,
        id: &str,
        task: &str,
        public: bool,
        offset: Option<u64>,
        limit: Option<u64>,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        let Some((body, _, conv)) = self.tool_entry(bot, id, None, public).await? else {
            return Ok(json!([]));
        };
        // The projected event can come from an earlier task. Track the
        // original dependency, not every message ever seen by this bot.
        exec!(
            self,
            "INSERT INTO app.memory_task_dependencies
            SELECT DISTINCT p.wid,$1,p.task_id FROM app.chat_provenance p
              WHERE p.wid=app.current_wid() AND p.event_id=$2 AND p.conversation_id=$3
              AND p.task_id<>$1 ON CONFLICT DO NOTHING",
            task,
            id,
            &conv
        );
        // A legacy notice may have an original message but no task.
        let refs:Vec<String>=sqlx::query_scalar("SELECT m.id FROM app.session_event e JOIN app.chat_visible m
            ON m.id IN (e.source_ref,substring(e.source_ref FROM '^message:(.+)$'))
            WHERE e.wid=app.current_wid() AND e.conversation_id=$1 AND e.event_id=$2 AND m.bot_id=$3")
            .bind(&conv).bind(id).bind(bot).fetch_all(self.connection()).await.map_err(db_error)?;
        self.memory_tool_evidence(task, &refs).await?;
        if offset.is_none() && limit.is_none() {
            return Ok(json!([{"id":id,"content":body}]));
        }
        let offset = offset.unwrap_or(0);
        let limit = limit.unwrap_or(12000);
        if !(1..=100000).contains(&limit) {
            return Err(error("原文分页 limit 须为 1 至 100000"));
        }
        let total = body.encode_utf16().count() as u64;
        if offset > total {
            return Err(error("原文分页 offset 超出范围"));
        }
        let end = total.min(offset + limit);
        let text = String::from_utf16_lossy(
            &body
                .encode_utf16()
                .skip(offset as usize)
                .take(limit as usize)
                .collect::<Vec<_>>(),
        );
        Ok(
            json!([{"id":id,"content":text,"page":{"offset":offset,"length":end-offset,"totalChars":total,"nextOffset":(end<total).then_some(end)}}]),
        )
    }

    pub async fn memory_user_quote(&mut self, bot: &str, task: &str, quote: &str) -> Result<()> {
        self.lock_workflow().await?;
        let needle = quote.split_whitespace().collect::<Vec<_>>().join(" ");
        if needle.is_empty() || needle.encode_utf16().count() > 1000 {
            return Err(error("请附本次用户原话 quote"));
        }
        let valid:bool=val!(self,"SELECT EXISTS(SELECT FROM app.chat_visible m
          JOIN app.agent_task_links l ON l.bot_id=m.bot_id AND l.task_id=m.task_id AND l.origin='owner'
          JOIN app.tasks t ON t.id=m.task_id AND t.bot_id=m.bot_id AND t.conversation_id=m.conversation_id
          WHERE m.task_id=$1 AND m.bot_id=$2 AND m.role='user' AND m.kind='message' AND m.sender_bot_id IS NULL AND m.content NOT IN ('[已遗忘]','[已替换]')
          AND t.ended_at IS NULL AND strpos(regexp_replace(m.content,'[[:space:]]+',' ','g'),$3)>0
          AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='messages' AND target_id=m.id)
          AND NOT EXISTS(SELECT FROM app.memory_pending_reviews WHERE message_ids::jsonb ? m.id))",task,bot,needle);
        if !valid {
            return Err(error("quote 必须是本次用户消息中的原话"));
        }
        Ok(())
    }

    async fn note_source(
        &mut self,
        bot: &str,
        conv: &str,
        kind: &str,
        v: &Value,
    ) -> Result<Option<String>> {
        if !v.is_null() && !v.is_string() {
            return Err(error("source 须为字符串"));
        }
        let s = v.as_str().unwrap_or_default().trim();
        if s.encode_utf16().count() > 200 {
            return Err(error("source 长度不能超过 200 字"));
        }
        if kind == "rule" {
            let valid = if let Some(id) = s.strip_prefix("message:") {
                val!(self,"SELECT EXISTS(SELECT FROM app.chat_visible m WHERE m.bot_id=$1 AND m.conversation_id=$2 AND m.id=$3
                    AND role='user' AND sender_bot_id IS NULL AND content NOT IN ('[已遗忘]','[已替换]') AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=m.task_id)
                    AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='messages' AND target_id=m.id)
                    AND NOT EXISTS(SELECT FROM app.memory_pending_reviews WHERE message_ids::jsonb ? m.id))",bot,conv,id)
            } else if let Some(id) = s.strip_prefix("entry:") {
                self.tool_entry(bot, id, Some(conv), false)
                    .await?
                    .is_some_and(|(text, user, _)| {
                        user && !text.trim().is_empty() && text != "[已遗忘]"
                    })
            } else {
                return Err(error(
                    "rule 条目必须提供本会话真实用户消息的出处 source（message:<id> 或 entry:<id>）",
                ));
            };
            if !valid {
                return Err(error("出处不存在、不是本会话的用户消息或已遗忘"));
            }
        }
        Ok((!s.is_empty()).then(|| s.to_owned()))
    }

    pub async fn memory_context_changes(
        &mut self,
        bot: &str,
        task: &str,
        changes: &Value,
        can_mutate_rule: bool,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        let (conv,): (String,)=get!(self,"SELECT t.conversation_id FROM app.tasks t JOIN app.conversations c
            ON c.id=t.conversation_id AND c.bot_id=t.bot_id WHERE t.id=$1 AND t.bot_id=$2 AND t.ended_at IS NULL
            AND c.status='open' AND NOT app.chat_group_execution(c.id) AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=t.id)",task,bot).ok_or(CoreError::Forbidden)?;
        let conv = conv.as_str();
        let changes = changes
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| error("工作笔记更新必须提供非空数组 changes"))?;
        let mut saved = json!({"saved":true,"added":[],"edited":[],"removed":[]});
        for (i, change) in changes.iter().enumerate() {
            if self.batch_full() {
                return Err(CoreError::Busy);
            }
            let op = string(change, "op");
            let key = string(change, "id");
            let (kind, prior) = match op {
                "add" => (string(change, "kind").to_owned(), None),
                "edit" | "remove" => {
                    if key.is_empty() {
                        return Err(error(format!("changes[{i}] 缺少条目编号 id")));
                    }
                    let (kind,source):(String,Option<String>)=get!(self,"SELECT kind,source FROM app.conversation_note_items n
                        WHERE conversation_id=$1 AND id=$2 AND bot_id=$3 AND deleted_at IS NULL
                          AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=n.task_id)
                          AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=n.task_id) FOR UPDATE",conv,key,bot).ok_or_else(||error("工作笔记条目不存在或已删除"))?;
                    if kind == "rule" && !can_mutate_rule {
                        return Err(error(
                            "修改或删除 rule 仅限主人的 NexBot 私聊；当前渠道请新增一条 rule，两条冲突时以较新的为准",
                        ));
                    }
                    (kind, source)
                }
                _ => {
                    return Err(error(format!(
                        "changes[{i}] 的 op 须为 add、edit 或 remove"
                    )));
                }
            };
            let prefix = match kind.as_str() {
                "rule" => "r",
                "open" => "o",
                "fact" => "f",
                _ => {
                    return Err(error(format!(
                        "changes[{i}] 的 kind 须为 rule、open 或 fact"
                    )));
                }
            };
            let source = if op == "edit" && kind != "rule" && change.get("source").is_none() {
                prior
            } else {
                self.note_source(bot, conv, &kind, &change["source"])
                    .await?
            };
            let ts = now();
            let body = if op == "remove" {
                let reason = string(change, "reason");
                if reason.is_empty() {
                    return Err(error("删除条目必须提供原因 reason"));
                }
                if reason.encode_utf16().count() > 500 {
                    return Err(error("删除原因 reason 不能超过 500 字"));
                }
                reason
            } else {
                let body = string(change, "text");
                if body.is_empty() {
                    return Err(error("正文 text 不能为空"));
                }
                if body.encode_utf16().count() > 1000 {
                    return Err(error("单条工作笔记正文不能超过 1000 字，请精简或拆成多条"));
                }
                body
            };
            validate_content("", body)?;
            let (bucket, item) = match op {
                "add" => {
                    let seq:i64=val!(self,"INSERT INTO app.conversation_note_counters(wid,conversation_id,bot_id,next_seq)
                       SELECT app.current_wid(),$1,$2,coalesce(max(seq),0)+2 FROM app.conversation_note_items WHERE conversation_id=$1
                       ON CONFLICT(wid,conversation_id) DO UPDATE SET next_seq=greatest(app.conversation_note_counters.next_seq+1,excluded.next_seq)
                       RETURNING next_seq-1",conv,bot);
                    let allocated = format!("{prefix}{seq}");
                    exec!(self,"INSERT INTO app.conversation_note_items(wid,conversation_id,id,seq,bot_id,kind,text,source,task_id,created_at,updated_at)
                        VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$9)",conv,&allocated,seq,bot,kind,body,source,task,ts);
                    ("added", allocated)
                }
                "edit" => {
                    exec!(self,"INSERT INTO app.conversation_note_item_history(wid,id,conversation_id,item_id,bot_id,kind,text,source,task_id,edited_by_task_id,created_at,archived_at)
                        SELECT wid,$3,conversation_id,id,bot_id,kind,text,source,task_id,$4,updated_at,greatest($5,updated_at+1) FROM app.conversation_note_items WHERE conversation_id=$1 AND id=$2",conv,key,id(),task,ts);
                    exec!(
                        self,
                        "UPDATE app.conversation_note_items SET text=$3,source=$4,task_id=$5,updated_at=greatest($6,updated_at+1) WHERE conversation_id=$1 AND id=$2",
                        conv,
                        key,
                        body,
                        source,
                        task,
                        ts
                    );
                    ("edited", key.to_owned())
                }
                _ => {
                    exec!(self,"UPDATE app.conversation_note_items SET delete_reason=$3,delete_source=$4,deleted_by_task_id=$5,
                        updated_at=greatest($6,updated_at+1),deleted_at=greatest($6,updated_at+1) WHERE conversation_id=$1 AND id=$2",conv,key,body,source,task,ts);
                    ("removed", key.to_owned())
                }
            };
            saved[bucket]
                .as_array_mut()
                .ok_or(CoreError::Internal)?
                .push(json!(item));
        }
        Ok(saved)
    }
}

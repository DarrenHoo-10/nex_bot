use super::*;
use crate::domains::conversations::{Publication, Services, Submission};
use core_domain::domains::conversations::prefix;
use core_wire::domains::conversations::Topic;

pub struct History<'a> {
    pub bot: &'a str,
    pub key: &'a str,
    pub assistant: &'a dyn Assistant<PgRead, PgWrite>,
    pub chat: &'a Services,
}
const ALIAS: &str = "SELECT to_jsonb(a)-'wid' FROM app.stock_history_aliases a WHERE wid=$1 AND scope_id=$2 AND session_id=$3";
impl<M: Send> PgTx<M> {
    pub async fn finance_progress(&mut self, key: &str) -> Result<Value> {
        Ok(one!(self,"SELECT to_jsonb(c)-'wid' FROM app.stock_history_cursors c WHERE wid=$1 AND scope_id=$2",key).unwrap_or_default())
    }
    pub async fn finance_before_input(&mut self, conversation: &str) -> Result<()> {
        if let Some(row) = one!(
            self,
            "SELECT jsonb_build_array(a.deleted_at,c.has_more) FROM app.stock_history_aliases a LEFT JOIN app.stock_history_cursors c USING(wid,scope_id) WHERE a.wid=$1 AND a.conversation_id=$2",
            conversation
        ) {
            if !row[0].is_null() {
                return Err(error(410, REMOVED));
            }
            if row[1] == true {
                return Err(error(503, MIGRATING));
            }
        }
        Ok(())
    }
    pub async fn finance_resolve(&mut self, h: &History<'_>, legacy: &str) -> Result<String> {
        if self.finance_progress(h.key).await?["has_more"] == true {
            return Err(error(503, MIGRATING));
        }
        let alias = one!(self, ALIAS, h.key, legacy).ok_or(error(404, "Stock 会话别名不存在"))?;
        if alias["bot_id"] != h.bot {
            return Err(CoreError::Forbidden);
        }
        if !alias["deleted_at"].is_null() || alias["conversation_id"].is_null() {
            return Err(error(410, REMOVED));
        }
        let conv = s(&alias["conversation_id"]);
        one!(self,"SELECT to_jsonb(id) FROM app.conversations WHERE wid=$1 AND id=$2 AND bot_id=$3 AND status<>'deleted' AND owner_user_id='local-owner'",conv,h.bot).ok_or(error(410,REMOVED))?;
        Ok(conv.into())
    }
    pub async fn finance_aliases(&mut self, h: &History<'_>) -> Result<Value> {
        let mut rows = vec![];
        let mut after = String::new();
        loop {
            let batch = all!(
                self,
                "SELECT jsonb_build_object('sessionId',a.session_id,'conversationId',a.conversation_id,'botId',a.bot_id,'title',c.title,'messageCount',(SELECT count(*) FROM app.chat_visible v WHERE v.bot_id=a.bot_id AND v.conversation_id=a.conversation_id AND v.content<>'[已遗忘]')) FROM app.stock_history_aliases a JOIN app.conversations c ON c.wid=a.wid AND c.id=a.conversation_id AND c.bot_id=a.bot_id WHERE a.wid=$1 AND a.scope_id=$2 AND a.bot_id=$3 AND a.deleted_at IS NULL AND c.status<>'deleted' AND a.session_id>$4 ORDER BY a.session_id LIMIT 128",
                h.key,
                h.bot,
                &after
            );
            let more = batch.len() == 128;
            if let Some(row) = batch.last() {
                after = s(&row["sessionId"]).into()
            }
            rows.extend(batch);
            if !more {
                break;
            }
        }
        let progress = one!(
            self,
            "SELECT jsonb_build_object('cursor',cursor,'has_more',has_more::int,'tombstones',tombstones::int,'last_error',last_error) FROM app.stock_history_cursors WHERE wid=$1 AND scope_id=$2",
            h.key
        );
        Ok(json!({"aliases":rows,"import":progress}))
    }
    pub async fn finance_messages(
        &mut self,
        h: &History<'_>,
        legacy: &str,
        before: Option<i64>,
        after: Option<i64>,
    ) -> Result<Value> {
        if before.is_some_and(|v| !(1..=MAX).contains(&v))
            || after.is_some_and(|v| !(0..=MAX).contains(&v))
            || before.is_some() && after.is_some()
        {
            return Err(error(400, "历史消息位置无效"));
        }
        let conv = self.finance_resolve(h, legacy).await?;
        let order = if after.is_some() { "ASC" } else { "DESC" };
        let mut rows = all!(
            self,
            &format!(
                "SELECT to_jsonb(m)-'rowid' FROM app.chat_visible m WHERE app.current_wid()=$1 AND bot_id=$2 AND conversation_id=$3 AND content<>'[已遗忘]' AND seq<$4 AND seq>$5 ORDER BY seq {order} LIMIT 201"
            ),
            h.bot,
            &conv,
            before.unwrap_or(MAX),
            after.unwrap_or(-1)
        );
        let more = rows.len() > 200;
        rows.truncate(200);
        if after.is_none() {
            rows.reverse()
        }
        let streaming = all!(
            self,
            "SELECT jsonb_build_object('taskId',d.task_id,'text',d.stream_text) FROM app.chat_dispatch d JOIN app.tasks t ON t.wid=d.wid AND t.id=d.task_id WHERE d.wid=$1 AND t.conversation_id=$2 AND t.ended_at IS NULL AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id) LIMIT 32",
            &conv
        );
        Ok(
            json!({"botId":h.bot,"conversationId":conv,"sessionId":legacy,"messages":rows,"hasMore":more,"nextBefore":rows.first().map(|v|&v["seq"]),"nextAfter":rows.last().map(|v|&v["seq"]),"streaming":streaming}),
        )
    }
    pub async fn finance_summary(&mut self, conv: &str) -> Result<Value> {
        Ok(one!(self,"SELECT to_jsonb(c)-'wid' FROM app.stock_history_compactions c WHERE wid=$1 AND conversation_id=$2
            AND entry_id=(SELECT summary_id FROM app.session_checkpoint WHERE wid=$1 AND conversation_id=$2 ORDER BY through DESC LIMIT 1)",conv).unwrap_or_default())
    }
    pub async fn finance_count(&mut self, conv: &str) -> Result<i64> {
        one!(self,"SELECT to_jsonb(count(*)) FROM app.chat_visible WHERE app.current_wid()=$1 AND conversation_id=$2 AND content<>'[已遗忘]'",conv).and_then(|n|n.as_i64()).ok_or(CoreError::Internal)
    }
    pub async fn finance_busy(&mut self, conv: &str) -> Result<bool> {
        Ok(one!(self,"SELECT to_jsonb(true) WHERE EXISTS(SELECT FROM app.tasks WHERE wid=$1 AND conversation_id=$2 AND ended_at IS NULL) OR EXISTS(SELECT FROM app.task_runs WHERE wid=$1 AND conversation_id=$2 AND ended_at IS NULL)",conv).is_some())
    }
}
impl PgWrite {
    async fn history_lock(&mut self, key: &str) -> Result<Value> {
        run!(
            self,
            "INSERT INTO app.stock_history_cursors(wid,scope_id,updated_at) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
            key,
            now()
        );
        one!(self,"SELECT to_jsonb(c)-'wid' FROM app.stock_history_cursors c WHERE wid=$1 AND scope_id=$2 FOR UPDATE",key).ok_or(CoreError::Conflict)
    }
    pub async fn finance_failure(&mut self, key: &str, after: i64, reason: &str) -> Result<()> {
        run!(
            self,
            "INSERT INTO app.stock_history_cursors AS c(wid,scope_id,last_error,updated_at) VALUES($1,$2,$3,$4) ON CONFLICT(wid,scope_id) DO UPDATE SET last_error=$3,updated_at=$4 WHERE c.cursor=$5",
            key,
            reason,
            now(),
            after
        );
        Ok(())
    }
    async fn create_alias(
        &mut self,
        h: &History<'_>,
        legacy: &str,
        context: &Value,
    ) -> Result<String> {
        let mut safe = json!({"source":"nex_stock","legacySessionId":legacy});
        for key in ["kind", "id", "code", "name", "tradeDate", "asOf"] {
            if context[key].is_string() {
                safe[key] = context[key].clone()
            }
        }
        let conv = self.open_conversation(h.bot, "Stock 历史对话").await?;
        run!(
            self,
            "INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at) VALUES($1,$2,$3,'private',$4,$5)",
            &conv,
            h.bot,
            canonical(&safe),
            now()
        );
        run!(
            self,
            "INSERT INTO app.stock_history_aliases(wid,scope_id,session_id,bot_id,conversation_id) VALUES($1,$2,$3,$4,$5)",
            h.key,
            legacy,
            h.bot,
            &conv
        );
        Ok(conv)
    }
    async fn invalidate_history(&mut self, h: &History<'_>, conv: &str) -> Result<()> {
        run!(
            self,
            "DELETE FROM app.stock_history_compactions WHERE wid=$1 AND conversation_id=$2",
            conv
        );
        h.assistant.invalidate(self, conv).await
    }
    /// D07 calls this from remove_topic, in the same workflow transaction
    /// as the conversation tombstone. No recursive call to delete_topic.
    pub async fn finance_topic_deleted(&mut self, bot: &str, conv: &str) -> Result<()> {
        self.lock_workflow().await?;
        if run!(
            self,
            "UPDATE app.stock_history_aliases SET deleted_at=$4 WHERE wid=$1
                   AND conversation_id=$2 AND bot_id=$3 AND deleted_at IS NULL",
            conv,
            bot,
            now()
        ) > 0
        {
            run!(
                self,
                "DELETE FROM app.stock_history_compactions WHERE wid=$1 AND conversation_id=$2",
                conv
            );
            self.finance_remove_compactions(conv).await?;
        }
        Ok(())
    }
    pub async fn finance_delete_alias(&mut self, h: &History<'_>, legacy: &str) -> Result<()> {
        self.lock_workflow().await?;
        self.history_lock(h.key).await?;
        let alias = one!(self, ALIAS, h.key, legacy).unwrap_or_default();
        if !alias.is_null() && alias["bot_id"] != h.bot {
            return Err(CoreError::Forbidden);
        }
        if let Some(conv) = alias["conversation_id"].as_str()
            && alias["deleted_at"].is_null()
        {
            self.finance_remove_compactions(conv).await?;
            self.invalidate_history(h, conv).await?;
            self.delete_topic(h.bot, conv, h.chat).await?;
        }
        run!(
            self,
            "INSERT INTO app.stock_history_aliases AS a(wid,scope_id,session_id,bot_id,deleted_at) VALUES($1,$2,$3,$4,$5) ON CONFLICT(wid,scope_id,session_id) DO UPDATE SET deleted_at=coalesce(a.deleted_at,excluded.deleted_at)",
            h.key,
            legacy,
            h.bot,
            now()
        );
        Ok(())
    }
    pub async fn finance_send(
        &mut self,
        h: &History<'_>,
        data: &Value,
        session: &str,
    ) -> Result<Value> {
        self.lock_workflow().await?;
        let legacy = text(&data["sessionId"], 200)?;
        let client = text(&data["clientId"], 200)?;
        let content = text(&data["text"], 32000)?;
        if data.get("modelSelection").is_some_and(|v| !v.is_object()) {
            return Err(error(400, "单轮模型参数无效"));
        }
        if self.history_lock(h.key).await?["has_more"] == true {
            return Err(error(503, MIGRATING));
        }
        let conv = if one!(self, ALIAS, h.key, legacy).is_none() {
            self.create_alias(h, legacy, &data["sourceContext"]).await?
        } else {
            self.finance_resolve(h, legacy).await?
        };
        self.stock_prepare(&conv).await?;
        let sent = self
            .send_chat(
                Submission {
                    bot: h.bot,
                    client,
                    content,
                    session,
                    queued_model: None,
                    options: Topic {
                        conversation_id: Some(conv),
                        model_selection: data.get("modelSelection").cloned(),
                        ..Default::default()
                    },
                },
                h.chat,
            )
            .await?;
        let mut result = json!(sent);
        result["botId"] = json!(h.bot);
        Ok(result)
    }
    pub async fn finance_import(
        &mut self,
        h: &History<'_>,
        b: &Value,
        after: i64,
        page: &HistoryPage,
    ) -> Result<bool> {
        self.lock_workflow().await?;
        self.finance_current(b).await?;
        if h.key != scope(b) {
            return Err(CoreError::Forbidden);
        }
        let saved = self.history_lock(h.key).await?;
        if saved["cursor"] != after {
            return Err(CoreError::Conflict);
        }
        if page.version == 1 && saved["cursor_version"] == 2 {
            return Err(error(502, "Stock 历史游标协议不可降级"));
        }
        if page.version == 2 && saved["cursor_version"] == 1 && after > 0 {
            run!(
                self,
                "UPDATE app.stock_history_cursors SET cursor=0,cursor_version=2,has_more=true WHERE wid=$1 AND scope_id=$2",
                h.key
            );
            run!(
                self,
                "UPDATE app.stock_history_messages SET source_cursor=-1 WHERE wid=$1 AND scope_id=$2",
                h.key
            );
            return Ok(true);
        }
        for message in &page.messages {
            self.history_message(h, message).await?
        }
        run!(
            self,
            "UPDATE app.stock_history_cursors SET cursor=$3,has_more=$4,tombstones=tombstones OR $5,last_error=NULL,updated_at=$6,cursor_version=$7 WHERE wid=$1 AND scope_id=$2",
            h.key,
            page.next,
            page.more,
            page.tombstones,
            now(),
            page.version
        );
        Ok(page.more)
    }
    async fn history_message(&mut self, h: &History<'_>, msg: &Value) -> Result<()> {
        let legacy = s(&msg["sessionId"]);
        let external = msg["id"].to_string();
        let cursor = number(&msg["cursor"]).ok_or(CoreError::Invalid)?;
        let digest = hash(&canonical(msg));
        let old=one!(self,"SELECT to_jsonb(m)-'wid' FROM app.stock_history_messages m WHERE wid=$1 AND scope_id=$2 AND external_id=$3",h.key,&external).unwrap_or_default();
        if let Some(n) = old["source_cursor"].as_i64()
            && n >= cursor
        {
            if n == cursor && old["source_hash"] != digest {
                return Err(error(409, "历史消息同一游标内容冲突"));
            }
            return Ok(());
        }
        if !old.is_null() && old["session_id"] != legacy {
            return Err(error(409, "历史消息归属发生变化"));
        }
        let alias = one!(self, ALIAS, h.key, legacy).unwrap_or_default();
        if !alias.is_null() && alias["bot_id"] != h.bot {
            return Err(CoreError::Forbidden);
        }
        let mut message = old["message_id"].as_str().map(String::from);
        let mut conv = alias["conversation_id"].as_str().map(String::from);
        // Repair deletions from builds predating the D07 hook before any
        // publish. A deleted conversation must not stall unrelated sessions.
        let mut removed = !alias["deleted_at"].is_null();
        if !removed && let Some(id)=&conv && one!(self,
            "SELECT to_jsonb(id) FROM app.conversations WHERE wid=$1 AND id=$2 AND bot_id=$3 AND status='deleted'",
            id,h.bot).is_some(){
            self.finance_topic_deleted(h.bot,id).await?;
            removed=true;
        }
        let mut deleted = msg["sessionDeleted"] == true
            || msg["deleted"] == true
            || !old["deleted_at"].is_null()
            || removed;
        if removed {
            conv = None;
        } else if msg["sessionDeleted"] == true {
            self.finance_delete_alias(h, legacy).await?
        } else if msg["deleted"] == true {
            if let Some(id) = &message {
                self.revoke_chat(h.bot, std::slice::from_ref(id), false, h.chat)
                    .await?;
            }
            if let Some(c) = &conv {
                self.invalidate_history(h, c).await?
            }
        } else if !deleted {
            let c = match &conv {
                Some(v) => v.clone(),
                None => self.create_alias(h, legacy, &msg["sourceContext"]).await?,
            };
            conv = Some(c.clone());
            if let Some(mid) = &message {
                let stored = one!(
                    self,
                    "SELECT jsonb_build_array(role,content,created_ms) FROM app.message WHERE wid=$1 AND id=$2 AND bot_id=$3 AND conversation_id=$4 AND deleted_ms IS NULL AND content<>'[已遗忘]' FOR UPDATE",
                    mid,
                    h.bot,
                    &c
                );
                if let Some(v) = stored {
                    if v != json!([msg["role"], msg["content"], msg["createdAt"]]) {
                        self.invalidate_history(h, &c).await?;
                        run!(
                            self,
                            "UPDATE app.message SET role=$3,content=$4,created_ms=$5 WHERE wid=$1 AND id=$2",
                            mid,
                            s(&msg["role"]),
                            s(&msg["content"]),
                            number(&msg["createdAt"])
                        );
                    }
                } else {
                    deleted = true
                }
            } else {
                let source = format!("stock-history:{}:{external}", h.key);
                let mid = self
                    .publish_chat(Publication {
                        bot: h.bot,
                        role: s(&msg["role"]),
                        kind: "message",
                        content: s(&msg["content"]),
                        source: &source,
                        task: None,
                        conversation: Some(&c),
                        sender: None,
                    })
                    .await?;
                run!(
                    self,
                    "UPDATE app.message SET created_ms=$3 WHERE wid=$1 AND id=$2",
                    &mid,
                    number(&msg["createdAt"])
                );
                if alias.is_null() {
                    let title = prefix(s(&msg["content"]), 60);
                    run!(
                        self,
                        "UPDATE app.conversations SET title=coalesce(nullif($3,''),'Stock 历史对话') WHERE wid=$1 AND id=$2",
                        &c,
                        title
                    );
                }
                message = Some(mid)
            }
        }
        run!(
            self,
            "INSERT INTO app.stock_history_messages AS m(wid,scope_id,external_id,session_id,message_id,source_hash,source_cursor,deleted_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(wid,scope_id,external_id) DO UPDATE SET source_hash=excluded.source_hash,source_cursor=excluded.source_cursor,deleted_at=coalesce(m.deleted_at,excluded.deleted_at)",
            h.key,
            &external,
            legacy,
            message,
            digest,
            cursor,
            deleted.then(now)
        );
        if deleted && let Some(c) = conv {
            run!(
                self,
                "UPDATE app.conversations SET title=coalesce((SELECT nullif(left(trim(content),60),'') FROM app.chat_visible WHERE conversation_id=$2 AND content<>'[已遗忘]' ORDER BY seq LIMIT 1),'Stock 历史对话') WHERE wid=$1 AND id=$2 AND status<>'deleted'",
                &c
            );
            if msg["deleted"]==true && one!(self,"SELECT to_jsonb(external_id) FROM app.stock_history_messages WHERE wid=$1 AND scope_id=$2 AND session_id=$3 AND deleted_at IS NULL LIMIT 1",h.key,legacy).is_none(){self.finance_delete_alias(h,legacy).await?}
        }
        Ok(())
    }
    pub async fn finance_compacted(
        &mut self,
        conv: &str,
        entry: &str,
        summary: &str,
        covered: i64,
        digest: &str,
    ) -> Result<()> {
        run!(
            self,
            "INSERT INTO app.stock_history_compactions(wid,conversation_id,entry_id,summary,covered_count,source_hash,created_at) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(wid,conversation_id) DO UPDATE SET entry_id=excluded.entry_id,summary=excluded.summary,covered_count=excluded.covered_count,source_hash=excluded.source_hash,created_at=excluded.created_at",
            conv,
            entry,
            summary,
            covered,
            digest,
            now()
        );
        Ok(())
    }
}

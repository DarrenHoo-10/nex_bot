//! D07 evidence for memory tools. Select the projected branch before
//! hydrating an event, even for an exact ID or a rule's source reference.
use super::*;
use core_domain::domains::{
    constraints::{
        ActiveRuleSummary, ConstraintAction, ConstraintScope, extract_explicit_user_constraints,
        normalize_for_match,
    },
    memory::{error, now, string, validate_content},
    runtime::{catalog::Origin, source::Source},
};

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

    async fn note_source_with_text(
        &mut self,
        bot: &str,
        conv: &str,
        kind: &str,
        v: &Value,
    ) -> Result<(Option<String>, Option<String>)> {
        if !v.is_null() && !v.is_string() {
            return Err(error("source 须为字符串"));
        }
        let s = v.as_str().unwrap_or_default().trim();
        if s.encode_utf16().count() > 200 {
            return Err(error("source 长度不能超过 200 字"));
        }
        if kind == "rule" {
            let source_text = if let Some(id) = s.strip_prefix("message:") {
                let row: Option<(String,)> = get!(
                    self,
                    "SELECT m.content FROM app.chat_visible m
                     WHERE m.bot_id=$1 AND m.conversation_id=$2 AND m.id=$3
                       AND m.role='user' AND m.sender_bot_id IS NULL
                       AND m.content NOT IN ('[已遗忘]','[已替换]')
                       AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=m.task_id)
                       AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE (h.kind='tasks' AND h.id=m.task_id) OR (h.kind='messages' AND h.id=m.id))
                       AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='messages' AND target_id=m.id)
                       AND NOT EXISTS(SELECT FROM app.memory_pending_reviews WHERE message_ids::jsonb ? m.id)",
                    bot,
                    conv,
                    id
                );
                row.map(|(content,)| content)
            } else if let Some(id) = s.strip_prefix("entry:") {
                self.tool_entry(bot, id, Some(conv), false)
                    .await?
                    .and_then(|(text, user, _)| {
                        (user && !text.trim().is_empty() && text != "[已遗忘]").then_some(text)
                    })
            } else {
                return Err(error(
                    "rule 条目必须提供本会话真实用户消息的出处 source（message:<id> 或 entry:<id>）",
                ));
            };
            let Some(verified_text) = source_text else {
                return Err(error("出处不存在、不是本会话的用户消息或已遗忘"));
            };
            return Ok((Some(s.to_owned()), Some(verified_text)));
        }
        Ok(((!s.is_empty()).then(|| s.to_owned()), None))
    }

    pub async fn memory_context_changes(
        &mut self,
        bot: &str,
        task: &str,
        changes: &Value,
        can_mutate_rule: bool,
    ) -> Result<Value> {
        let (conv,): (String,)=get!(self,"SELECT t.conversation_id FROM app.tasks t JOIN app.conversations c
            ON c.id=t.conversation_id AND c.bot_id=t.bot_id WHERE t.id=$1 AND t.bot_id=$2 AND t.ended_at IS NULL
            AND c.status='open' AND NOT app.chat_group_execution(c.id) AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=t.id)",task,bot).ok_or(CoreError::Forbidden)?;
        let conv = conv.as_str();
        let changes = changes
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(|| error("工作笔记更新必须提供非空数组 changes"))?;
        let mut saved = json!({"saved":true,"added":[],"edited":[],"removed":[]});
        let mut rule_mutated = false;
        for (i, change) in changes.iter().enumerate() {
            if self.batch_full() {
                return Err(CoreError::Busy);
            }
            let op = string(change, "op");
            let key = string(change, "id");
            let (kind, prior, prior_scope, prior_quote) = match op {
                "add" => (string(change, "kind").to_owned(), None, None, None),
                "edit" | "remove" => {
                    if key.is_empty() {
                        return Err(error(format!("changes[{i}] 缺少条目编号 id")));
                    }
                    let (kind,source,scope,quote):(String,Option<String>,String,Option<String>)=get!(self,"SELECT kind,source,scope,quote FROM app.conversation_note_items n
                        WHERE conversation_id=$1 AND id=$2 AND bot_id=$3 AND deleted_at IS NULL AND status='active'
                          AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=n.task_id)
                          AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=n.task_id) FOR UPDATE",conv,key,bot).ok_or_else(||error("工作笔记条目不存在或已删除"))?;
                    if kind == "rule" && !can_mutate_rule {
                        return Err(error(
                            "修改或删除 rule 仅限主人的 NexBot 私聊；当前渠道请新增一条 rule，两条冲突时以较新的为准",
                        ));
                    }
                    (kind, source, Some(scope), quote)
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
            let scope = if op == "remove" {
                prior_scope.unwrap_or_else(|| "conversation".to_owned())
            } else if let Some(raw_scope) = change.get("scope").and_then(Value::as_str) {
                ConstraintScope::parse(raw_scope)
                    .ok_or_else(|| {
                        error(format!(
                            "changes[{i}] 的 scope 须为 conversation、topic 或 task"
                        ))
                    })?
                    .as_str()
                    .to_owned()
            } else {
                prior_scope.unwrap_or_else(|| "conversation".to_owned())
            };
            let (source, verified_user_text) =
                if op == "edit" && kind != "rule" && change.get("source").is_none() {
                    (prior.clone(), None)
                } else {
                    self.note_source_with_text(bot, conv, &kind, &change["source"])
                        .await?
                };
            // Keep real verbatim user quotes strictly separate from model-written `text`:
            // - Verify any supplied `quote` against the real user message at `source`.
            // - Never default `quote` to model-written `body`.
            // - On `edit`, retain `prior_quote` ONLY if `source` did not change and `prior_quote` still verifies.
            let matches_user_text = |candidate: &str, user_text: &str| {
                let needle = candidate.split_whitespace().collect::<Vec<_>>().join(" ");
                let hay = user_text.split_whitespace().collect::<Vec<_>>().join(" ");
                !needle.is_empty() && hay.contains(&needle)
            };
            let quote = if op == "remove" {
                prior_quote
            } else if let Some(raw_quote) = change.get("quote").and_then(Value::as_str) {
                let q = raw_quote.trim();
                if q.is_empty() {
                    None
                } else {
                    if q.encode_utf16().count() > 1000 {
                        return Err(error("原话引用 quote 不能超过 1000 字"));
                    }
                    validate_content("", q)?;
                    if kind == "rule"
                        && !verified_user_text
                            .as_deref()
                            .is_some_and(|src_text| matches_user_text(q, src_text))
                    {
                        return Err(error(
                            "rule 的 quote 必须是 source 对应真实用户消息中的原话；不确定时请留空并只提供 source",
                        ));
                    }
                    Some(q.to_owned())
                }
            } else if op == "edit" && kind == "rule" {
                if source == prior {
                    prior_quote.filter(|q| {
                        verified_user_text
                            .as_deref()
                            .is_some_and(|src_text| matches_user_text(q, src_text))
                    })
                } else {
                    None
                }
            } else {
                None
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
            if kind == "rule" {
                rule_mutated = true;
            }
            let (bucket, item) = match op {
                "add" => {
                    let seq:i64=val!(self,"INSERT INTO app.conversation_note_counters(wid,conversation_id,bot_id,next_seq)
                       SELECT app.current_wid(),$1,$2,coalesce(max(seq),0)+2 FROM app.conversation_note_items WHERE conversation_id=$1
                       ON CONFLICT(wid,conversation_id) DO UPDATE SET next_seq=greatest(app.conversation_note_counters.next_seq+1,excluded.next_seq)
                       RETURNING next_seq-1",conv,bot);
                    let allocated = format!("{prefix}{seq}");
                    exec!(self,"INSERT INTO app.conversation_note_items(wid,conversation_id,id,seq,bot_id,kind,text,source,task_id,created_at,updated_at,scope,quote,status)
                        VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$9,$10,$11,'active')",conv,&allocated,seq,bot,kind,body,source,task,ts,&scope,quote);
                    ("added", allocated)
                }
                "edit" => {
                    exec!(self,"INSERT INTO app.conversation_note_item_history(wid,id,conversation_id,item_id,bot_id,kind,text,source,task_id,edited_by_task_id,created_at,archived_at)
                        SELECT wid,$3,conversation_id,id,bot_id,kind,text,source,task_id,$4,updated_at,greatest($5,updated_at+1) FROM app.conversation_note_items WHERE conversation_id=$1 AND id=$2",conv,key,id(),task,ts);
                    exec!(
                        self,
                        "UPDATE app.conversation_note_items SET text=$3,source=$4,task_id=$5,scope=$7,quote=$8,status='active',updated_at=greatest($6,updated_at+1) WHERE conversation_id=$1 AND id=$2",
                        conv,
                        key,
                        body,
                        source,
                        task,
                        ts,
                        &scope,
                        quote
                    );
                    ("edited", key.to_owned())
                }
                _ => {
                    exec!(self,"UPDATE app.conversation_note_items SET status='revoked',delete_reason=$3,delete_source=$4,deleted_by_task_id=$5,
                        updated_at=greatest($6,updated_at+1),deleted_at=greatest($6,updated_at+1) WHERE conversation_id=$1 AND id=$2",conv,key,body,source,task,ts);
                    ("removed", key.to_owned())
                }
            };
            saved[bucket]
                .as_array_mut()
                .ok_or(CoreError::Internal)?
                .push(json!(item));
        }
        if rule_mutated {
            // Any rule addition, correction, or revocation invalidates staged prepared handovers
            // so expired or conflicting rules can never be resurrected by a stale snapshot.
            exec!(
                self,
                "DELETE FROM app.conversation_handovers WHERE conversation_id=$1",
                conv
            );
        }
        Ok(saved)
    }

    /// Same-turn lock-free extraction of explicit owner user constraints not already recorded
    /// via `memory.write`. Zero extra LLM calls; strictly blocks non-user, external, tool,
    /// assistant, and public/group sources from creating, modifying, or revoking rules.
    pub async fn sync_explicit_user_constraints(
        &mut self,
        bot: &str,
        conv: &str,
        task: &str,
    ) -> Result<bool> {
        let open: bool = val!(
            self,
            "SELECT EXISTS(SELECT FROM app.tasks t JOIN app.conversations c
               ON c.id=t.conversation_id AND c.bot_id=t.bot_id
             WHERE t.id=$1 AND t.bot_id=$2 AND t.conversation_id=$3
               AND c.status='open' AND NOT app.chat_group_execution(c.id)
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=t.id)
               AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE (h.kind='tasks' AND h.id=t.id) OR (h.kind='bots' AND h.id=t.bot_id))
               AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='tasks' AND target_id=t.id))",
            task,
            bot,
            conv
        );
        if !open {
            return Ok(false);
        }
        let caller = match self.tool_caller(task).await {
            Ok(c) => c,
            Err(CoreError::Forbidden) => return Ok(false),
            Err(e) => return Err(e),
        };
        // Only verified owner user channels may create constraints; only private local owner
        // chats/topics may supersede or revoke existing rules (matching `memory.write`).
        let verified_owner_speaker = caller.role == Origin::Owner
            && !caller.external
            && !caller.public
            && matches!(
                caller.source,
                Source::OwnerChat | Source::PrivateTopic | Source::ChannelOwner
            );
        if !verified_owner_speaker {
            return Ok(false);
        }
        let can_mutate_rule = caller.channel.is_none()
            && matches!(caller.source, Source::OwnerChat | Source::PrivateTopic);

        // Unified visibility & erasure gate:
        // If any user message row exists for this task (even forgotten/deleted/pending), we MUST ONLY
        // read from `chat_visible` with full erasure/pending filters and NEVER bypass via `conversation_inputs`.
        let has_any_message: bool = val!(
            self,
            "SELECT EXISTS(SELECT FROM app.message m
             WHERE m.task_id=$1 AND m.bot_id=$2 AND m.conversation_id=$3
               AND m.role='user' AND m.kind='message' AND m.sender_bot_id IS NULL)",
            task,
            bot,
            conv
        );
        let mut user_utterances: Vec<(String, String)> = if has_any_message {
            rows!(
                self,
                "SELECT 'message:' || m.id, m.content
                 FROM app.chat_visible m
                 WHERE m.task_id=$1 AND m.bot_id=$2 AND m.conversation_id=$3
                   AND m.role='user' AND m.kind='message' AND m.sender_bot_id IS NULL
                   AND m.content NOT IN ('[已遗忘]','[已替换]')
                   AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='messages' AND h.id=m.id)
                   AND NOT EXISTS(SELECT FROM app.memory_pending_targets WHERE kind='messages' AND target_id=m.id)
                   AND NOT EXISTS(SELECT FROM app.memory_pending_reviews WHERE message_ids::jsonb ? m.id)
                 ORDER BY m.seq",
                task,
                bot,
                conv
            )
        } else {
            // Only when no chat message row has ever existed for this task (e.g. direct input fixture),
            // verify each accepted input through the same unified `tool_entry` projection & erasure check.
            let candidate_ids: Vec<String> = val!(
                self,
                "SELECT ARRAY(SELECT i.id FROM app.conversation_inputs i
                 JOIN app.session_event e
                   ON (e.wid, e.conversation_id, e.event_id) = (i.wid, i.conversation_id, i.id)
                 WHERE i.task_id=$1 AND i.conversation_id=$2
                   AND i.status='accepted' AND i.discarded_reason IS NULL
                   AND i.input_kind IN ('start','steer','supplement')
                   AND e.kind='input'
                 ORDER BY i.input_seq)",
                task,
                conv
            );
            let mut verified = Vec::with_capacity(candidate_ids.len());
            for eid in candidate_ids {
                if let Some((text, is_user, _)) = self.tool_entry(bot, &eid, Some(conv), false).await?
                    && is_user
                    && !text.trim().is_empty()
                    && text != "[已遗忘]"
                {
                    verified.push((format!("entry:{eid}"), text));
                }
            }
            verified
        };
        if user_utterances.is_empty() {
            return Ok(false);
        }

        let current_rows: Vec<(String, String, String, Option<String>, Option<String>)> = rows!(
            self,
            "SELECT id, scope, text, quote, source
             FROM app.conversation_note_items n
             WHERE n.conversation_id=$1 AND n.bot_id=$2 AND n.kind='rule'
               AND n.deleted_at IS NULL AND n.status='active'
               AND (n.scope <> 'task' OR n.task_id = $3)
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=n.task_id)
               AND NOT EXISTS(SELECT FROM app.memory_blocked h WHERE h.kind='tasks' AND h.id=n.task_id)
             ORDER BY n.seq",
            conv,
            bot,
            task
        );
        let mut active_rules: Vec<ActiveRuleSummary> = current_rows
            .into_iter()
            .map(|(id, scope, text, quote, source)| ActiveRuleSummary {
                id,
                scope,
                text,
                quote,
                source,
            })
            .collect();

        let mut mutated = false;
        let in_topic = caller.topic.is_some();
        for (source_ref, content) in user_utterances.drain(..) {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                continue;
            }
            // Check ALL historical rules (active, superseded, OR revoked) already recorded from this exact source
            // so replaying the same task message NEVER resurrects a revoked rule and NEVER duplicates a rule
            // already recorded explicitly via `memory.write` from the same message.
            let prior_from_source: Vec<(String, String, Option<String>, Option<String>)> = rows!(
                self,
                "SELECT status, text, quote, delete_source
                 FROM app.conversation_note_items
                 WHERE conversation_id=$1 AND bot_id=$2 AND kind='rule'
                   AND (source=$3 OR delete_source=$3)",
                conv,
                bot,
                &source_ref
            );
            // If this exact source already performed a revocation/edit or recorded rules, guard every action against it.
            let source_already_revoked_something = prior_from_source
                .iter()
                .any(|(status, _, _, del_src)| {
                    status == "revoked" && del_src.as_deref() == Some(source_ref.as_str())
                });
            let prior_source_norms: Vec<String> = prior_from_source
                .iter()
                .flat_map(|(_, text, quote, _)| {
                    let mut v = vec![normalize_for_match(text)];
                    if let Some(q) = quote {
                        v.push(normalize_for_match(q));
                    }
                    v
                })
                .filter(|s| !s.is_empty())
                .collect();
            let already_recorded_from_source = |candidate: &str| {
                let c_norm = normalize_for_match(candidate);
                !c_norm.is_empty()
                    && prior_source_norms
                        .iter()
                        .any(|p| p == &c_norm || p.contains(&c_norm) || c_norm.contains(p))
            };

            let actions = extract_explicit_user_constraints(true, trimmed, &active_rules);
            for action in actions {
                let ts = now();
                match action {
                    ConstraintAction::Add { scope, text, quote }
                    | ConstraintAction::Exception { scope, text, quote } => {
                        if already_recorded_from_source(&text)
                            || already_recorded_from_source(&quote)
                            || validate_content("", &text).is_err()
                            || validate_content("", &quote).is_err()
                        {
                            continue;
                        }
                        let effective_scope = match scope {
                            ConstraintScope::Conversation if in_topic => ConstraintScope::Topic,
                            other => other,
                        };
                        let seq: i64 = val!(
                            self,
                            "INSERT INTO app.conversation_note_counters(wid,conversation_id,bot_id,next_seq)
                             SELECT app.current_wid(),$1,$2,coalesce(max(seq),0)+2 FROM app.conversation_note_items WHERE conversation_id=$1
                             ON CONFLICT(wid,conversation_id) DO UPDATE SET next_seq=greatest(app.conversation_note_counters.next_seq+1,excluded.next_seq)
                             RETURNING next_seq-1",
                            conv,
                            bot
                        );
                        let allocated = format!("r{seq}");
                        exec!(
                            self,
                            "INSERT INTO app.conversation_note_items(
                               wid,conversation_id,id,seq,bot_id,kind,text,source,task_id,
                               created_at,updated_at,scope,quote,status
                             )
                             VALUES(app.current_wid(),$1,$2,$3,$4,'rule',$5,$6,$7,$8,$8,$9,$10,'active')",
                            conv,
                            &allocated,
                            seq,
                            bot,
                            &text,
                            &source_ref,
                            task,
                            ts,
                            effective_scope.as_str(),
                            &quote
                        );
                        active_rules.push(ActiveRuleSummary {
                            id: allocated,
                            scope: effective_scope.as_str().to_owned(),
                            text,
                            quote: Some(quote),
                            source: Some(source_ref.clone()),
                        });
                        mutated = true;
                    }
                    ConstraintAction::Supersede {
                        target_id,
                        scope,
                        text,
                        quote,
                    } => {
                        if !can_mutate_rule
                            || already_recorded_from_source(&text)
                            || validate_content("", &text).is_err()
                            || validate_content("", &quote).is_err()
                        {
                            continue;
                        }
                        let effective_scope = match scope {
                            ConstraintScope::Conversation if in_topic => ConstraintScope::Topic,
                            other => other,
                        };
                        // Archive previous rule in history and mark it superseded (optimistic WHERE status='active', no FOR UPDATE).
                        exec!(
                            self,
                            "INSERT INTO app.conversation_note_item_history(
                               wid,id,conversation_id,item_id,bot_id,kind,text,source,task_id,
                               edited_by_task_id,created_at,archived_at
                             )
                             SELECT wid,$3,conversation_id,id,bot_id,kind,text,source,task_id,$4,
                                    updated_at,greatest($5,updated_at+1)
                             FROM app.conversation_note_items
                             WHERE conversation_id=$1 AND id=$2 AND kind='rule' AND deleted_at IS NULL AND status='active'",
                            conv,
                            &target_id,
                            id(),
                            task,
                            ts
                        );
                        let changed = exec!(
                            self,
                            "UPDATE app.conversation_note_items
                             SET status='superseded',
                                 updated_at=greatest($3,updated_at+1)
                             WHERE conversation_id=$1 AND id=$2 AND kind='rule' AND deleted_at IS NULL AND status='active'",
                            conv,
                            &target_id,
                            ts
                        );
                        if changed != 1 {
                            continue;
                        }
                        let seq: i64 = val!(
                            self,
                            "INSERT INTO app.conversation_note_counters(wid,conversation_id,bot_id,next_seq)
                             SELECT app.current_wid(),$1,$2,coalesce(max(seq),0)+2 FROM app.conversation_note_items WHERE conversation_id=$1
                             ON CONFLICT(wid,conversation_id) DO UPDATE SET next_seq=greatest(app.conversation_note_counters.next_seq+1,excluded.next_seq)
                             RETURNING next_seq-1",
                            conv,
                            bot
                        );
                        let allocated = format!("r{seq}");
                        exec!(
                            self,
                            "INSERT INTO app.conversation_note_items(
                               wid,conversation_id,id,seq,bot_id,kind,text,source,task_id,
                               created_at,updated_at,scope,quote,status,supersedes_id
                             )
                             VALUES(app.current_wid(),$1,$2,$3,$4,'rule',$5,$6,$7,$8,$8,$9,$10,'active',$11)",
                            conv,
                            &allocated,
                            seq,
                            bot,
                            &text,
                            &source_ref,
                            task,
                            ts.saturating_add(1),
                            effective_scope.as_str(),
                            &quote,
                            &target_id
                        );
                        active_rules.retain(|r| r.id != target_id);
                        active_rules.push(ActiveRuleSummary {
                            id: allocated,
                            scope: effective_scope.as_str().to_owned(),
                            text,
                            quote: Some(quote),
                            source: Some(source_ref.clone()),
                        });
                        mutated = true;
                    }
                    ConstraintAction::Revoke {
                        target_id,
                        reason,
                        ..
                    } => {
                        if !can_mutate_rule
                            || source_already_revoked_something
                            || validate_content("", &reason).is_err()
                        {
                            continue;
                        }
                        let changed = exec!(
                            self,
                            "UPDATE app.conversation_note_items
                             SET status='revoked',
                                 delete_reason=$3,
                                 delete_source=$4,
                                 deleted_by_task_id=$5,
                                 updated_at=greatest($6,updated_at+1),
                                 deleted_at=greatest($6,updated_at+1)
                             WHERE conversation_id=$1 AND id=$2 AND kind='rule' AND deleted_at IS NULL AND status='active'",
                            conv,
                            &target_id,
                            &reason,
                            &source_ref,
                            task,
                            ts
                        );
                        if changed == 1 {
                            active_rules.retain(|r| r.id != target_id);
                            mutated = true;
                        }
                    }
                }
            }
        }
        if mutated {
            // Invalidate any staged prepared handover immediately on user rule mutation.
            exec!(
                self,
                "DELETE FROM app.conversation_handovers WHERE conversation_id=$1",
                conv
            );
        }
        Ok(mutated)
    }
}

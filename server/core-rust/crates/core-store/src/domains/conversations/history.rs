use super::*;
use core_domain::error::task_failure;

fn public(mut m: Value) -> Value {
    if m["role"] != "user"
        && (m["kind"] == "error"
            || (m["role"] == "system"
                && m["kind"].is_null()
                && m["source_key"]
                    .as_str()
                    .is_some_and(|k| k.starts_with("error:"))))
        && let Some(content) = m["content"].as_str()
    {
        m["content"] = json!(task_failure(content))
    }
    m
}
fn cursor(raw: &str, min: i64) -> Result<i64> {
    raw.trim()
        .parse::<i64>()
        .ok()
        .filter(|n| (min..=MAX_SEQ).contains(n))
        .ok_or_else(|| invalid("消息位置无效"))
}
const PRIVATE:&str="NOT EXISTS(SELECT FROM app.chat_external p WHERE p.conversation_id=m.conversation_id OR p.conversation_id IN
    (SELECT root_conversation_id FROM app.agent_topic_children WHERE conversation_id=m.conversation_id))";
// SQLite LIKE folds ASCII only. strpos treats '%', '_' and '\' as literals.
const MATCH: &str =
    "strpos(translate(m.content,'ABCDEFGHIJKLMNOPQRSTUVWXYZ','abcdefghijklmnopqrstuvwxyz'),$2)>0";

impl PgRead {
    pub(super) async fn visible_bot(&mut self, bot: &str, conv: Option<&str>) -> Result<()> {
        let owner = user(self.context())?.to_string();
        let exists: bool = val!(
            self,
            "SELECT EXISTS(SELECT FROM app.bots b WHERE owner_user_id=$1 AND id=$2 AND status<>'deleted'
                AND NOT EXISTS(SELECT FROM app.agent_roles r WHERE (r.wid,r.bot_id)=(b.wid,b.id) AND r.role='finance_assistant'))",
            owner,
            bot
        );
        if !exists {
            return Err(error(404, "助手不存在"));
        }
        if let Some(conv) = conv {
            let topic:bool=val!(self,"SELECT EXISTS(SELECT FROM app.agent_topics p JOIN app.conversations c ON p.conversation_id=c.id
                WHERE p.bot_id=$1 AND p.conversation_id=$2 AND c.status<>'deleted')",bot,conv);
            if !topic {
                return Err(invalid("话题不存在"));
            }
        }
        Ok(())
    }
    pub async fn chat_messages(&mut self, q: History, hooks: &Services) -> Result<Value> {
        let bot = text(&q.bot, 100)?;
        let before = q.before.as_deref().map(|v| cursor(v, 1)).transpose()?;
        let after = q.after.as_deref().map(|v| cursor(v, 0)).transpose()?;
        let around = q.around.as_deref().filter(|v| !v.is_empty());
        let topic = q
            .conversation_id
            .as_deref()
            .filter(|v| !v.is_empty())
            .map(|v| text(v, 100))
            .transpose()?;
        if (before.is_some() && after.is_some())
            || (around.is_some() && (before.is_some() || after.is_some()))
        {
            return Err(invalid("消息位置无效"));
        }
        if around.is_some() && topic.is_some() {
            return Err(invalid("话题内不支持 around"));
        }
        let window = q.view.as_deref() == Some("window");
        let until = if window {
            let at =
                q.at.as_deref()
                    .and_then(|v| cursor(v, 0).ok())
                    .filter(|_| before.is_some() || after.is_some() || around.is_some())
                    .ok_or_else(|| invalid("需要消息时间戳游标"))?;
            (before == Some(MAX_SEQ)).then_some(at)
        } else {
            None
        };
        self.visible_bot(bot, topic).await?;
        let mut filter = topic.map(String::from);
        let mut main = window && topic.is_none();
        let mut messages: Vec<(Value,)> = if let Some(id) = around {
            let target:Option<(i64,Option<String>)>=get!(self,&format!("SELECT m.seq,p.conversation_id FROM app.chat_inbox m LEFT JOIN app.agent_topics p ON p.conversation_id=m.conversation_id
              WHERE m.bot_id=$1 AND m.id=$2 AND m.content<>'[已遗忘]' AND {PRIVATE}"),bot,text(id,100)?);
            let (seq, topic) = target.ok_or_else(|| error(404, "该消息已不存在或已遗忘"))?;
            filter = topic;
            main = filter.is_none();
            rows!(self,"WITH selected AS NOT MATERIALIZED (SELECT m.* FROM app.chat_inbox m WHERE bot_id=$1 AND
              (CASE WHEN $2::text IS NOT NULL THEN m.conversation_id=$2 ELSE NOT EXISTS(SELECT FROM app.agent_topics p WHERE p.conversation_id=m.conversation_id) END))
              SELECT to_jsonb(s) FROM ((SELECT * FROM selected WHERE seq<$3 ORDER BY seq DESC LIMIT 40)
              UNION ALL (SELECT * FROM selected WHERE seq>=$3 ORDER BY seq LIMIT 60)) s ORDER BY s.seq",bot,&filter,seq)
        } else {
            let limit: i64 = if window {
                41
            } else if topic.is_some() || after.is_some() {
                200
            } else {
                100
            };
            let order = if after.is_some() { "ASC" } else { "DESC" };
            let (source, scope, projection) = if topic.is_some() {
                (
                    "chat_visible",
                    "m.conversation_id=$6",
                    "(to_jsonb(s)-'rowid')||jsonb_build_object('input_status',(SELECT status FROM app.agent_topic_inputs WHERE message_id=s.id))",
                )
            } else if main {
                (
                    "chat_inbox",
                    "NOT EXISTS(SELECT FROM app.agent_topics p WHERE p.conversation_id=m.conversation_id)",
                    "to_jsonb(s)",
                )
            } else {
                ("chat_inbox", "true", "to_jsonb(s)")
            };
            let sql=format!("SELECT {projection} FROM (SELECT * FROM app.{source} m WHERE m.bot_id=$1 AND m.seq<$2 AND m.seq>$3
              AND ($4::bigint IS NULL OR m.created_at<=$4) AND {scope} ORDER BY m.seq {order} LIMIT $5) s ORDER BY s.seq");
            let query = sqlx::query_as(&sql)
                .bind(bot)
                .bind(before.unwrap_or(MAX_SEQ))
                .bind(after.unwrap_or(-1))
                .bind(until)
                .bind(limit);
            let query = if let Some(t) = topic {
                query.bind(t)
            } else {
                query
            };
            query.fetch_all(self.connection()).await.map_err(db_error)?
        };
        let extra = window && around.is_none() && messages.len() > 40;
        if extra {
            if after.is_some() {
                messages.pop();
            } else {
                messages.remove(0);
            }
        }
        let mut messages: Vec<_> = messages.into_iter().map(|(m,)| public(m)).collect();
        self.project_chat(&mut messages).await?;
        let streaming:Vec<(Value,)>=rows!(self,"SELECT jsonb_build_object('taskId',t.id,'text',d.stream_text)
          FROM app.tasks t JOIN app.chat_dispatch d ON d.task_id=t.id JOIN app.agent_task_links l ON l.task_id=t.id AND l.origin='owner'
          WHERE t.bot_id=$1 AND t.status='running' AND ($2::text IS NULL OR t.conversation_id=$2)
          AND (NOT $3 OR NOT EXISTS(SELECT FROM app.agent_topics p WHERE p.conversation_id=t.conversation_id))
          AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=t.id) ORDER BY t.created_at,t.legacy_seq",bot,filter,main);
        let mut result = json!({"messages":messages,"sync":hooks.sync(self).await?,"streaming":values(streaming),
          "hasMore":after.is_some()&&if window{extra}else{messages.len()==200}});
        if window && before.is_some() {
            result["hasOlder"] = json!(extra)
        }
        Ok(result)
    }
    async fn project_chat(&mut self, messages: &mut [Value]) -> Result<()> {
        let ids: Vec<_> = messages
            .iter()
            .filter(|m| m["content"] != "[已遗忘]")
            .filter_map(|m| m["id"].as_str())
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let extras:Vec<(String,Value)>=rows!(self,"SELECT m.id,jsonb_strip_nulls(jsonb_build_object(
          'stream_progress',nullif(tr.stream_progress,''),'kept_bot_id',CASE WHEN m.source_key LIKE 'job-keep:%' THEN split_part(m.source_key,':',2) END,
          'a2a_direction',CASE WHEN a.id IS NOT NULL THEN substr(split_part(m.source_key,':',1),5) END,
          'a2a_peer_id',CASE WHEN m.bot_id=a.sender_bot_id THEN a.receiver_bot_id WHEN m.bot_id=a.receiver_bot_id THEN a.sender_bot_id END))
          FROM app.message m LEFT JOIN app.chat_visible_transcript tr ON m.role<>'user' AND tr.task_id=m.task_id AND (tr.source_key=m.source_key OR m.source_key='legacy:'||tr.id)
          LEFT JOIN app.a2a_messages a ON m.source_key LIKE 'a2a-%' AND a.id=split_part(m.source_key,':',2)
          WHERE m.id=ANY($1)",ids);
        for (id, extra) in extras {
            if let Some(m) = messages.iter_mut().find(|m| m["id"] == id)
                && let (Some(object), Value::Object(extra)) = (m.as_object_mut(), extra)
            {
                object.extend(extra);
            }
        }
        let task_ids: Vec<_> = messages
            .iter()
            .filter(|m| {
                m["role"] == "assistant"
                    && m["kind"] == "message"
                    && m["content"] != "[已遗忘]"
                    && !m["source_key"]
                        .as_str()
                        .is_some_and(|k| k.starts_with("image:"))
            })
            .filter_map(|m| m["task_id"].as_str())
            .collect();
        if !task_ids.is_empty() {
            let steps: Vec<(String, Option<i64>, Value)> = rows!(
                self,
                "SELECT c.task_id,t.created_at,jsonb_build_object('id',c.id,'status',c.status,'tool_name',c.tool_name,
                  'args',CASE WHEN c.arguments_json IS JSON THEN c.arguments_json::jsonb ELSE '{}'::jsonb END,
                  'result',CASE WHEN c.result_json IS JSON THEN c.result_json::jsonb ELSE to_jsonb(c.result_json) END,
                  'target_id',c.target_id,'created_at',c.created_at)
                  FROM app.tool_calls c LEFT JOIN app.tasks t ON t.id=c.task_id
                  WHERE c.task_id=ANY($1) AND c.retention_stage<2 AND c.tool_name NOT LIKE 'plan.%'
                  AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=c.task_id)
                  ORDER BY c.task_id,c.created_at,c.legacy_seq",
                task_ids
            );
            let mut cards = std::collections::HashMap::<
                String,
                (Option<i64>, Vec<Value>, Vec<Value>, Vec<Value>),
            >::new();
            for (task, started_at, call) in steps {
                let (task_started, asks, raw_calls, tools) = cards.entry(task).or_default();
                if task_started.is_none() {
                    *task_started = started_at;
                }
                if call["tool_name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("ask."))
                {
                    if let Some(card) = projection::ask(&call) {
                        asks.push(card);
                    }
                } else {
                    tools.push(projection::step(&call));
                    raw_calls.push(call);
                }
            }
            let folded: std::collections::HashMap<String, (Vec<Value>, Option<Value>, Vec<Value>)> =
                cards
                    .into_iter()
                    .map(|(task, (started_at, asks, raw_calls, tools))| {
                        let since = started_at
                            .filter(|&at| at > 0)
                            .map_or(i64::MAX, |at| at.saturating_sub(5_000));
                        let refs = projection::references(&raw_calls, since);
                        (task, (asks, refs, tools))
                    })
                    .collect();
            for m in messages.iter_mut().filter(|m| {
                m["role"] == "assistant"
                    && m["kind"] == "message"
                    && m["content"] != "[已遗忘]"
                    && !m["source_key"]
                        .as_str()
                        .is_some_and(|k| k.starts_with("image:"))
            }) {
                if let Some((asks, refs, tools)) = m["task_id"].as_str().and_then(|k| folded.get(k))
                {
                    if !asks.is_empty() {
                        m["asks"] = json!(asks);
                    }
                    if let Some(refs) = refs {
                        m["references"] = refs.clone();
                    }
                    if !tools.is_empty() {
                        m["tool_steps"] = json!(tools);
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn transcript(&mut self, conversation: &str) -> Result<Value> {
        let owner = user(self.context())?.to_owned();
        let exists: bool = val!(
            self,
            "SELECT EXISTS(SELECT FROM app.conversations c JOIN app.bots b ON b.id=c.bot_id WHERE c.id=$1 AND c.status<>'deleted' AND b.status<>'deleted' AND c.owner_user_id=$2)",
            conversation,
            owner
        );
        if !exists {
            return Err(error(404, "会话不存在"));
        }
        let messages:Vec<(Value,)>=rows!(self,"SELECT to_jsonb(m)-'wid'-'legacy_seq' FROM app.chat_visible_transcript m
         WHERE conversation_id=$1 AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=m.task_id) ORDER BY created_at,legacy_seq",conversation);
        let streaming:Vec<(Value,)>=rows!(self,"SELECT jsonb_build_object('taskId',id,'text',stream_text) FROM app.tasks t JOIN app.chat_dispatch d ON d.task_id=t.id
         WHERE t.conversation_id=$1 AND t.status='running' AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.id)",conversation);
        Ok(
            json!({"messages":messages.into_iter().map(|(m,)|public(m)).collect::<Vec<_>>(),"streaming":values(streaming)}),
        )
    }

    pub async fn search_chat(
        &mut self,
        q: &str,
        before: Option<&str>,
        hooks: &Services,
    ) -> Result<Value> {
        let q = text(q, 200)?;
        let before = before
            .map(|v| cursor(v, 1))
            .transpose()
            .map_err(|_| invalid("搜索位置无效"))?
            .unwrap_or(MAX_SEQ);
        let owner = user(self.context())?.to_string();
        let items:Vec<(i64,Value)>=rows!(self,&format!("SELECT m.rowid,jsonb_build_object('id',m.id,'botId',m.bot_id,'botName',to_jsonb(b)->>'name','createdAt',m.created_at,
          'role',m.role,'kind',m.kind,'content',m.content) FROM app.chat_inbox m JOIN app.bots b ON b.id=m.bot_id
          WHERE b.owner_user_id=$1 AND b.status='active' AND {MATCH} AND m.rowid<$3 AND m.content<>'[已遗忘]' AND {PRIVATE} ORDER BY m.rowid DESC LIMIT 51"),
          owner,q.to_ascii_lowercase(),before);
        let next = (items.len() > 50).then(|| items[49].0);
        let results=items.into_iter().take(50).map(|(_,row)|{
            let m=public(row);
            json!({"id":m["id"],"botId":m["botId"],"botName":m["botName"],"createdAt":m["createdAt"],"snippet":snippet(m["content"].as_str().unwrap_or_default(),q)})
        }).collect::<Vec<_>>();
        Ok(json!({"results":results,"nextBefore":next,"sync":hooks.sync(self).await?}))
    }
    pub async fn search_history(&mut self, bot: &str, q: &str, hooks: &Services) -> Result<Value> {
        self.visible_bot(bot, None).await?;
        if let Some(id) = q.strip_prefix("episode:") {
            return Ok(json!(
                hooks
                    .episode(self, bot, id)
                    .await?
                    .into_iter()
                    .collect::<Vec<_>>()
            ));
        }
        if let Some(id) = q.strip_prefix("entry:") {
            return self.history_entry(bot, id, hooks).await;
        }
        let (value, condition) = match q.strip_prefix("message:") {
            Some(id) => (id.into(), "m.id=$2"),
            None => (q.to_ascii_lowercase(), MATCH),
        };
        let found:Vec<(Value,)>=rows!(self,&format!("SELECT jsonb_build_object('id',m.id,'role',m.role,'kind',m.kind,'content',m.content,'created_at',m.created_at)
           FROM app.chat_inbox m WHERE m.bot_id=$1 AND m.content<>'[已遗忘]' AND {condition} ORDER BY m.seq DESC LIMIT 10"),bot,value);
        Ok(json!(
            found.into_iter().map(|(m,)| public(m)).collect::<Vec<_>>()
        ))
    }
    pub async fn topic_tasks(&mut self, bot: &str, conv: &str) -> Result<Value> {
        self.visible_bot(bot, Some(conv)).await?;
        let mut tasks:Vec<(Value,)>=rows!(self,"SELECT jsonb_build_object('id',t.id,'bot_id',bot_id,'conversation_id',conversation_id,'objective',objective,'status',status,
            'result_summary',result_summary,'created_at',created_at,'ended_at',ended_at,'effects',
            coalesce((SELECT jsonb_agg(jsonb_build_object('id',c.id,'tool_name',c.tool_name,'status',c.status) ORDER BY c.created_at,c.legacy_seq)
            FROM app.tool_calls c WHERE c.task_id=t.id AND retention_stage<2),'[]'::jsonb))
            FROM app.tasks t WHERE (t.conversation_id=$1 OR t.conversation_id IN (SELECT conversation_id FROM app.agent_topic_children WHERE root_conversation_id=$1))
            AND NOT EXISTS (SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=t.id) ORDER BY t.created_at,t.legacy_seq",conv);
        for (t,) in &mut tasks {
            if t["status"] == "failed"
                && let Some(reason) = t["result_summary"].as_str()
            {
                t["result_summary"] = json!(task_failure(reason));
            }
        }
        Ok(json!({"tasks":values(tasks)}))
    }
    pub async fn context_usage(
        &mut self,
        bot: &str,
        topic: Option<&str>,
        hooks: &Services,
    ) -> Result<Value> {
        self.visible_bot(bot, topic).await?;
        let Some(model) = hooks.model(self, bot).await? else {
            return Ok(json!({"usedTokens":null,"contextWindow":null}));
        };
        let found:Option<(i64,)>=get!(self,"WITH root AS (SELECT coalesce($1,(SELECT conversation_id FROM app.assistant_conversations a JOIN app.conversations c ON c.id=a.conversation_id WHERE a.bot_id=$2 AND c.status='open')) id)
          SELECT m.input_tokens+m.output_tokens FROM app.model_invocations m JOIN app.task_runs r ON m.run_id=r.id,root
          WHERE r.bot_id=$2 AND r.model_connection_id=$3 AND r.model_id=$4 AND (r.conversation_id=root.id OR r.conversation_id IN
            (SELECT conversation_id FROM app.agent_topic_children WHERE root_conversation_id=root.id))
          AND m.purpose='answer' AND m.status='succeeded' AND m.usage_known=1 ORDER BY m.finished_at DESC NULLS LAST,m.legacy_seq DESC LIMIT 1",topic,bot,model.connection,model.model);
        Ok(json!({"usedTokens":found.map(|r|r.0),"contextWindow":model.context_window}))
    }
    pub async fn topics(&mut self, bot: &str, compact: bool, conv: Option<&str>) -> Result<Value> {
        self.visible_bot(bot, None).await?;
        let mut result:Vec<(Value,)>=rows!(self,"SELECT (to_jsonb(p)-'wid')||jsonb_build_object('conversationId',p.conversation_id,'title',c.title,'status',c.status,
           'sourceContext',CASE WHEN p.source_context IS JSON THEN p.source_context::jsonb ELSE '{}'::jsonb END,
           'last_activity_at',coalesce(a.last_at,p.created_at),'message_count',a.n,'last_seq',coalesce(a.last_seq,0),
           'unread_count',CASE WHEN EXISTS (SELECT FROM app.chat_external e WHERE e.conversation_id=p.conversation_id) THEN 0 ELSE a.unread END,
           'messages',case when $3 AND $2::text IS NOT NULL THEN '[]'::jsonb ELSE coalesce((
              SELECT jsonb_agg(CASE WHEN $3 THEN jsonb_build_object('id',s.id,'role',s.role,'kind',s.kind,'content',left(s.content,180))
                 ELSE (to_jsonb(s)-'rowid')||jsonb_build_object('input_status',(SELECT status FROM app.agent_topic_inputs WHERE message_id=s.id)) END ORDER BY s.seq)
                FROM (SELECT * FROM app.chat_visible m WHERE m.bot_id=p.bot_id AND m.conversation_id=p.conversation_id ORDER BY m.seq DESC LIMIT 2) s),'[]'::jsonb) END,
           'activeTask',(SELECT jsonb_build_object('id',id,'status',status) FROM app.tasks t WHERE ended_at IS NULL AND
             (t.conversation_id=p.conversation_id OR t.conversation_id IN (SELECT conversation_id FROM app.agent_topic_children WHERE root_conversation_id=p.conversation_id)) ORDER BY created_at,legacy_seq LIMIT 1))
          FROM app.agent_topics p JOIN app.conversations c ON c.id=p.conversation_id
          CROSS JOIN LATERAL (SELECT max(m.created_at) last_at,count(*) n,max(m.seq) last_seq,
            count(*) FILTER(WHERE m.role<>'user' AND m.seq>p.read_seq AND m.source_key !~ '^(stock-history|cli-dispatch|cli-dispatch-start|cli-dispatch-approval|cli-approval|secret-submit|secret-dismiss):') unread
            FROM app.chat_visible m WHERE m.conversation_id=p.conversation_id AND m.bot_id=p.bot_id) a
          WHERE p.bot_id=$1 AND c.status<>'deleted' AND ($2::text IS NULL OR p.conversation_id=$2)
          ORDER BY coalesce(a.last_at,p.created_at) DESC,p.conversation_id",bot,conv,compact);
        for (topic,) in &mut result {
            if let Some(messages) = topic["messages"].as_array_mut() {
                for m in messages {
                    *m = public(m.take())
                }
            }
        }
        Ok(json!({"topics":values(result)}))
    }

    pub async fn destinations(&mut self, hooks: &Services) -> Result<Value> {
        let owner = user(self.context())?.to_owned();
        let list:Vec<(Value,)>=rows!(self,"SELECT jsonb_build_object('botId',b.id,'name',to_jsonb(b)->>'name','conversationId',null,'groupId',null) FROM app.bots b
          WHERE owner_user_id=$1 AND b.status='active' UNION ALL SELECT jsonb_build_object('botId',b.id,'name',(to_jsonb(b)->>'name')||' · '||c.title,'conversationId',c.id,'groupId',null)
          FROM app.agent_topics p JOIN app.conversations c ON c.id=p.conversation_id JOIN app.bots b ON b.id=p.bot_id WHERE b.owner_user_id=$1 AND b.status='active' AND c.status='open'",owner);
        let mut list = values(list);
        list.extend(hooks.destinations(self).await?);
        list.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        Ok(json!({"destinations":list}))
    }
}
fn values(v: Vec<(Value,)>) -> Vec<Value> {
    v.into_iter().map(|(m,)| m).collect()
}

impl<M: Send> crate::postgres::PgTx<M> {
    /// Deduplication lookup for routine/connector task deliveries keyed by `source_key`.
    pub async fn task_by_source(&mut self, source_key: &str) -> Result<Option<String>> {
        let found: Option<(String,)> = get!(
            self,
            "SELECT task_id FROM app.agent_task_links WHERE wid=app.current_wid() AND source_key=$1",
            source_key
        );
        Ok(found.map(|(id,)| id))
    }

    /// Whether a Core-generated `image:`/`attachment:` transcript references this attachment.
    /// `assistant_task_only` matches legacy `ChatFiles::authorize` (visibility); `false` matches
    /// legacy `ChatFiles::pruneUnbound` (retention).
    pub async fn transcript_has_attachment(
        &mut self,
        bot: &str,
        attachment_id: &str,
        assistant_task_only: bool,
    ) -> Result<bool> {
        let found: bool = if assistant_task_only {
            val!(
                self,
                "SELECT EXISTS(
                    SELECT FROM app.chat_visible_transcript t
                    JOIN app.tasks k ON k.wid=t.wid AND k.id=t.task_id
                    WHERE t.wid=app.current_wid()
                      AND k.bot_id=$1
                      AND t.conversation_id=k.conversation_id
                      AND t.role='assistant'
                      AND (t.source_key LIKE 'image:%' OR t.source_key LIKE 'attachment:%')
                      AND strpos(t.content,'/api/attachments/'||$2)>0
                )",
                bot,
                attachment_id
            )
        } else {
            val!(
                self,
                "SELECT EXISTS(
                    SELECT FROM app.chat_visible_transcript t
                    JOIN app.conversations c ON c.wid=t.wid AND c.id=t.conversation_id
                    WHERE t.wid=app.current_wid()
                      AND c.bot_id=$1
                      AND (t.source_key LIKE 'image:%' OR t.source_key LIKE 'attachment:%')
                      AND strpos(t.content,'/api/attachments/'||$2)>0
                )",
                bot,
                attachment_id
            )
        };
        Ok(found)
    }
}

impl PgRead {
    async fn history_entry(&mut self, bot: &str, id: &str, hooks: &Services) -> Result<Value> {
        // Group membership and even the group itself may have disappeared.
        // A dedicated execution still carries the immutable task origin.
        let scope: Option<EntryScope> = get!(self, include_str!("history_entry.sql"), id, bot);
        let Some((conv, head, branch, through, epoch)) = scope else {
            return Ok(json!([]));
        };
        if hooks.group_execution(self, &conv).await? {
            return Ok(json!([]));
        }
        Ok(self
            .projected_entry((conv, head, branch, through, epoch), id)
            .await?
            .map_or_else(|| json!([]), |(body, _)| json!([{"id":id,"content":body}])))
    }
}
pub(super) type EntryScope = (String, String, String, i64, i64);

impl<M: Send> crate::postgres::PgTx<M> {
    pub(super) async fn projected_entry(
        &mut self,
        scope: EntryScope,
        id: &str,
    ) -> Result<Option<(String, bool)>> {
        use core_domain::session::v1::{Checkpoint, Event, Snapshot, VERSION};
        let (conv, head, branch, through, epoch) = scope;
        let mut history = Snapshot {
            schema_version: VERSION,
            events: self.session_structure(&conv, through).await?,
            anchor: None,
            applied_input_ids: vec![],
            consumed_input_ids: vec![],
            progress_length: 0,
            checkpoint: Checkpoint {
                schema_version: VERSION,
                conversation_id: conv.clone(),
                through: through as u64,
                branch_id: branch,
                branch_head: head,
                privacy_epoch: epoch as u64,
                summary_id: None,
                model: String::new(),
                pending_call_ids: val!(
                    self,
                    "SELECT ARRAY(SELECT call_id FROM app.pending_tool
                    WHERE conversation_id=$1 AND through=$2)",
                    &conv,
                    through
                ),
                pending_input_ids: vec![],
            },
        };
        history.project_history().map_err(|_| CoreError::Invalid)?;
        if !history
            .events
            .iter()
            .any(|e| e.event_id == id && !matches!(e.event, Event::Redaction { .. }))
        {
            return Ok(None);
        }
        let p: Value = val!(
            self,
            "SELECT payload FROM app.session_event WHERE conversation_id=$1 AND event_id=$2",
            &conv,
            id
        );
        let body = if let Some(result) = p.get("result") {
            match result {
                Value::String(text) => text.clone(),
                value => value.to_string(),
            }
        } else if let Some(parts) = p["content"].as_array() {
            parts.iter().filter_map(|x| x["text"].as_str()).collect()
        } else {
            p["summary"].as_str().unwrap_or_default().to_owned()
        };
        let user = match history.events.iter().find(|e|e.event_id==id).map(|e|&e.event){
            Some(Event::Notice{role:core_domain::session::v1::NoticeRole::User,..})=>true,
            Some(Event::Input{..})=>val!(self,"SELECT EXISTS(SELECT FROM app.conversation_inputs i
                WHERE i.id=$1 AND i.conversation_id=$2 AND i.status='accepted' AND i.content_json::jsonb->>'text'<>'[已遗忘]'
                AND coalesce(i.content_json::jsonb->>'role','user')='user'
                AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.task_id=i.task_id))",id,&conv),
            _=>false
        };
        Ok(Some((body, user)))
    }
}

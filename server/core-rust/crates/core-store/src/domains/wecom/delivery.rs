use super::*;
use core_domain::domains::vault::VaultKey;
pub enum Intake {
    Ignore,
    Bound,
    Claim(String),
}
pub struct Outgoing<'a> {
    pub key: &'a str,
    pub chat: &'a str,
    pub answer: Option<&'a str>,
    pub card: bool,
}
pub enum Reservation {
    New(Uuid),
    Sent,
    Blocked,
}
#[derive(Clone)]
pub enum Outcome {
    Sent(Option<String>),
    Rejected,
    NotSent,
    Unknown,
}
#[derive(Debug, PartialEq, Eq)]
pub enum WecomDeliveryCheck {
    Allowed(Value),
    Defer,
    PermanentInvalid,
}
const ORIGIN: &str = "SELECT to_jsonb(o)-'wid' FROM app.personal_wecom_task_origins o WHERE o.wid=$1 AND o.task_id=ANY($2) ORDER BY array_position($2,o.task_id) LIMIT 1";
const APPROVAL: &str = "SELECT jsonb_build_object('id',a.id,'status',a.status,'expires',a.expires_at,'argument_hash',a.argument_hash,'task_id',t.task_id,'tool_name',t.tool_name,'arguments_json',t.arguments_json,'policy',t.authorization_snapshot_json) FROM app.approvals a JOIN app.tool_calls t ON t.wid=a.wid AND t.id=a.tool_call_id WHERE a.wid=$1 AND a.id=$2 AND NOT EXISTS
    (SELECT FROM app.approval_reviews r WHERE r.wid=a.wid AND r.request_id=a.id AND r.source='NexBot' AND r.deadline>$3)";
impl<M: Send> PgTx<M> {
    pub async fn wecom_origin(&mut self, task: &str) -> Result<Option<Value>> {
        let ids = crate::domains::runtime::bridge::channel_tasks(self, task, true).await?;
        self.wecom_lineage_origin(&ids).await
    }
    pub(crate) async fn wecom_lineage_origin(&mut self, ids: &[String]) -> Result<Option<Value>> {
        Ok(one!(self, ORIGIN, ids))
    }
    pub async fn wecom_visible(&mut self, task: &str) -> Result<bool> {
        Ok(one!(self,"SELECT to_jsonb(t.id) FROM app.tasks t JOIN app.conversations c ON c.wid=t.wid AND c.id=t.conversation_id WHERE t.wid=$1 AND t.id=$2 AND c.status<>'deleted' AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=t.wid AND f.task_id=t.id)",task).is_some())
    }
    pub async fn wecom_authorization(&mut self, task: &str) -> Result<Option<bool>> {
        let Some(o) = self.wecom_origin(task).await? else {
            return Ok(None);
        };
        Ok(Some(self.check_wecom_origin(task, &o).await?))
    }
    pub(crate) async fn check_wecom_origin(&mut self, task: &str, o: &Value) -> Result<bool> {
        let app = one!(
            self,
            &format!(
                "{APP} AND a.connector_id=$2 AND a.receiver_generation=$3 AND a.bot_id=$4 AND a.owner_userid=$5 AND c.enabled=1 AND b.status='active' AND a.connection='connected'"
            ),
            o["connector_id"].as_str(),
            o["receiver_generation"].as_i64(),
            o["bot_id"].as_str(),
            o["sender_userid"].as_str()
        );
        Ok(app.is_some()
            && self.wecom_visible(task).await?
            && self.wecom_visible(s(&o["task_id"])).await?)
    }
    pub async fn wecom_reply(&mut self, task: &str, seq: i64) -> Result<String> {
        Ok(one!(self,"SELECT to_jsonb(coalesce(req_id,'')) FROM app.personal_wecom_messages WHERE wid=$1 AND task_id=$2 AND state='completed' AND input_seq<$3 ORDER BY input_seq DESC LIMIT 1",task,seq).and_then(|v|v.as_str().map(String::from)).unwrap_or_default())
    }
    pub async fn wecom_approval(&mut self, id: &str, key: &VaultKey) -> Result<(Value, Value)> {
        let row = one!(self, APPROVAL, id, now()).ok_or(CoreError::NotFound)?;
        let tool = s(&row["tool_name"]);
        let args = s(&row["arguments_json"]);
        let masks = self.vault_masks(key).await?;
        let payload = approval(
            &row,
            masks.redact(tool) != tool || masks.redact(args) != args,
        );
        Ok((row, payload))
    }
    pub async fn wecom_answers(&mut self, id: &str, after: (i64, i64)) -> Result<Vec<Value>> {
        Ok(all!(self,"SELECT jsonb_build_object('id',m.id,'task_id',m.task_id,'role',m.role,'content',m.content,'report',j.id,'audience',t.audience,'seq',m.seq,'time',m.created_ms,'pos',m.legacy_seq)
        FROM app.wecom_queue q JOIN app.message m ON m.wid=q.wid AND m.id=q.id
        LEFT JOIN app.agent_job_reports j ON j.wid=m.wid AND j.task_id=m.task_id AND j.message_id=m.id AND m.source_key='job-report:'||j.id
        LEFT JOIN app.agent_topics t ON t.wid=m.wid AND t.conversation_id=m.conversation_id
        JOIN app.personal_wecom_apps w ON w.wid=m.wid AND w.connector_id=$2
        LEFT JOIN app.personal_wecom_task_origins o ON o.wid=m.wid AND o.task_id=m.task_id
        WHERE q.wid=$1 AND q.connector_id=$2 AND q.kind='answer' AND q.generation=w.receiver_generation AND (q.created_at,q.position)>($3,$4)
        AND m.deleted_ms IS NULL AND m.content<>'[已遗忘]' AND m.role IN ('assistant','system')
        AND (m.conversation_id IS NULL OR NOT EXISTS(SELECT FROM app.conversations c WHERE c.wid=m.wid AND c.id=m.conversation_id AND c.status='deleted'))
        AND (m.task_id IS NULL OR NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=m.wid AND f.task_id=m.task_id))
        AND NOT EXISTS(SELECT FROM app.chat_hidden_messages h WHERE h.id=m.id)
        AND ((o.connector_id=w.connector_id AND o.receiver_generation=w.receiver_generation AND ((m.role='assistant' AND m.kind='message' AND m.source_key LIKE 'answer:%') OR (m.role='system' AND m.kind='error'))) OR j.id IS NOT NULL)
        AND NOT EXISTS(SELECT FROM app.personal_wecom_outbound x WHERE x.wid=m.wid AND x.answer_id=m.id AND (x.state IN ('unknown','sending','closed') OR (x.state='retry' AND x.retry_at>$5) OR (x.state='sent' AND x.source_key='answer:'||m.id)))
        ORDER BY q.created_at,q.position LIMIT 32",id,after.0,after.1,now()))
    }
    pub async fn wecom_pending(&mut self, connector: &str, after: &str) -> Result<Vec<Value>> {
        Ok(all!(
            self,
            "SELECT to_jsonb(a.id) FROM app.wecom_queue q
             JOIN app.personal_wecom_apps w ON w.wid=q.wid AND w.connector_id=q.connector_id AND w.receiver_generation=q.generation
             JOIN app.approvals a ON a.wid=q.wid AND a.id=q.id
             WHERE q.wid=$1 AND q.kind='approval' AND q.connector_id=$4 AND q.id>$2
             AND NOT EXISTS (SELECT FROM app.approval_reviews r WHERE r.wid=a.wid
                   AND r.source='NexBot' AND r.request_id=a.id AND r.deadline>$3)
             AND a.status='pending' AND a.expires_at>$3 AND NOT EXISTS(SELECT FROM app.personal_wecom_outbound x WHERE x.wid=a.wid AND x.source_key='approval:'||a.id AND (x.state<>'retry' OR x.retry_at>$3)) ORDER BY q.id LIMIT 32",
            after,
            now(),connector
        ))
    }
}
impl PgWrite {
    pub async fn wecom_receive(
        &mut self,
        r: &Receiver,
        m: &Incoming,
        key: &WorkspaceCipher,
    ) -> Result<Intake> {
        let row = self.wecom_live(r).await?;
        let binding = row["owner_userid"].is_null();
        if if binding {
            m.group || m.content.len() != 6 || !m.content.bytes().all(|c| c.is_ascii_digit())
        } else {
            row["owner_userid"] != m.sender
        } {
            return Err(CoreError::Forbidden);
        }
        let token = Uuid::new_v4().to_string();
        let at = now();
        if run!(self,"INSERT INTO app.personal_wecom_messages AS x(wid,message_id,wecom_bot_id,chat_id,chat_type,req_id,sender_userid,created_at,state,lease_until,lease_token,receiver_generation)
        VALUES($1,$2,$3,$4,$5,nullif($6,''),$7,$8,'processing',$9,$10,$11)
        ON CONFLICT(wid,wecom_bot_id,message_id) DO UPDATE SET state='processing',created_at=excluded.created_at,lease_until=excluded.lease_until,lease_token=excluded.lease_token,req_id=excluded.req_id WHERE x.chat_id=excluded.chat_id AND x.chat_type=excluded.chat_type AND x.sender_userid=excluded.sender_userid AND x.receiver_generation=excluded.receiver_generation AND (x.state='failed' OR x.lease_until<=excluded.created_at)",&m.id,&r.account,&m.chat,if m.group{"group"}else{"single"},&m.request,&m.sender,at,at+300000,&token,r.generation)==0{return Ok(Intake::Ignore)}
        if binding {
            self.wecom_finish(r, m, &token, true, None).await?;
            if let Some(cipher) = row["bind_code"].as_str()
                && row["bind_expires_at"].as_i64().unwrap_or(0) > at
            {
                if key.decrypt(cipher)?.as_str() == m.content {
                    run!(
                        self,
                        "UPDATE app.personal_wecom_apps SET owner_userid=$3,bind_code=NULL,bind_expires_at=NULL WHERE wid=$1 AND connector_id=$2",
                        &r.id,
                        &m.sender
                    );
                    return Ok(Intake::Bound);
                }
                run!(
                    self,
                    "UPDATE app.personal_wecom_apps SET bind_attempts=bind_attempts+1,bind_code=CASE WHEN bind_attempts>=9 THEN NULL ELSE bind_code END WHERE wid=$1 AND connector_id=$2",
                    &r.id
                );
            }
            return Ok(Intake::Ignore);
        }
        if one!(self,"SELECT to_jsonb(client_id) FROM app.agent_topic_inputs WHERE wid=$1 AND client_id=$2 AND bot_id=$3",m.client_id(r),&r.bot).is_some(){
            self.wecom_finish(r,m,&token,true,None).await?;
            return Ok(Intake::Ignore)
        }
        Ok(Intake::Claim(token))
    }
    pub async fn wecom_finish(
        &mut self,
        r: &Receiver,
        m: &Incoming,
        token: &str,
        ok: bool,
        accepted: Option<(&str, i64)>,
    ) -> Result<()> {
        if run!(
            self,
            "UPDATE app.personal_wecom_messages SET state=$5,task_id=$6,input_seq=$7,lease_until=NULL,lease_token=NULL WHERE wid=$1 AND wecom_bot_id=$2 AND message_id=$3 AND lease_token=$4 AND receiver_generation=$8 AND lease_until>$9",
            &r.account,
            &m.id,
            token,
            if ok { "completed" } else { "failed" },
            accepted.map(|a| a.0),
            accepted.map(|a| a.1),
            r.generation,
            now()
        ) != 1
        {
            return Err(invalid("消息租约已变化"));
        }
        Ok(())
    }
    pub async fn wecom_accept(
        &mut self,
        r: &Receiver,
        m: &Incoming,
        token: &str,
        content: &str,
        session: &str,
        hooks: &Services,
    ) -> Result<String> {
        if self.wecom_live(r).await?["owner_userid"] != m.sender {
            return Err(CoreError::Forbidden);
        }
        let client = m.client_id(r);
        let previous = if m.group {
            None
        } else {
            one!(self,"SELECT to_jsonb(c.id) FROM app.personal_wecom_task_origins o JOIN app.tasks t ON t.wid=o.wid AND t.id=o.task_id JOIN app.conversations c ON c.wid=t.wid AND c.id=t.conversation_id
        WHERE o.wid=$1 AND o.connector_id=$2 AND o.receiver_generation=$3 AND o.sender_userid=$4 AND o.chat_id=$5 AND o.chat_type='single' AND c.status='open'
        AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=o.wid AND f.task_id=t.id)
        ORDER BY o.legacy_seq DESC LIMIT 1",&r.id,r.generation,&m.sender,&m.chat)
        };
        let mut conversation = previous.as_ref().map(s).unwrap_or("").to_string();
        if !conversation.is_empty() && one!(self,"SELECT to_jsonb(t.id) FROM app.tasks t WHERE t.wid=$1 AND t.conversation_id=$2 AND t.ended_at IS NULL AND NOT EXISTS(SELECT FROM app.personal_wecom_task_origins o WHERE o.wid=t.wid AND o.task_id=t.id AND o.connector_id=$3 AND o.receiver_generation=$4 AND o.sender_userid=$5 AND o.chat_id=$6 AND o.chat_type='single' AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=o.wid AND f.task_id=o.task_id)) LIMIT 1",&conversation,&r.id,r.generation,&m.sender,&m.chat).is_some(){conversation.clear()}
        let kind = if m.group { "group" } else { "single" };
        if conversation.is_empty() {
            conversation = self
                .open_conversation(
                    &r.bot,
                    &core_domain::domains::conversations::prefix(content, 60),
                )
                .await?;
            run!(
                self,
                "INSERT INTO app.agent_topics(wid,conversation_id,bot_id,audience,source_context,created_at) VALUES($1,$2,$3,$4,$5,$6)",
                &conversation,
                &r.bot,
                if m.group { "public" } else { "private" },
                canonical(
                    &json!({"channel":"wecom","connectorId":r.id,"chatId":m.chat,"chatType":kind})
                ),
                now()
            );
        }
        let task = self
            .accept_chat(&conversation, content, &client, session, None, hooks)
            .await?;
        run!(
            self,
            "INSERT INTO app.personal_wecom_task_origins(wid,task_id,connector_id,bot_id,receiver_generation,chat_id,chat_type,sender_userid) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(wid,task_id) DO NOTHING",
            &task,
            &r.id,
            &r.bot,
            r.generation,
            &m.chat,
            kind,
            &m.sender
        );
        run!(
            self,
            "INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key) VALUES($1,$2,$3,'owner','owner-task:'||$2) ON CONFLICT DO NOTHING",
            &task,
            &r.bot
        );
        let message = self
            .publish_input(Publication {
                bot: &r.bot,
                role: "user",
                kind: "message",
                content,
                source: &format!("agent-input:{}:{client}", r.bot),
                task: Some(&task),
                conversation: Some(&conversation),
                sender: None,
            })
            .await?;
        run!(
            self,
            "INSERT INTO app.agent_topic_inputs(wid,bot_id,client_id,request_hash,conversation_id,message_id,content,session_id,status,task_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,'accepted',$9)",
            &r.bot,
            &client,
            hash(content),
            &conversation,
            &message,
            content,
            session,
            &task
        );
        let seq = one!(
            self,
            "SELECT to_jsonb(seq) FROM app.message WHERE wid=$1 AND id=$2",
            &message
        )
        .and_then(|v| v.as_i64())
        .ok_or(CoreError::Conflict)?;
        self.wecom_finish(r, m, token, true, Some((&task, seq)))
            .await?;
        Ok(message)
    }
    pub async fn wecom_check_delivery(
        &mut self,
        r: &Receiver,
        task: &str,
        row: Option<&Value>,
    ) -> Result<WecomDeliveryCheck> {
        let app = self.wecom_live(r).await?;
        let Some(o) = self.wecom_origin(task).await? else {
            return Ok(WecomDeliveryCheck::PermanentInvalid);
        };
        if o["connector_id"] != r.id
            || o["bot_id"] != r.bot
            || o["receiver_generation"] != r.generation
        {
            return Ok(WecomDeliveryCheck::PermanentInvalid);
        }
        if o["sender_userid"] != app["owner_userid"] {
            return Ok(
                if o["sender_userid"].is_null() || app["owner_userid"].is_string() {
                    WecomDeliveryCheck::PermanentInvalid
                } else {
                    WecomDeliveryCheck::Defer
                },
            );
        }
        if !self.wecom_visible(task).await? || !self.wecom_visible(s(&o["task_id"])).await? {
            return Ok(WecomDeliveryCheck::PermanentInvalid);
        }
        if let Some(v) = row {
            if v["report"].is_string() && o["chat_type"] == "group" && v["audience"] != "public" {
                return Ok(WecomDeliveryCheck::PermanentInvalid);
            }
            let live = one!(
                self,
                "SELECT to_jsonb(m.content)
                 FROM app.message m
                 LEFT JOIN app.conversations c ON c.wid=m.wid AND c.id=m.conversation_id
                 WHERE m.wid=$1 AND m.id=$2
                   AND m.content<>'[已遗忘]'
                   AND m.deleted_ms IS NULL
                   AND (m.conversation_id IS NULL OR c.status<>'deleted')
                   AND NOT EXISTS(SELECT FROM app.chat_hidden_messages h WHERE h.id=m.id)",
                s(&v["id"])
            );
            let Some(current) = live else {
                return Ok(WecomDeliveryCheck::PermanentInvalid);
            };
            if current != v["content"] {
                return Ok(WecomDeliveryCheck::Defer);
            }
        }
        Ok(WecomDeliveryCheck::Allowed(o))
    }
    pub async fn wecom_allowed(
        &mut self,
        r: &Receiver,
        task: &str,
        row: Option<&Value>,
    ) -> Result<Value> {
        match self.wecom_check_delivery(r, task, row).await? {
            WecomDeliveryCheck::Allowed(o) => Ok(o),
            WecomDeliveryCheck::Defer | WecomDeliveryCheck::PermanentInvalid => {
                Err(CoreError::Forbidden)
            }
        }
    }
    pub async fn wecom_approval_missing(&mut self, id: &str) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT NOT EXISTS (
                 SELECT FROM app.approvals a
                 JOIN app.tool_calls t ON t.wid=a.wid AND t.id=a.tool_call_id
                 WHERE a.wid=$1 AND a.id=$2
             )",
        )
        .bind(self.context().wid())
        .bind(id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn wecom_dequeue_invalid(
        &mut self,
        r: &Receiver,
        kind: &str,
        id: &str,
    ) -> Result<bool> {
        if !matches!(kind, "answer" | "approval") {
            return Err(CoreError::Invalid);
        }
        Ok(run!(
            self,
            "DELETE FROM app.wecom_queue
             WHERE wid=$1 AND kind=$2 AND id=$3 AND connector_id=$4 AND generation=$5",
            kind,
            id,
            &r.id,
            r.generation
        ) == 1)
    }
    pub async fn wecom_card(&mut self, r: &Receiver, user: &str, id: &str) -> Result<()> {
        one!(self,"SELECT to_jsonb(source_key) FROM app.personal_wecom_outbound WHERE wid=$1 AND source_key=$2 AND wecom_bot_id=$3 AND chat_id=$4 AND actionable AND state IN ('sent','unknown','sending') AND (receiver_generation IS NULL OR receiver_generation=$5)",format!("approval:{id}"),&r.account,user,r.generation).ok_or(CoreError::Forbidden)?;
        // A validated click proves this card reached its intended owner.
        // The caller commits this acknowledgement with the decision.
        run!(
            self,
            "UPDATE app.personal_wecom_outbound SET state='sent'
                   WHERE wid=$1 AND source_key=$2 AND wecom_bot_id=$3 AND chat_id=$4
                     AND actionable AND state='unknown' AND receiver_generation=$5",
            format!("approval:{id}"),
            &r.account,
            user,
            r.generation
        );
        Ok(())
    }
    pub async fn wecom_reserve(&mut self, r: &Receiver, send: Outgoing<'_>) -> Result<Reservation> {
        self.wecom_live(r).await?;
        let attempt = Uuid::new_v4();
        let epoch = self.fence().epoch() as i64;
        if run!(self,"INSERT INTO app.personal_wecom_outbound AS x(wid,source_key,wecom_bot_id,chat_id,created_at,answer_id,actionable,attempt_id,claim_epoch,receiver_generation)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)
        ON CONFLICT(wid,source_key) DO UPDATE SET state='sending',retry_at=NULL,created_at=excluded.created_at,actionable=excluded.actionable,attempt_id=excluded.attempt_id,claim_epoch=excluded.claim_epoch,receiver_generation=excluded.receiver_generation WHERE x.state='retry' AND x.retry_at<=excluded.created_at AND x.wecom_bot_id=excluded.wecom_bot_id AND x.chat_id=excluded.chat_id AND (x.receiver_generation IS NULL OR x.receiver_generation=excluded.receiver_generation)",send.key,&r.account,send.chat,now(),send.answer,send.card,attempt,epoch,r.generation)==1{return Ok(Reservation::New(attempt))}
        Ok(if one!(self,"SELECT to_jsonb(source_key) FROM app.personal_wecom_outbound WHERE wid=$1 AND source_key=$2 AND state='sent' AND wecom_bot_id=$3 AND chat_id=$4",send.key,&r.account,send.chat).is_some(){Reservation::Sent}else{Reservation::Blocked})
    }
    pub async fn wecom_receipt(
        &mut self,
        key: &str,
        attempt: Uuid,
        outcome: Outcome,
    ) -> Result<()> {
        let epoch = self.fence().epoch() as i64;
        let (state, message, at) = match outcome {
            Outcome::NotSent => ("retry", None, Some(now())),
            Outcome::Sent(m) => ("sent", m, None),
            Outcome::Rejected => ("retry", None, Some(now() + 60000)),
            Outcome::Unknown => ("unknown", None, None),
        };
        if run!(
            self,
            "UPDATE app.personal_wecom_outbound SET state=$5,message_id=$6,retry_at=$7 WHERE wid=$1 AND source_key=$2 AND attempt_id=$3 AND claim_epoch=$4 AND (state='sending' OR (state='unknown' AND $5 IN ('sent','retry')))",
            key,
            attempt,
            epoch,
            state,
            &message,
            at
        ) != 1
            && one!(
                self,
                "SELECT to_jsonb(source_key) FROM app.personal_wecom_outbound
             WHERE wid=$1 AND source_key=$2 AND attempt_id=$3 AND claim_epoch=$4
               AND state=$5 AND message_id IS NOT DISTINCT FROM $6",
                key,
                attempt,
                epoch,
                state,
                &message
            )
            .is_none()
        {
            // Exact replay after an ambiguous COMMIT is a no-op. Do not
            // move retry_at, advance the queue again or accept an old ACK.
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    // The locked ctids only live within each statement. A TID scan avoids
    // joining the bounded batch back against the entire workspace history.
    pub async fn wecom_maintain(&mut self, recover: bool) -> Result<bool> {
        let at = now();
        let n = run!(
            self,
            "UPDATE app.personal_wecom_outbound SET state='unknown' WHERE wid=$1 AND ctid = ANY(ARRAY(SELECT ctid FROM app.personal_wecom_outbound WHERE wid=$1 AND state='sending' AND ($2 OR created_at<$3) ORDER BY created_at LIMIT 256 FOR UPDATE SKIP LOCKED))",
            recover,
            at - 60000
        );
        let m = run!(
            self,
            "DELETE FROM app.personal_wecom_messages WHERE wid=$1 AND ctid = ANY(ARRAY(SELECT ctid FROM app.personal_wecom_messages WHERE wid=$1 AND created_at<$2 AND (state<>'processing' OR lease_until<=$3) ORDER BY created_at LIMIT 256 FOR UPDATE SKIP LOCKED))",
            at - 86400000,
            at
        );
        let k = run!(
            self,
            "DELETE FROM app.wecom_queue q
             USING (
               SELECT q.kind,q.id FROM app.wecom_queue q
               JOIN app.personal_wecom_apps w ON w.wid=q.wid AND w.connector_id=q.connector_id
               LEFT JOIN app.message m ON q.kind='answer' AND m.wid=q.wid AND m.id=q.id
               LEFT JOIN app.approvals a ON q.kind='approval' AND a.wid=q.wid AND a.id=q.id
               WHERE q.wid=$1 AND (
                 q.generation<w.receiver_generation
                 OR (q.kind='answer' AND (
                   m.id IS NULL OR m.deleted_ms IS NOT NULL OR m.content='[已遗忘]'
                   OR (m.conversation_id IS NOT NULL AND EXISTS(
                     SELECT FROM app.conversations c WHERE c.wid=m.wid AND c.id=m.conversation_id AND c.status='deleted'))
                   OR (m.task_id IS NOT NULL AND EXISTS(
                     SELECT FROM app.memory_forgotten_tasks f WHERE f.wid=m.wid AND f.task_id=m.task_id))
                   OR EXISTS(SELECT FROM app.chat_hidden_messages h WHERE h.id=m.id)
                 ))
                 OR (q.kind='approval' AND (a.id IS NULL OR a.status<>'pending' OR a.expires_at<=$2))
               )
               ORDER BY q.kind,q.id LIMIT 256
             ) dead
             WHERE q.wid=$1 AND q.kind=dead.kind AND q.id=dead.id",
            at
        );
        Ok(n == 256 || m == 256 || k == 256)
    }
}

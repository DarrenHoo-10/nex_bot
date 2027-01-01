use super::*;
use core_domain::domains::cli_sessions::auto_context as rules;
use core_domain::legacy_digest::{JsValue, hash, json_stringify};

fn fingerprint(key: &str, input: &Value) -> Result<String> {
    let mut v = json!({"key":key,"delivery":input["delivery"],"text":input["text"]});
    for k in [
        "pasteRanges",
        "claudeSettings",
        "regenerate",
        "revisesMessageId",
        "questionId",
        "interruptWaiting",
    ] {
        if let Some(item) = input.get(k).filter(|x| !x.is_null() && x != &false) {
            v[if k == "revisesMessageId" {
                "revises"
            } else {
                k
            }] = item.clone()
        }
    }
    let js: JsValue = serde_json::from_value(v).map_err(|_| CoreError::Invalid)?;
    json_stringify(&js).ok_or(CoreError::Invalid)
}
fn uid() -> String {
    Uuid::new_v4().to_string()
}
fn text(v: &Value) -> Result<&str> {
    let s = field(v, "text")?;
    if s.is_empty() {
        return Err(CoreError::Invalid);
    }
    if s.len() > 32768 {
        return Err(CoreError::TooLarge);
    }
    Ok(s)
}
fn public_status(s: &str) -> &str {
    if s == "uncertain" { "claimed" } else { s }
}
fn entry(mut row: Value, cipher: &WorkspaceCipher) -> Result<Value> {
    let b: Value = cipher.decrypt_json(field(&row, "body")?)?;
    let s = field(&row, "status")?;
    let mut v = json!({"id":row["id"],"seq":row["seq"],"text":b["text"],"status":public_status(s),"version":row["version"],"createdAt":row["created_at"],"updatedAt":row["updated_at"],"delivery":row["delivery"],"clientMessageId":row["client_message_id"]});
    if row["seq"] == 0 {
        v["command"] = json!("compact")
    }
    if !row["revises_message_id"].is_null() {
        v["revisesMessageId"] = row["revises_message_id"].take()
    }
    if let Some(p) = b.get("pasteRanges") {
        v["pasteRanges"] = p.clone()
    }
    if v["status"] == "failed" {
        v["errorMessage"] = json!("发送失败");
        if let Ok(code) =
            serde_json::from_value::<core_wire::public::CliErrorCode>(row["error_code"].clone())
        {
            v["errorCode"] = json!(code);
        }
    }
    Ok(v)
}

pub struct Dispatch {
    pub device: String,
    pub id: String,
    pub op: String,
    pub args: Value,
    pub timeout: i64,
}

// Legacy imports can have the deduplication key without the originating
// operation. Keep the receipt and its unknown outcome, but do not present
// it as an actively claimed delivery. A paused queue must stay actionable.
pub(super) const LIVE_ENTRIES: &str = "SELECT to_jsonb(q) FROM app.cli_agent_outbox q
WHERE q.wid=app.current_wid() AND q.workbench_id=$1 AND q.status NOT IN ('confirmed','withdrawn')
 AND NOT (q.status='uncertain' AND q.op_id IS NOT NULL
 AND EXISTS (SELECT FROM app.cli_agent_queue_state s WHERE s.wid=q.wid
             AND s.workbench_id=q.workbench_id AND s.paused=0)
 AND NOT EXISTS (SELECT FROM app.cli_agent_ops o WHERE o.wid=q.wid AND o.id=q.op_id)
 AND NOT EXISTS (SELECT FROM app.cli_op_receipts r WHERE r.wid=q.wid AND r.op_id=q.op_id)
 AND NOT EXISTS (SELECT FROM app.cli_input_proofs p WHERE p.wid=q.wid AND p.entry_id=q.id))
ORDER BY q.seq,q.id LIMIT 200";

// Start with the sparse pending set. The bounded lookups below keep a
// workspace with thousands of dormant sessions off the one-second hot path.
pub(super) const READY_HEADS:&str="WITH candidates AS MATERIALIZED (
    SELECT DISTINCT workbench_id FROM app.cli_agent_outbox
    WHERE wid=app.current_wid() AND status='pending'
)
SELECT w.session_key FROM candidates c
JOIN LATERAL (
  SELECT wid,id,session_key,pending_handoff_json FROM app.cli_agent_workbench
  WHERE wid=app.current_wid() AND id=c.workbench_id AND device_id=ANY($1) AND deleted_at IS NULL AND archived=0
  LIMIT 1
) w ON true
JOIN LATERAL (
  SELECT 1 FROM app.cli_agent_queue_state WHERE wid=w.wid AND workbench_id=w.id AND paused=0 LIMIT 1
) q ON true
LEFT JOIN LATERAL (
  SELECT state FROM app.cli_agent_sessions WHERE wid=w.wid AND key=w.session_key LIMIT 1
) s ON true
JOIN LATERAL (
  SELECT status,created_at,delivery,revises_message_id FROM app.cli_agent_outbox o
  WHERE o.wid=w.wid AND o.workbench_id=w.id AND o.status IN ('pending','claimed')
  ORDER BY CASE WHEN status='claimed' THEN 0 WHEN revises_message_id IS NOT NULL
    OR delivery='steer' AND s.state IN ('running','waiting') THEN 1 ELSE 2 END,seq,id LIMIT 1
) h ON h.status='pending'
WHERE NOT EXISTS(SELECT FROM app.cli_board_changes g WHERE g.wid=w.wid AND g.workbench_id=w.id)
 AND (h.delivery='steer' AND s.state IN ('running','waiting') OR h.revises_message_id IS NOT NULL OR NOT EXISTS(SELECT FROM app.cli_turn_wait t WHERE t.wid=w.wid AND t.session_key=w.session_key))
 AND (w.pending_handoff_json IS NOT NULL OR s.state='idle' OR ((h.delivery='steer' OR h.revises_message_id IS NOT NULL) AND s.state IN ('running','waiting')))
 AND (w.pending_handoff_json IS NOT NULL OR h.delivery='steer' OR h.revises_message_id IS NOT NULL
      OR NOT EXISTS(SELECT FROM app.cli_agent_requests a WHERE a.wid=w.wid
        AND a.session_key=w.session_key AND a.status='pending' AND a.expires_at>$2))
ORDER BY h.created_at,w.id LIMIT 32";

impl<M> PgTx<M> {
    pub async fn cli_entry_view(&mut self, id: &str, c: &WorkspaceCipher) -> Result<Value> {
        let row: Value = sqlx::query_scalar(
            "SELECT to_jsonb(q) FROM app.cli_agent_outbox q WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::NotFound)?;
        Ok(json!({"entry":entry(row,c)?}))
    }
    pub async fn cli_queue(&mut self, key: &str, cipher: &WorkspaceCipher) -> Result<Value> {
        let board:Option<(String,Option<String>,i64,Option<String>)>=sqlx::query_as("SELECT w.id,w.session_key,coalesce(q.paused,0),q.pause_reason FROM app.cli_agent_workbench w LEFT JOIN app.cli_agent_queue_state q ON q.wid=w.wid AND q.workbench_id=w.id WHERE w.wid=app.current_wid() AND (w.id=$1 OR w.session_key=$1) AND w.deleted_at IS NULL ORDER BY w.updated_at DESC,w.legacy_seq DESC LIMIT 1")
 .bind(key).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((wb, k, p, reason)) = board else {
            if session_key(key).is_none() || !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1)").bind(key).fetch_one(self.connection()).await.map_err(db_error)? {
                return Err(CoreError::NotFound);
            }
            let id = hash(key);
            return Ok(json!({"workbenchId":id,"sessionKey":key,"paused":false,"entries":[]}));
        };
        // The old parser rejects both null and empty session keys.
        let k = k
            .filter(|k| session_key(k).is_some())
            .ok_or(CoreError::NotFound)?;
        let rows: Vec<Value> = sqlx::query_scalar(LIVE_ENTRIES)
            .bind(&wb)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        let mut view = json!({"workbenchId":wb,"sessionKey":k,"paused":p!=0,"entries":rows.into_iter().map(|r|entry(r,cipher)).collect::<Result<Vec<_>>>()?});
        let changes = self.cli_unresolved_changes(&wb).await?;
        if !changes.is_empty() {
            view["unresolvedChanges"] = Value::Array(changes);
        }
        if let Some(r) = reason.filter(|s| !s.starts_with("uncertain")) {
            view["pauseReason"] = json!(r)
        }
        Ok(view)
    }
    pub async fn cli_send_receipt(&mut self, key: &str, req: &str, client: &str) -> Result<Value> {
        let (id,status,version,op):(String,String,i64,Option<String>)=sqlx::query_as("SELECT id,status,version,op_id FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2 AND client_message_id=$3
            AND (status<>'withdrawn' OR error_code IS DISTINCT FROM 'not_sent')")
 .bind(key).bind(req).bind(client).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        let mut v = json!({"messageId":id,"operationId":op,"status":public_status(&status),"version":version,"queued":!matches!(status.as_str(),"sent"|"confirmed")});
        if status == "failed" {
            v["errorMessage"] = json!("发送失败")
        }
        Ok(v)
    }
    pub async fn cli_delivery(&mut self, id: &str, c: &WorkspaceCipher) -> Result<(Value, bool)> {
        let row: Value = sqlx::query_scalar(
            "SELECT to_jsonb(o) FROM app.cli_agent_outbox o WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::NotFound)?;
        let status = field(&row, "status")?;
        let queued = !matches!(status, "sent" | "confirmed");
        let mut v = json!({"messageId":id,"operationId":row["op_id"],"version":row["version"],"status":public_status(status),"queued":queued,"turn":0,"started":!queued});
        let mut waiting = status == "claimed";
        if matches!(status, "sent" | "pending") {
            let b: Value = c.decrypt_json(field(&row, "body")?)?;
            if status == "sent" {
                for k in ["delivery", "nativeQueued", "held"] {
                    if let Some(value) = b.get(k) {
                        v[k] = value.clone()
                    }
                }
            }
            waiting |= status == "pending" && b["afterInterrupt"].is_string();
        } else if status == "failed" {
            v["errorMessage"] = json!("发送失败");
            if let Ok(code) =
                serde_json::from_value::<core_wire::public::CliErrorCode>(row["error_code"].clone())
            {
                v["errorCode"] = json!(code);
            }
        }
        Ok((v, waiting))
    }
    /// The queue also owns interrupted handoffs, operation deadlines and
    /// image registration. A disconnected device can still have recovery work.
    /// A paused queue or uncertainty without a definitive receipt cannot make
    /// progress on a timer. Resume, edit and receipt commits wake us instead.
    pub async fn cli_queue_active(&mut self) -> Result<bool> {
        sqlx::query_scalar("SELECT
            EXISTS(SELECT FROM app.cli_agent_ops WHERE wid=app.current_wid() AND status='sent')
            OR EXISTS(SELECT FROM app.cli_agent_outbox q
                JOIN app.cli_agent_queue_state s USING (wid,workbench_id)
                WHERE q.wid=app.current_wid() AND q.status='pending' AND s.paused=0)
            OR EXISTS(SELECT FROM app.cli_agent_outbox q
                WHERE q.wid=app.current_wid() AND q.status='claimed' AND q.op_id IS NOT NULL)
            OR EXISTS(SELECT FROM app.cli_agent_outbox q
                JOIN app.cli_agent_ops o ON o.wid=q.wid AND o.id=q.op_id
                WHERE q.wid=app.current_wid() AND q.status='uncertain'
                  AND (o.status='succeeded' OR (o.status='failed' AND o.error_code<>'unknown')))
            OR EXISTS(SELECT FROM app.cli_bridge_images WHERE wid=app.current_wid())
            OR EXISTS(SELECT FROM app.cli_board_changes WHERE wid=app.current_wid())
            OR EXISTS(SELECT FROM app.cli_agent_abandoned_starts WHERE wid=app.current_wid() AND stopped=0)")
            .fetch_one(self.connection()).await.map_err(db_error)
    }

    pub async fn cli_heads(&mut self, devices: &[String]) -> Result<Vec<String>> {
        if devices.is_empty() {
            return Ok(vec![]);
        }
        sqlx::query_scalar(READY_HEADS)
            .bind(devices)
            .bind(now_ms())
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }
}
impl PgWrite {
    pub async fn cli_board_id(&mut self, key: &str) -> Result<String> {
        if let Some(board) = self.cli_resolve_board(key).await? {
            let id = field(&board, "id")?;
            self.cli_lock_board(id).await?;
            return Ok(id.to_owned());
        }
        let s:Value=sqlx::query_scalar("SELECT to_jsonb(s) FROM app.cli_agent_sessions s WHERE wid=app.current_wid() AND key=$1 FOR UPDATE").bind(key).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        if let Some(id)=sqlx::query_scalar("SELECT id FROM app.cli_agent_workbench WHERE wid=app.current_wid() AND session_key=$1 AND deleted_at IS NULL ORDER BY updated_at DESC,legacy_seq DESC LIMIT 1 FOR UPDATE").bind(key).fetch_optional(self.connection()).await.map_err(db_error)?{return Ok(id)}
        let id = uid();
        // A workbench title is a user override. Leave it empty so the native title can evolve.
        sqlx::query(
            "INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,cwd,created_at,updated_at)
             VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$6)",
        )
        .bind(&id)
        .bind(key)
        .bind(field(&s, "device_id")?)
        .bind(field(&s, "engine")?)
        .bind(field(&s, "cwd")?)
        .bind(now_ms())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(id)
    }
    pub async fn cli_submit(
        &mut self,
        key: &str,
        b: &Value,
        cipher: &WorkspaceCipher,
    ) -> Result<Value> {
        self.cli_submit_once(key, b, cipher).await.map(|(v, _)| v)
    }
    pub async fn cli_submit_once(
        &mut self,
        key: &str,
        b: &Value,
        cipher: &WorkspaceCipher,
    ) -> Result<(Value, bool)> {
        let value = text(b)?;
        if let Some(ranges) = b.get("pasteRanges") {
            paste_layout(value, ranges)?;
        }
        let req = field(b, "requestId")?;
        let client = field(b, "clientMessageId")?;
        let agent = messages::is_agent(b);
        if agent != req.starts_with(messages::ID_PREFIX)
            || agent != client.starts_with(messages::ID_PREFIX)
            || agent
                && (req != client || b["delivery"] != "queue" || !b["messageBinding"].is_object())
        {
            return Err(CoreError::Invalid);
        }
        if ![req, client]
            .iter()
            .all(|s| (1..=128).contains(&s.encode_utf16().count()))
            || !matches!(field(b, "delivery")?, "send" | "queue" | "steer")
        {
            return Err(CoreError::Invalid);
        }
        let wb = self.cli_board_id(key).await?;
        if self.cli_changing(&wb).await? {
            return Err(device_busy());
        }
        let board = self.cli_lock_board(&wb).await?;
        let key = field(&board, "session_key")?;
        if board["pending_handoff_json"].is_string()
            && (b["delivery"] == "steer"
                || b["regenerate"] == true
                || b.get("claudeSettings").is_some())
        {
            return Err(device_busy());
        }
        let shape = fingerprint(key, b)?;
        let digest = hash(&shape);
        if let Some(fp)=sqlx::query_scalar::<_,String>("SELECT fingerprint FROM app.cli_agent_send_requests WHERE wid=app.current_wid() AND request_id=$1").bind(req).fetch_optional(self.connection()).await.map_err(db_error)?{
 if fp!=shape&&fp!=digest{return Err(CoreError::Conflict)}
 return self.cli_send_receipt(key,req,client).await.map(|v|(v,false)).map_err(|e|if e==CoreError::NotFound{CoreError::Conflict}else{e})
 }
        if let Some(prior)=sqlx::query_scalar::<_,Value>("SELECT to_jsonb(q) FROM app.cli_agent_outbox q WHERE wid=app.current_wid() AND workbench_id=$1 AND client_message_id=$2 AND status<>'withdrawn'").bind(&wb).bind(client).fetch_optional(self.connection()).await.map_err(db_error)?{
 let stored:Value=cipher.decrypt_json(field(&prior,"body")?)?;
 if stored["claudeSettings"]!=b["claudeSettings"]||key.contains(":codex:")&&(stored["text"]!=b["text"]||prior["session_key"]!=key)||b["regenerate"]==true&&(stored["regenerate"]!=true||stored["text"]!=b["text"]||prior["revises_message_id"]!=b["revisesMessageId"]){return Err(CoreError::Conflict)}
 return self.cli_send_receipt(field(&prior,"session_key")?,field(&prior,"request_id")?,client).await.map(|v|(v,false))
 }
        let state: String = sqlx::query_scalar(
            "SELECT coalesce((SELECT state FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1),'stopped')",
        )
        .bind(key)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if b["delivery"] == "send"
            && b["regenerate"] != true
            && board["pending_handoff_json"].is_null()
        {
            if state == "stopped" {
                return Err(CoreError::Cli {
                    code: core_wire::public::CliErrorCode::Stopped,
                    message: "".into(),
                });
            }
            if matches!(state.as_str(), "running" | "waiting") && b.get("claudeSettings").is_none()
            {
                let compact:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND workbench_id=$1 AND seq=0 AND status IN ('pending','claimed'))")
                    .bind(&wb).fetch_one(self.connection()).await.map_err(db_error)?;
                if !compact {
                    return Err(device_busy());
                }
            }
        }
        if b["regenerate"] == true {
            if !matches!(state.as_str(), "running" | "waiting") {
                return Err(CoreError::Cli {
                    code: core_wire::public::CliErrorCode::TurnChanged,
                    message: "".into(),
                });
            }
            let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND workbench_id=$1 AND (revises_message_id=$2 AND status NOT IN ('failed','withdrawn') OR status='claimed'))")
 .bind(&wb).bind(field(b,"revisesMessageId")?).fetch_one(self.connection()).await.map_err(db_error)?;
            if exists {
                return Err(device_busy());
            }
        }
        if b["delivery"] == "steer" {
            self.cli_guidance(key, b, value).await?;
        }
        if b["delivery"]=="steer"&&sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.cli_agent_queue_state WHERE wid=app.current_wid() AND workbench_id=$1 AND pause_reason='stopped')")
 .bind(&wb).fetch_one(self.connection()).await.map_err(db_error)?{return Err(device_busy())}
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND workbench_id=$1 AND status='pending'").bind(&wb).fetch_one(self.connection()).await.map_err(db_error)?;
        if count >= 50 {
            return Err(device_busy());
        }
        let now = now_ms();
        let id = if agent { req.to_owned() } else { uid() };
        let seq:i64=sqlx::query_scalar("INSERT INTO app.cli_agent_queue_state AS q(wid,workbench_id,session_key,next_seq,updated_at) VALUES(app.current_wid(),$1,$2,2,$3)
 ON CONFLICT(wid,workbench_id) DO UPDATE SET next_seq=q.next_seq+1,updated_at=$3 RETURNING next_seq-1")
 .bind(&wb).bind(key).bind(now).fetch_one(self.connection()).await.map_err(db_error)?;
        sqlx::query("INSERT INTO app.cli_agent_outbox(wid,id,workbench_id,session_key,seq,client_message_id,request_id,body,revises_message_id,delivery,status,created_at,updated_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,'pending',$10,$10)")
 .bind(&id).bind(&wb).bind(key).bind(seq).bind(client).bind(req).bind(cipher.encrypt_json(b)?).bind(b["revisesMessageId"].as_str()).bind(field(b,"delivery")?).bind(now).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query(
            "INSERT INTO app.cli_agent_send_requests VALUES(app.current_wid(),$1,$2,$3,$4)",
        )
        .bind(req)
        .bind(digest)
        .bind(&id)
        .bind(now)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.notify_on_commit(crate::postgres::topics::CLI_QUEUE);
        self.cli_send_receipt(key, req, client)
            .await
            .map(|v| (v, true))
    }
    pub async fn cli_claim(
        &mut self,
        key: &str,
        socket: Uuid,
        via: Option<&str>,
        cipher: &WorkspaceCipher,
    ) -> Result<Option<Dispatch>> {
        self.cli_claim_for(key, socket, via, cipher, None).await
    }
    pub async fn cli_claim_with_prefix(
        &mut self,
        key: &str,
        socket: Uuid,
        via: Option<&str>,
        cipher: &WorkspaceCipher,
        first_send: Option<&FirstSendPrefix<'_>>,
    ) -> Result<(Option<Dispatch>, ClaimAutoContext)> {
        self.cli_claim_inner(key, socket, via, cipher, None, first_send)
            .await
    }
    pub async fn cli_claim_for(
        &mut self,
        key: &str,
        socket: Uuid,
        via: Option<&str>,
        cipher: &WorkspaceCipher,
        expected: Option<&str>,
    ) -> Result<Option<Dispatch>> {
        self.cli_claim_inner(key, socket, via, cipher, expected, None)
            .await
            .map(|(op, _)| op)
    }
    async fn cli_claim_inner(
        &mut self,
        key: &str,
        socket: Uuid,
        via: Option<&str>,
        cipher: &WorkspaceCipher,
        expected: Option<&str>,
        first_send: Option<&FirstSendPrefix<'_>>,
    ) -> Result<(Option<Dispatch>, ClaimAutoContext)> {
        let (device, r) = session_key(key).ok_or(CoreError::Invalid)?;
        let wb = self.cli_board_id(key).await?;
        let board = self.cli_lock_board(&wb).await?;
        if board["session_key"] != key || self.cli_changing(&wb).await? {
            return Ok((None, ClaimAutoContext::Preserve));
        }
        let handoff = board["pending_handoff_json"].is_string();
        if handoff && first_send.is_some() {
            return Ok((None, ClaimAutoContext::Disqualified));
        }
        if handoff && board["archived"] == 0 {
            let first:Option<String>=sqlx::query_scalar("SELECT o.id FROM app.cli_agent_outbox o JOIN app.cli_agent_queue_state q USING(wid,workbench_id) WHERE o.wid=app.current_wid() AND o.workbench_id=$1 AND q.paused=0 AND o.status='pending' AND o.seq<>0 AND NOT EXISTS(SELECT FROM app.cli_agent_outbox b WHERE b.wid=o.wid AND b.workbench_id=o.workbench_id AND b.status='claimed') ORDER BY o.seq,o.id LIMIT 1 FOR UPDATE OF o,q")
            .bind(&wb).fetch_optional(self.connection()).await.map_err(db_error)?;
            let Some(entry) = first else {
                return Ok((None, ClaimAutoContext::Disqualified));
            };
            if entry.starts_with(messages::ID_PREFIX) {
                self.withdraw_stale_message(&entry).await?;
                return Ok((None, ClaimAutoContext::Disqualified));
            }
            if let Some(start) = self
                .cli_launch_handoff(&board, socket, cipher, Some(&entry))
                .await?
            {
                return Ok((Some(start), ClaimAutoContext::Disqualified));
            }
            let pending = handoff::pending(&board, cipher)?;
            if pending["startedKey"] != key || pending["resumeOpId"].is_string() {
                return Ok((None, ClaimAutoContext::Disqualified));
            }
        }
        let row:Option<Value>=sqlx::query_scalar("SELECT to_jsonb(o)||jsonb_build_object('state',s.state) FROM app.cli_agent_outbox o JOIN app.cli_agent_queue_state q ON o.wid=q.wid AND o.workbench_id=q.workbench_id JOIN app.cli_agent_sessions s ON o.wid=s.wid AND o.session_key=s.key
 JOIN app.cli_agent_workbench w ON w.wid=o.wid AND w.id=o.workbench_id
 WHERE o.wid=app.current_wid() AND o.workbench_id=$1 AND o.session_key=$2 AND w.archived=0 AND q.paused=0 AND o.status IN ('pending','claimed')
        AND ($3::text IS NULL OR o.id=$3 OR o.status='claimed')
        AND (o.status<>'pending' OR o.delivery='steer' AND s.state IN ('running','waiting') OR o.revises_message_id IS NOT NULL OR NOT EXISTS(SELECT FROM app.cli_turn_wait t WHERE t.wid=w.wid AND t.session_key=w.session_key))
 ORDER BY CASE WHEN o.status='claimed' THEN 0 WHEN o.revises_message_id IS NOT NULL OR o.delivery='steer' AND s.state IN ('running','waiting') THEN 1 ELSE 2 END,o.seq,o.id LIMIT 1 FOR UPDATE OF o,q")
 .bind(wb).bind(key).bind(expected).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(row) = row else {
            return Ok((None, ClaimAutoContext::Preserve));
        };
        let steer = row["delivery"] == "steer";
        if row["status"] != "pending" {
            return Ok((None, ClaimAutoContext::Preserve));
        }
        let mut b: Value = cipher.decrypt_json(field(&row, "body")?)?;
        // Compare the actual locked head, even on a miss or timeout. Filtering
        // the query by entry ID instead would allow jumping the queue.
        let entry = field(&row, "id")?;
        let entry_version = counter(&row["version"])?;
        if let Some(check) = first_send
            && (entry != check.candidate.entry_id
                || entry_version != check.candidate.version
                || b["text"] != check.candidate.raw_text)
        {
            return Ok((None, ClaimAutoContext::QueueChanged));
        }
        if entry.starts_with(messages::ID_PREFIX) || messages::is_agent(&b) {
            if self.cli_paused().await? {
                return Ok((None, ClaimAutoContext::Preserve));
            }
            if !self.message_claim_allowed(&row, &b, via).await? {
                self.withdraw_stale_message(entry).await?;
                return Ok((None, ClaimAutoContext::Preserve));
            }
        }
        if handoff {
            if row["seq"] == 0 {
                return Ok((None, ClaimAutoContext::Disqualified));
            }
            self.cli_pending_send(&board, &mut b, cipher).await?;
        }
        if expected.is_some_and(|id| row["id"] != id)
            || recovery::strict(&row, &b)
                && (expected.is_none() || !steer || row["state"] != "running")
        {
            return Ok((None, ClaimAutoContext::Preserve));
        }
        let replace = b["regenerate"] == true;
        if replace && !matches!(row["state"].as_str(), Some("running" | "waiting")) {
            return Err(CoreError::Conflict);
        }
        if !replace
            && row["state"] != "idle"
            && !(steer && matches!(row["state"].as_str(), Some("running" | "waiting")))
        {
            return Ok((None, ClaimAutoContext::Preserve));
        }

        let after = b["afterInterrupt"].is_string();
        if after
            && (b["afterInterrupt"] != json!(socket)
                || !matches!(row["state"].as_str(), Some("idle" | "waiting"))
                || self.cli_pending_card(key).await?)
        {
            self.cli_return_entry(&row, &b, cipher).await?;
            return Ok((None, ClaimAutoContext::Preserve));
        }
        if steer && !after {
            if let Err(error) = self.cli_guidance(key, &b, text(&b)?).await {
                if expected.is_none() && matches!(error, CoreError::Cli { .. }) {
                    self.cli_return_entry(&row, &b, cipher).await?;
                    return Ok((None, ClaimAutoContext::Preserve));
                }
                return Err(error);
            }
        } else if !replace && self.cli_pending_card(key).await? {
            return Ok((None, ClaimAutoContext::Preserve));
        }
        let mut args = json!({"ref":r,"text":text(&b)?,"clientMessageId":row["client_message_id"]});
        let mut op = if steer && row["state"] == "running" {
            "steer"
        } else {
            "send"
        };
        let mut timeout = 70000;
        if b["interruptWaiting"] == true {
            op = "interrupt";
            args = json!({"ref":r});
            timeout = 10000;
        } else if let Some(question) = b["questionId"].as_str() {
            args = json!({"id":question,"decision":"deny","message":steering::guidance(text(&b)?)});
            op = "answer";
            timeout = 10000;
        } else if row["seq"] == 0 {
            op = "compact";
            args = json!({"ref":r,"requestedAt":row["created_at"]});
            if let Some(focus) = text(&b)?.strip_prefix("/compact ") {
                args["instructions"] = json!(focus)
            }
            timeout = 300000
        } else if op == "send" {
            args["clientMessageId"] = row["client_message_id"].clone();
            for k in ["recoverTerminal", "claudeSettings"] {
                if let Some(v) = b.get(k) {
                    args[k] = v.clone()
                }
            }
            if b["regenerate"] == true {
                args["regenerateFrom"] = row["revises_message_id"].clone()
            }
        }
        let mut paste_body = None;
        let auto_outcome = if first_send.is_none() {
            ClaimAutoContext::Preserve
        } else if handoff {
            ClaimAutoContext::Disqualified
        } else if op != "send"
            || steer
            || !row["revises_message_id"].is_null()
            || row["seq"] == 0
            || b["regenerate"] == true
            || b["interruptWaiting"] == true
            || b["questionId"].is_string()
            || b["afterInterrupt"].is_string()
        {
            ClaimAutoContext::Preserve
        } else {
            let raw_text = text(&b)?;
            let request_id = field(&row, "request_id")?;
            if messages::is_agent(&b)
                || rules::is_skippable_control_input(raw_text)
                || !rules::is_plain_human_send_request_id(request_id)
            {
                ClaimAutoContext::Preserve
            } else if b["actor"] != "user"
                || b["noQueueFallback"] == true
                || recovery::strict(&row, &b)
            {
                ClaimAutoContext::Disqualified
            } else if self.cli_auto_context_session(key).await?.disqualified {
                ClaimAutoContext::Disqualified
            } else if let Some(prefix) = first_send.and_then(|fs| fs.prefix)
                && let Some(wrapped) = rules::wrap_prompt(prefix, raw_text)
            {
                args["text"] = json!(wrapped);
                if b.get("pasteRanges").is_some() {
                    let shift = prefix.encode_utf16().count() as i64;
                    let mut shifted = b.clone();
                    shifted["text"] = args["text"].clone();
                    if let Some(ranges) =
                        shifted.get_mut("pasteRanges").and_then(Value::as_array_mut)
                    {
                        for range in ranges {
                            range["start"] = json!(counter(&range["start"])? + shift);
                        }
                    }
                    paste_body = Some(shifted);
                }
                ClaimAutoContext::Applied {
                    prefix_len: prefix.len(),
                }
            } else {
                ClaimAutoContext::ConsumePlainSend
            }
        };
        if !r.starts_with("codex:") && matches!(op, "send" | "steer") {
            self.cli_baseline(key, entry).await?;
        }
        let req = Operation {
            actor: b["actor"].as_str().unwrap_or("user"),
            device,
            source: &format!("queue:{entry}:{entry_version}"),
            op,
            args: &args,
            socket,
            timeout,
            via,
        };
        let Reservation::New(id) = self.cli_reserve(&req, cipher).await? else {
            return Err(CoreError::Conflict);
        };
        sqlx::query("UPDATE app.cli_agent_outbox SET status='claimed',op_id=$2,updated_at=$3,version=version+1 WHERE wid=app.current_wid() AND id=$1").bind(entry).bind(&id).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        if handoff {
            self.cli_record_first(&board, entry, &id, cipher).await?
        }
        if matches!(op, "send" | "steer") {
            self.cli_pastes(key, &id, paste_body.as_ref().unwrap_or(&b), cipher)
                .await?;
        }
        Ok((
            Some(Dispatch {
                device: device.into(),
                op: op.into(),
                id,
                args,
                timeout,
            }),
            auto_outcome,
        ))
    }
    pub async fn cli_clear_pause(&mut self, wb: &str, retain: bool) -> Result<()> {
        self.notify_on_commit(crate::postgres::topics::CLI_QUEUE);
        if retain {
            sqlx::query("UPDATE app.cli_agent_queue_state q SET paused=1,pause_reason='uncertain_retained',updated_at=$2 WHERE wid=app.current_wid() AND workbench_id=$1 AND pause_reason IN ('failed','uncertain') AND EXISTS(SELECT FROM app.cli_agent_outbox o WHERE o.wid=q.wid AND o.workbench_id=q.workbench_id AND status='pending')")
            .bind(wb).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        }
        sqlx::query("WITH pending AS (SELECT EXISTS(SELECT FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND workbench_id=$1 AND status='pending') AS more)
 UPDATE app.cli_agent_queue_state q SET
 paused=CASE WHEN more AND ($2 OR pause_reason='uncertain_retained') THEN 1 ELSE 0 END,
 pause_reason=CASE WHEN more AND ($2 OR pause_reason='uncertain_retained') THEN 'uncertain_retained' END,
 updated_at=$3 FROM pending WHERE q.wid=app.current_wid() AND workbench_id=$1 AND pause_reason IN ('failed','uncertain','uncertain_retained')
 AND NOT EXISTS(SELECT FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND workbench_id=$1 AND ((more AND status='uncertain') OR (status='failed' AND seq<>0)))")
 .bind(wb).bind(retain).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn cli_compact(
        &mut self,
        key: &str,
        b: &Value,
        cipher: &WorkspaceCipher,
    ) -> Result<Value> {
        let request = field(b, "requestId")?;
        let wb = self.cli_board_id(key).await?;
        let mut shape = json!({"key":key,"command":"compact"});
        let mut command = "/compact".to_owned();
        if let Some(raw) = b.get("instructions") {
            let focus = raw
                .as_str()
                .ok_or(CoreError::Invalid)?
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if focus.encode_utf16().count() > 4096 {
                return Err(CoreError::TooLarge);
            }
            if !focus.is_empty() {
                command = format!("/compact {focus}");
                shape["focus"] = json!(focus)
            }
        }
        if b.get("retryEntryId").is_some() || b.get("expectedVersion").is_some() {
            if b.get("instructions").is_some() {
                return Err(CoreError::Invalid);
            }
            shape["retry"] = json!({"entryId":field(b,"retryEntryId")?,"expectedVersion":counter(&b["expectedVersion"])?});
        }
        let fp = hash(&shape.to_string());
        if let Some(old)=sqlx::query_scalar::<_,String>("SELECT fingerprint FROM app.cli_agent_send_requests WHERE wid=app.current_wid() AND request_id=$1").bind(request).fetch_optional(self.connection()).await.map_err(db_error)?{
 if old!=fp{return Err(CoreError::Conflict)}
 return self.cli_queue(&wb,cipher).await
 }
        let old:Option<Value>=sqlx::query_scalar("SELECT to_jsonb(o) FROM app.cli_agent_outbox o WHERE wid=app.current_wid() AND workbench_id=$1 AND seq=0 AND status IN ('pending','claimed','failed','uncertain') LIMIT 1 FOR UPDATE")
 .bind(&wb).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some(retry) = shape.get("retry") {
            let old = old.ok_or(CoreError::Conflict)?;
            if old["status"] != "failed"
                || old["error_code"] == "unknown"
                || old["id"] != retry["entryId"]
                || old["version"] != retry["expectedVersion"]
            {
                return Err(CoreError::Conflict);
            }
            command = text(&cipher.decrypt_json(field(&old, "body")?)?)?.to_owned();
            self.cli_edit("queue/withdraw", retry, cipher).await?;
        } else if old.is_some() {
            return Err(device_busy());
        }
        let inserted=self.cli_submit(key,&json!({"text":command,"delivery":"queue","requestId":request,"clientMessageId":uid()}),cipher).await?;
        sqlx::query("UPDATE app.cli_agent_outbox SET seq=0 WHERE wid=app.current_wid() AND id=$1")
            .bind(field(&inserted, "messageId")?)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        sqlx::query("UPDATE app.cli_agent_send_requests SET fingerprint=$2 WHERE wid=app.current_wid() AND request_id=$1").bind(request).bind(fp).execute(self.connection()).await.map_err(db_error)?;
        self.cli_queue(&wb, cipher).await
    }
    pub async fn cli_edit(
        &mut self,
        action: &str,
        data: &Value,
        cipher: &WorkspaceCipher,
    ) -> Result<Value> {
        self.cli_edit_with_instruction(action, data, cipher, |_, _| None)
            .await
    }
    pub async fn cli_edit_with_instruction(
        &mut self,
        action: &str,
        data: &Value,
        cipher: &WorkspaceCipher,
        instruction: impl FnOnce(&str, &Value) -> Option<String>,
    ) -> Result<Value> {
        self.notify_on_commit(crate::postgres::topics::CLI_QUEUE);
        if action == "queue/resume" {
            if data.get("closeUnknownOpId").is_some() {
                return self.cli_close_unknown_change(data, cipher).await;
            }
            let key = field(data, "key")?;
            let session:String=sqlx::query_scalar("UPDATE app.cli_agent_queue_state SET paused=0,pause_reason=NULL,updated_at=$2 WHERE wid=app.current_wid() AND (session_key=$1 OR workbench_id=$1) AND pause_reason IS DISTINCT FROM 'switching' RETURNING session_key")
 .bind(key).bind(now_ms()).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Conflict)?;
            sqlx::query(
                "DELETE FROM app.cli_turn_wait WHERE wid=app.current_wid() AND session_key=$1",
            )
            .bind(session)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            return Ok(json!({"ok":true}));
        }
        let id = field(data, "entryId")?;
        let version = counter(&data["expectedVersion"])?;
        let row:Value=sqlx::query_scalar("SELECT to_jsonb(o) FROM app.cli_agent_outbox o WHERE wid=app.current_wid() AND id=$1 FOR UPDATE").bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        if self.cli_changing(field(&row, "workbench_id")?).await? {
            return Err(device_busy());
        }
        if action == "queue/steer"
            && matches!(
                row["status"].as_str(),
                Some("claimed" | "sent" | "confirmed")
            )
        {
            return Ok(json!({"entry":entry(row,cipher)?}));
        }
        if action != "queue/withdraw" && row["seq"] == 0 {
            return Err(CoreError::Invalid);
        }
        if row["version"] != version
            || (action != "queue/withdraw" && row["error_code"] == "unknown")
            || !matches!(
                (action, row["status"].as_str()),
                ("queue/withdraw", Some("pending" | "failed" | "uncertain"))
                    | ("queue/edit", Some("pending" | "failed"))
                    | ("queue/steer", Some("pending"))
            )
        {
            return Err(CoreError::Conflict);
        }
        let mut b: Value = cipher.decrypt_json(field(&row, "body")?)?;
        if action != "queue/withdraw"
            && (recovery::strict(&row, &b)
                || messages::is_agent(&b)
                || b["actor"].as_str().is_some_and(|a| a.starts_with("bot:")))
        {
            return Err(CoreError::Invalid);
        }
        if action == "queue/steer" {
            let key = field(&row, "session_key")?;
            if b.get("claudeSettings").is_some() {
                return Err(device_busy());
            }
            if data.get("key").is_some() && data["key"] != key {
                return Err(CoreError::Conflict);
            }
            let state:String=sqlx::query_scalar("SELECT s.state FROM app.cli_agent_sessions s JOIN app.cli_agent_workbench w ON w.wid=s.wid AND w.session_key=s.key AND w.deleted_at IS NULL
            JOIN app.cli_agent_queue_state q ON q.wid=w.wid AND q.workbench_id=w.id AND q.paused=0
            WHERE s.wid=app.current_wid() AND s.key=$1 AND w.id=$2 AND w.pending_handoff_json IS NULL FOR UPDATE OF s,q")
            .bind(key).bind(field(&row,"workbench_id")?).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(device_busy())?;
            if let Some(expected) = data["expectedTurnId"]
                .as_str()
                .filter(|_| key.contains(":codex:"))
            {
                if state != "running" {
                    return Err(CoreError::Cli {
                        code: core_wire::public::CliErrorCode::TurnChanged,
                        message: "".into(),
                    });
                }
                self.cli_expected_turn(key, expected, cipher).await?;
                b["expectedTurnId"] = json!(expected)
            }
            self.cli_guidance(key, data, text(&b)?).await?;
            if state == "idle" {
                return Ok(json!({"entry":entry(row,cipher)?}));
            }
            b["fromQueue"] = json!(true);
            for k in ["questionId", "interruptWaiting"] {
                if let Some(v) = data.get(k) {
                    b[k] = v.clone()
                }
            }
        }
        if action == "queue/edit" {
            let mut edited = steering::edit_body(&b, text(data)?);
            if let Some(actor) = b.get("actor") {
                edited["actor"] = actor.clone();
            }
            // Re-evaluate the final edited text and retained paste ranges under
            // the entry lock. Never keep or accept a proof from the old body.
            if edited["actor"] == "user"
                && let Some(proof) = instruction(field(&row, "session_key")?, &edited)
            {
                edited["ownerMessage"] = json!(proof);
            }
            b = edited;
        }
        let updated:Value=sqlx::query_scalar("UPDATE app.cli_agent_outbox AS q SET status=CASE WHEN $2='queue/withdraw' THEN 'withdrawn' WHEN $2='queue/edit' THEN 'pending' ELSE status END,op_id=CASE WHEN $2='queue/edit' THEN NULL ELSE op_id END,error_code=CASE WHEN $2='queue/edit' THEN NULL ELSE error_code END,
 delivery=CASE WHEN $2='queue/steer' THEN 'steer' WHEN $2='queue/edit' AND delivery='steer' THEN 'queue' ELSE delivery END,body=$3,version=version+1,updated_at=$4 WHERE wid=app.current_wid() AND id=$1 RETURNING to_jsonb(q)")
 .bind(id).bind(action).bind(cipher.encrypt_json(&b)?).bind(now_ms()).fetch_one(self.connection()).await.map_err(db_error)?;
        if action == "queue/withdraw" {
            sqlx::query("UPDATE app.cli_agent_queue_state q SET paused=0,pause_reason=NULL,updated_at=$2 WHERE wid=app.current_wid() AND workbench_id=$1 AND pause_reason='stopped' AND NOT EXISTS(SELECT FROM app.cli_agent_outbox o WHERE o.wid=q.wid AND o.workbench_id=q.workbench_id AND status IN ('pending','claimed'))")
            .bind(field(&row,"workbench_id")?).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
            self.cli_withdraw_pending(id, field(&row, "workbench_id")?, cipher)
                .await?;
            self.cli_clear_pause(field(&row, "workbench_id")?, false)
                .await?
        }
        Ok(json!({"entry":entry(updated,cipher)?}))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_shape() {
        assert_eq!(fingerprint("d:pi:x",&json!({"text":"hi","delivery":"send","requestId":"not part of fingerprint","revisesMessageId":"i"})).unwrap(),r#"{"key":"d:pi:x","delivery":"send","text":"hi","revises":"i"}"#)
    }
    #[test]
    fn private_reconciliation() {
        assert_eq!(public_status("uncertain"), "claimed");
        assert!(text(&json!({"text":"中".repeat(12000)})).is_err())
    }
}

#[test]
fn failed_queue_entry_omits_absent_error_code() {
    let wire: Value =
        serde_json::from_str(include_str!("../../../../../fixtures/D25/legacy-wire.json")).unwrap();
    let c = WorkspaceCipher::from_root(&[1; 32], None).unwrap();
    let body = c.encrypt_json(&json!({"text":"test"})).unwrap();
    let row = json!({"id":"first","client_message_id":"a","delivery":"queue","status":"failed","version":1,"seq":1,"created_at":1,"updated_at":1,"error_code":null,"body":body});
    assert_eq!(
        entry(row, &c).unwrap(),
        wire["server"][0]["queue"]["entries"][0]
    );
}

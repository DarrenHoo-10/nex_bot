use super::*;
use crate::ReadTx;
use core_domain::access::Principal;
use core_domain::domains::cli_environment::sessions::ReceiptStatus;
use core_domain::legacy_digest::{canonical, hash};
use core_wire::public::CliErrorCode;

pub struct Operation<'a> {
    pub source: &'a str,
    pub device: &'a str,
    pub actor: &'a str,
    pub op: &'a str,
    pub args: &'a Value,
    pub socket: Uuid,
    pub via: Option<&'a str>,
    pub timeout: i64,
}
pub enum Reservation {
    New(String),
    Replay(Value),
}

fn unconfirmed(op: &str, key: &str, result: &Value, args: &Value) -> bool {
    if op == "steer" && result["accepted"] == false {
        return true;
    }
    if !matches!(op, "send" | "steer")
        || !session_key(key).is_some_and(|(_, r)| r.starts_with("codex:"))
    {
        return false;
    }
    result["delivery"] == "unconfirmed"
        && result["nativeQueued"] != true
        && (args["liveIn"] == "nexbot"
            || !matches!(args["sendVia"].as_str(), Some("daemon" | "host" | "inbox")))
}

fn valid(op: &str, r: &Value) -> bool {
    if !r.is_object() {
        return false;
    }
    if matches!(op, "send" | "steer")
        && (r
            .get("delivery")
            .is_some_and(|d| !matches!(d.as_str(), Some("confirmed" | "unconfirmed")))
            || ["nativeQueued", "held", "started"]
                .iter()
                .any(|field| r.get(field).is_some_and(|v| !v.is_boolean())))
    {
        return false;
    }
    match op {
        "start" | "continue" => r["ref"].as_str().and_then(session_ref).is_some(),
        "send" => r["started"].is_boolean() && counter(&r["turn"]).is_ok(),
        "steer" => r["accepted"].is_boolean(),
        "stop_session" => r["stopped"].is_boolean(),
        "answer" => r.get("outcome").is_none_or(Value::is_string),
        "interrupt" => r["outcome"].is_string(),
        "file" | "history_image" => r["data"].is_string(),
        "attach" => r["path"].is_string(),
        "read" => r["items"].is_array() && r["more"].is_boolean(),
        _ => true,
    }
}

fn valid_launch_result(device: &str, key: Option<&str>, meta: &Value, result: &Value) -> bool {
    let Some(expected) = meta.get("teamBindingHash") else {
        return result.get("teamBindingId").is_none();
    };
    let Some((target, reference)) = key.and_then(session_key) else {
        return false;
    };
    device == target
        && result["ref"] == reference
        && ["key", "sessionKey"]
            .iter()
            .all(|k| result.get(*k).is_none_or(|v| v.as_str() == key))
        && result["teamBindingId"]
            .as_str()
            .is_some_and(|id| team_binding_id(id) && expected == &hash(id))
}

impl<M> PgTx<M> {
    /// The current synchronized connection may reconcile a receipt from a
    /// previous connection. A missing or pending receipt proves nothing.
    pub async fn cli_environment_receipt(
        &mut self,
        device: &str,
        socket: Uuid,
        source: Uuid,
        cipher: &WorkspaceCipher,
    ) -> Result<ReceiptStatus> {
        let reply: Option<String> = sqlx::query_scalar(
            "SELECT r.reply FROM app.cli_op_receipts r
             JOIN app.cli_agent_ops o ON o.wid=r.wid AND o.id=r.op_id
             JOIN app.devices d ON d.wid=o.wid AND d.id=o.device_id
             JOIN app.cli_links l ON l.wid=d.wid AND l.device_id=d.id
             WHERE r.wid=app.current_wid() AND r.source_key=$1 AND o.device_id=$2
             AND d.status='bound' AND d.connection=$3 AND l.socket=$3 AND r.reply IS NOT NULL",
        )
        .bind(format!("environment:{device}:{source}"))
        .bind(device)
        .bind(socket)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        match Self::cli_decode_reply(reply, cipher) {
            Ok(Some(v)) => Ok(ReceiptStatus::Completed(v)),
            Ok(None)
            | Err(
                CoreError::UnknownEffect
                | CoreError::Cli {
                    code: CliErrorCode::Unknown,
                    ..
                },
            ) => Ok(ReceiptStatus::Unavailable),
            Err(CoreError::Cli { code, .. }) => Ok(ReceiptStatus::Failed(code)),
            Err(e) => Err(e),
        }
    }

    pub async fn cli_receipt_by_op(
        &mut self,
        id: &str,
        cipher: &WorkspaceCipher,
    ) -> Result<Option<Value>> {
        let reply: Option<String> = sqlx::query_scalar(
            "SELECT reply FROM app.cli_op_receipts WHERE wid=app.current_wid() AND op_id=$1",
        )
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::NotFound)?;
        Self::cli_decode_reply(reply, cipher)
    }
    pub async fn cli_receipt(
        &mut self,
        source: &str,
        expected: Option<&str>,
        cipher: &WorkspaceCipher,
    ) -> Result<Option<Value>> {
        let row:Option<(String,Option<String>)>=sqlx::query_as("SELECT fingerprint,reply FROM app.cli_op_receipts WHERE wid=app.current_wid() AND source_key=$1").bind(source).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((fp, reply)) = row else {
            return Ok(None);
        };
        if expected.is_some_and(|s| s != fp) {
            return Err(CoreError::Conflict);
        }
        Self::cli_decode_reply(reply, cipher)
    }

    fn cli_decode_reply(reply: Option<String>, cipher: &WorkspaceCipher) -> Result<Option<Value>> {
        let v: Value = cipher.decrypt_json(&reply.ok_or(CoreError::UnknownEffect)?)?;
        if v["ok"] == true {
            Ok(Some(v["result"].clone()))
        } else {
            Err(CoreError::Cli {
                code: serde_json::from_value(v["error"]["code"].clone())
                    .unwrap_or(CliErrorCode::Unknown),
                message: "".into(),
            })
        }
    }
}
/// Build the non-sensitive `cli_agent_ops.args_json` metadata using an explicit key allowlist
/// so credentials (e.g. `api.key`, `agyPool.accessCode`) can never be persisted to the database.
fn op_args_meta(args: &Value, human: bool) -> Value {
    let mut meta = json!({});
    if human {
        meta["human"] = json!(true);
    }
    for k in [
        "ref",
        "archived",
        "workerHistoryAt",
        "forkFrom",
        "id",
        "engine",
        "permissions",
        "model",
        "effort",
        "decision",
        "always",
        "claudeSettings",
    ] {
        if let Some(v) = args.get(k) {
            meta[k] = v.clone();
        }
    }
    meta
}

impl PgWrite {
    pub async fn cli_reserve(
        &mut self,
        req: &Operation<'_>,
        cipher: &WorkspaceCipher,
    ) -> Result<Reservation> {
        let resume = team_resume(req.args)?;
        if resume.is_some() {
            let source = req
                .source
                .strip_prefix("team:start:")
                .ok_or(CoreError::Forbidden)?;
            if req.op != "start"
                || !device_id(req.device)
                || !matches!(
                    self.context().principal(),
                    Principal::Device(_) | Principal::Job(_)
                )
            {
                return Err(CoreError::Forbidden);
            }
            // A caller-chosen source string alone is not authority. Verify
            // the encrypted D23 lease before reservation or receipt replay.
            let intent = json!({"id":source,"op":"start","deviceId":req.device,"args":req.args});
            self.cli_team_intent(&intent, cipher).await?;
        }
        if req.source.starts_with("triage_answer:") {
            // Keep the original waiter's receipt by op_id. Only definitive
            // rejections allow a new decision on the same card.
            sqlx::query(
                "UPDATE app.cli_op_receipts r SET source_key='rejected-triage:'||r.op_id FROM app.cli_agent_ops o
                WHERE r.wid=app.current_wid() AND r.source_key=$1 AND o.wid=r.wid AND o.id=r.op_id
                AND o.status='failed' AND o.error_code IS NOT NULL AND o.error_code<>'unknown'",
            )
            .bind(req.source)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        if req.source.starts_with("lifecycle:") || req.source.starts_with("switch:") {
            // A deliberate new attempt can replace a definitive rejection.
            // Retain the original response by op id for its original waiter.
            sqlx::query(
                "UPDATE app.cli_op_receipts r SET source_key='rejected-change:'||r.op_id
                 FROM app.cli_agent_ops o WHERE r.wid=app.current_wid() AND r.source_key=$1
                 AND o.wid=r.wid AND o.id=r.op_id AND o.device_id=$2 AND o.op=$3
                 AND o.op IN ('stop_session','archive','delete') AND o.status='failed'
                 AND o.error_code IS NOT NULL AND o.error_code<>'unknown' AND r.reply IS NOT NULL",
            )
            .bind(req.source)
            .bind(req.device)
            .bind(req.op)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        let fp = hash(&canonical(&json!([req.device, req.op, req.args])));
        if let Some(v) = self.cli_receipt(req.source, Some(&fp), cipher).await? {
            return Ok(Reservation::Replay(v));
        }
        self.cli_connected(req.device, req.socket).await?;
        if let Some(card) = req.source.strip_prefix("triage_answer:") {
            let decision = &req.args["_triageDecision"];
            if req.op != "send"
                || decision["id"] != card
                || decision["decision"] != "allow"
                || self.cli_triage_card(card, cipher).await?.is_none()
            {
                return Err(CoreError::Conflict);
            }
            let key = format!("{}:{}", req.device, field(req.args, "ref")?);
            self.cli_reserve_triage_decision(card, &key, decision, cipher)
                .await?;
        }
        if req.source.starts_with("lifecycle:") || req.source.starts_with("switch:") {
            self.cli_pin_change(req.source).await?;
        }
        let id = Uuid::new_v4().to_string();
        let mut key = req.args["ref"]
            .as_str()
            .map(|r| format!("{}:{r}", req.device));
        if req.op == "answer" {
            let session = self.cli_answer(req.args, cipher).await?;
            if session_key(&session).map(|(device, _)| device) != Some(req.device) {
                return Err(CoreError::Conflict);
            }
            key = Some(session);
        }
        let human = matches!(self.context().principal(), Principal::User(_))
            && self.context().session().is_some_and(|s| s.id == req.actor);
        let mut meta = op_args_meta(req.args, human);
        if let Some(resume) = &resume {
            let target = format!("{}:{}", req.device, resume.reference);
            if let Some(board) = self.cli_resume_board(&target).await? {
                meta["teamWorkbenchId"] = json!(board);
            }
            // Reserve the original key while in flight, including an unknown
            // receipt. Only a digest of the binding belongs in plaintext metadata.
            key = Some(target);
            meta["teamBindingHash"] = json!(hash(resume.binding_id));
        }
        if req.op == "start"
            && let Some(parent) = req.args["parentId"].as_str()
        {
            let board = self.cli_lock_board(parent).await?;
            if board["device_id"] != req.device
                || board["engine"] != req.args["engine"]
                || board["session_key"].is_string()
                || self.cli_changing(parent).await?
            {
                return Err(CoreError::Conflict);
            }
            let launching:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_agent_ops WHERE wid=app.current_wid() AND device_id=$1 AND op='start' AND status IN ('sent','unknown') AND args_json::jsonb->>'parentId'=$2)")
                .bind(req.device).bind(parent).fetch_one(self.connection()).await.map_err(db_error)?;
            if launching {
                return Err(device_busy());
            }
            meta["parentId"] = json!(parent);
        }
        // cli_submit writes the workbench queue without touching the session.
        // Pin only this board before checking automatic supervision eligibility.
        if req.source.starts_with("supervision:")
            && let Some(key) = key.as_deref()
            && let Some(board) = self.cli_resolve_board(key).await?
        {
            let live = self.cli_lock_board(field(&board, "id")?).await?;
            if live["session_key"] != key {
                return Err(CoreError::Conflict);
            }
        }
        if matches!(req.op, "send" | "steer") {
            meta["length"] = json!(field(req.args, "text")?.encode_utf16().count());
            meta["sendVia"] = json!(req.via);
            let live:Option<String>=sqlx::query_scalar("SELECT live_in FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1 FOR UPDATE")
 .bind(&key).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
            meta["liveIn"] = json!(live);
        }
        if let Some(key) = &key
            && !matches!(req.op, "interrupt" | "stop_session" | "archive" | "delete")
        {
            let busy = if let Some(resume) = &resume {
                sqlx::query("SELECT key FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1
                    AND hidden=0 AND state IN ('idle','stopped') AND engine='codex'
                    AND device_id=$2 AND account_id IS NOT DISTINCT FROM $3 AND last_activity_at=$4
                    FOR UPDATE")
                    .bind(key).bind(req.device).bind(req.args["accountId"].as_str()).bind(resume.checkpoint_at)
                    .fetch_optional(self.connection()).await.map_err(db_error)?.ok_or_else(device_busy)?;
                // A board, queued send or approval may have appeared while we
                // waited for the board and session locks. Read a fresh snapshot.
                self.cli_team_write_pending(key).await?
                    || self.cli_resume_board(key).await?.as_deref() != meta["teamWorkbenchId"].as_str()
            } else {
                sqlx::query("SELECT key FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1 FOR UPDATE").bind(key).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
                sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_agent_ops WHERE wid=app.current_wid() AND session_key=$1
                    AND (status='sent' AND op NOT IN ('interrupt','stop_session')
                        OR status='unknown' AND op='start' AND args_json::jsonb ? 'teamBindingHash'))")
                    .bind(key).fetch_one(self.connection()).await.map_err(db_error)?
            };
            if busy {
                return Err(device_busy());
            }
        }
        if let Some(action) = req.source.strip_prefix("supervision:") {
            // Recheck after taking the session lock. A user send may have
            // left the outbox and be waiting for a turn since the last read.
            let key = key.as_deref().ok_or(CoreError::Invalid)?;
            let end: i64 = sqlx::query_scalar(
                "SELECT ended_at FROM app.cli_agent_supervision_actions
                WHERE wid=app.current_wid() AND session_key=$1 AND id=$2 AND status='pending'",
            )
            .bind(key)
            .bind(action)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or(CoreError::Conflict)?;
            if !self.cli_eligible(key, end).await? {
                return Err(CoreError::Conflict);
            }
        }
        let now = now_ms();
        sqlx::query("INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,'sent',$6,$7)")
 .bind(&id).bind(req.device).bind(&key).bind(req.op).bind(meta.to_string()).bind(req.actor).bind(now).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("INSERT INTO app.cli_op_receipts(wid,source_key,fingerprint,op_id,socket,deadline) VALUES(app.current_wid(),$1,$2,$3,$4,$5)")
 .bind(req.source).bind(fp).bind(&id).bind(req.socket).bind(now+req.timeout).execute(self.connection()).await.map_err(db_error)?;
        self.notify_on_commit(crate::postgres::topics::CLI_QUEUE);
        if req.op == "stop_session"
            && !req.source.starts_with("switch:")
            && !req.source.starts_with("abandoned:")
            || req.op == "interrupt" && req.source.starts_with("user:interrupt:")
        {
            sqlx::query("UPDATE app.cli_agent_queue_state SET paused=1,pause_reason='stopped',updated_at=$2 WHERE wid=app.current_wid() AND session_key=$1 AND paused=0
            AND EXISTS(SELECT FROM app.cli_agent_outbox o WHERE o.wid=app.current_wid() AND o.session_key=$1 AND o.status IN ('pending','claimed'))").bind(&key).bind(now).execute(self.connection()).await.map_err(db_error)?;
            if req.op == "stop_session"
                && let Some(k) = key.as_deref()
            {
                self.cli_cancel_supervision(k, "stopped", now).await?;
            }
        }
        Ok(Reservation::New(id))
    }
    pub async fn cli_reply(
        &mut self,
        device: &str,
        v: &Value,
        cipher: &WorkspaceCipher,
    ) -> Result<bool> {
        let id = field(v, "opId")?;
        let row:Option<(String,String,String,Option<String>)>=sqlx::query_as("SELECT op,status,args_json,session_key FROM app.cli_agent_ops WHERE wid=app.current_wid() AND device_id=$1 AND id=$2 FOR UPDATE")
 .bind(device).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some((op, status, meta, key)) = row else {
            return Ok(false);
        };
        if status == "succeeded" {
            // A later delivery confirmation can retire a native hold. It
            // cannot repeat the turn transition or rewrite the first reply.
            let result = &v["result"];
            if v["ok"] == true
                && matches!(op.as_str(), "send" | "steer")
                && valid(&op, result)
                && result["delivery"] == "confirmed"
                && result["accepted"] != false
                && result["held"] != true
                && result["nativeQueued"] != true
            {
                sqlx::query("UPDATE app.cli_agent_outbox SET status='confirmed',version=version+1,updated_at=$2
                    WHERE wid=app.current_wid() AND op_id=$1 AND status='sent'")
                    .bind(id).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
            }
            return Ok(true);
        }
        if status=="failed" && !sqlx::query_scalar::<_,bool>("SELECT coalesce(error_code='unknown',false) FROM app.cli_agent_ops WHERE wid=app.current_wid() AND id=$1").bind(id).fetch_one(self.connection()).await.map_err(db_error)? {
            return Ok(true);
        }
        let args = serde_json::from_str(&meta).unwrap_or(Value::Null);
        let ok = v["ok"].as_bool().ok_or(CoreError::Invalid)?;
        let mut reply = v.clone();
        let result = &v["result"];
        let valid = if ok {
            valid(&op, result)
                && (!matches!(op.as_str(), "start" | "continue")
                    || valid_launch_result(device, key.as_deref(), &args, result))
                && !(op == "answer"
                    && key
                        .as_deref()
                        .and_then(session_key)
                        .is_some_and(|(_, r)| r.starts_with("codex:"))
                    && !matches!(result["outcome"].as_str(), None | Some("ok" | "queued")))
        } else {
            serde_json::from_value::<CliErrorCode>(v["error"]["code"].clone()).is_ok()
        };
        // Never publish a successful history receipt without its guarded
        // workbench update. A mismatched guard stays unresolved.
        let valid = if valid && ok && op == "archive" && args.get("workerHistoryAt").is_some() {
            self.cli_settle_worker_history(id, device, key.as_deref(), &args, result)
                .await?
        } else {
            valid
        };
        let uncertain = !valid
            || (!ok && v["error"]["code"] == "unknown")
            || ok && unconfirmed(&op, key.as_deref().unwrap_or(""), result, &args);
        let state = if uncertain {
            "unknown"
        } else if ok {
            "succeeded"
        } else {
            "failed"
        };
        let code = if !valid {
            Some("invalid_result")
        } else if uncertain {
            Some(if status == "unknown" {
                "interrupted_local_record"
            } else {
                "unknown"
            })
        } else {
            if ok {
                None
            } else {
                v["error"]["code"].as_str()
            }
        };
        if ok
            && !uncertain
            && matches!(op.as_str(), "send" | "steer" | "start" | "continue")
            && let Some(turn) = result["turn"].as_i64()
        {
            sqlx::query("UPDATE app.cli_agent_ops SET args_json=jsonb_set(args_json::jsonb,'{turn}',to_jsonb($2::bigint))::text WHERE wid=app.current_wid() AND id=$1")
                .bind(id).bind(turn).execute(self.connection()).await.map_err(db_error)?;
        }
        if op == "answer" && ok && valid && result.get("outcome").is_none() {
            reply["result"]["outcome"] = json!("ok");
        }
        let mut target = key;
        if matches!(op.as_str(), "start" | "continue") && ok && valid {
            let key = format!("{device}:{}", field(result, "ref")?);
            if let Some(parent) = args["parentId"].as_str() {
                self.cli_bind_child(parent, &key).await?;
            }
            if args["teamBindingHash"].is_string() {
                // Board identity comes from the locked source, never the device.
                reply["result"]["workbenchId"] = args["teamWorkbenchId"].clone();
            }
            reply["result"]["key"] = json!(key);
            target = Some(key);
        }
        let now = now_ms();
        sqlx::query("UPDATE app.cli_agent_ops SET status=$2,error_code=$3,finished_at=$4,session_key=$5 WHERE wid=app.current_wid() AND id=$1").bind(id).bind(state).bind(code).bind(now).bind(&target).execute(self.connection()).await.map_err(db_error)?;
        if op == "answer" {
            self.cli_settle_answer(id, state, code).await?;
        }
        if !uncertain && !ok && code != Some("unknown") {
            self.cli_release_triage(id).await?;
            sqlx::query("UPDATE app.cli_agent_supervision_actions a SET status='failed',finished_at=$2
                FROM app.cli_op_receipts r WHERE r.wid=app.current_wid() AND r.op_id=$1
                AND r.source_key LIKE 'supervision:%' AND a.wid=r.wid AND a.id=substring(r.source_key FROM 13) AND a.status='sent'")
                .bind(id).bind(now).execute(self.connection()).await.map_err(db_error)?;
        }
        if !uncertain {
            sqlx::query("UPDATE app.cli_op_receipts SET reply=$2 WHERE wid=app.current_wid() AND op_id=$1 AND reply IS NULL").bind(id).bind(cipher.encrypt_json(&reply)?).execute(self.connection()).await.map_err(db_error)?;
        }
        if matches!(op.as_str(), "start" | "continue") {
            self.cli_reconcile_launch(id, state, target.as_deref(), code, cipher)
                .await?;
        }
        self.cli_settle_entry(id, state, code, result, status != "sent", cipher)
            .await?;
        if !uncertain && matches!(op.as_str(), "archive" | "delete" | "stop_session") {
            self.cli_reap_settled_changes().await?;
        }
        self.cli_unstop_empty(target.as_deref()).await?;
        self.notify_on_commit(crate::postgres::topics::CLI_QUEUE);
        Ok(valid)
    }

    /// A late reply may settle its own op but cannot change a newer
    /// decision or reopen a card already retired by the terminal.
    async fn cli_settle_answer(&mut self, op: &str, state: &str, code: Option<&str>) -> Result<()> {
        let failed = state == "failed";
        let status: Option<String> = sqlx::query_scalar(
            "WITH decision AS (
                SELECT o.wid,o.id,o.session_key,o.device_id,o.created_at,o.legacy_seq,
                    a.id AS card,
                    ($3='turn_changed' AND split_part(o.session_key,':',2)='codex'
                      AND o.args_json::jsonb->>'decision'='allow'
                      AND a.kind='question' AND a.tool='request_user_input_async')
                    OR ($3='not_found' AND (split_part(o.session_key,':',2)='codex'
                      OR a.tool='TerminalPrompt')) AS closed
                FROM app.cli_agent_ops o JOIN app.cli_agent_requests a
                  ON a.wid=o.wid AND a.session_key=o.session_key AND a.id=o.args_json::jsonb->>'id'
                WHERE o.wid=app.current_wid() AND o.id=$1 AND o.op='answer'
            )
            UPDATE app.cli_agent_requests a SET
              status=CASE WHEN NOT $2 THEN 'answered' WHEN o.closed THEN 'resolved' ELSE 'pending' END,
              decided_by=CASE WHEN NOT $2 THEN 'nexbot' WHEN o.closed THEN 'terminal' END,
              decision_json=CASE WHEN NOT $2 THEN a.decision_json END
            FROM decision o WHERE a.wid=o.wid AND a.id=o.card AND a.session_key=o.session_key
              AND split_part(a.session_key,':',1)=o.device_id AND a.created_at<=o.created_at
              AND a.tool NOT LIKE 'nexbot:%'
              AND (a.status='pending' OR ($2 AND a.status='answered' AND a.decided_by='nexbot'))
              AND NOT EXISTS (
                  SELECT FROM app.cli_agent_ops newer WHERE newer.wid=o.wid AND newer.session_key=o.session_key
                  AND newer.op='answer' AND newer.args_json::jsonb->>'id'=o.card
                  AND newer.created_at>=a.created_at AND newer.legacy_seq>o.legacy_seq)
            RETURNING a.status",
        )
        .bind(op)
        .bind(failed)
        .bind(code)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if matches!(status.as_deref(), Some("resolved" | "answered")) {
            self.cli_card_closed();
        }
        if !failed {
            return Ok(());
        }
        // Keep the failing receipt for its waiter but free the card id for a new decision.
        sqlx::query(
            "UPDATE app.cli_op_receipts SET source_key='rejected-answer:'||op_id
            WHERE wid=app.current_wid() AND op_id=$1 AND source_key LIKE 'answer:%'",
        )
        .bind(op)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    pub(super) async fn cli_unstop_empty(&mut self, key: Option<&str>) -> Result<()> {
        sqlx::query("UPDATE app.cli_agent_queue_state q SET paused=0,pause_reason=NULL,updated_at=$2
            WHERE q.wid=app.current_wid() AND q.session_key=$1 AND q.pause_reason='stopped'
            AND NOT EXISTS (SELECT FROM app.cli_agent_outbox o WHERE o.wid=q.wid AND o.workbench_id=q.workbench_id AND o.status IN ('pending','claimed'))
            AND NOT EXISTS (SELECT FROM app.cli_agent_ops o WHERE o.wid=q.wid AND o.session_key=q.session_key AND o.status='sent' AND o.op IN ('interrupt','stop_session'))")
            .bind(key).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }

    /// Preserve the receipt and queue binding for the next directory round.
    /// The device may already have replied while the writer was flushing.
    pub async fn cli_write_unknown(&mut self, id: &str, socket: Uuid) -> Result<()> {
        let key: Option<Option<String>> = sqlx::query_scalar(
            "UPDATE app.cli_agent_ops o SET status='unknown',finished_at=$3
             FROM app.cli_op_receipts r WHERE o.wid=app.current_wid() AND o.id=$1
             AND o.status='sent' AND r.wid=o.wid AND r.op_id=o.id
             AND r.socket=$2 AND r.reply IS NULL RETURNING o.session_key",
        )
        .bind(id)
        .bind(socket)
        .bind(now_ms())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let Some(key) = key {
            self.cli_mark_uncertain(id, None).await?;
            self.cli_unstop_empty(key.as_deref()).await?;
        }
        Ok(())
    }

    /// Only the producer which observed rejection before D04 admission may
    /// release this reservation. Timeouts after admission never call this.
    pub async fn cli_unsent(&mut self, id: &str, socket: Uuid, c: &WorkspaceCipher) -> Result<()> {
        self.cli_release_unsent(id, socket, c, false)
            .await
            .map(|_| ())
    }

    /// The live producer witnessed a refusal before the original socket
    /// accepted the frame. Reconnect itself can never issue this proof.
    pub async fn cli_rejected_before_write(
        &mut self,
        id: &str,
        socket: Uuid,
        c: &WorkspaceCipher,
    ) -> Result<bool> {
        self.cli_release_unsent(id, socket, c, true).await
    }

    async fn cli_release_unsent(
        &mut self,
        id: &str,
        socket: Uuid,
        c: &WorkspaceCipher,
        producer: bool,
    ) -> Result<bool> {
        let row: Option<(String, Option<String>)> = sqlx::query_as(
            "UPDATE app.cli_agent_ops o
            SET status='failed',error_code='not_sent',finished_at=$3,missing_socket=NULL
            FROM app.cli_op_receipts r WHERE o.wid=app.current_wid() AND o.id=$1
            AND (o.status='sent' OR (o.status='unknown' AND (o.error_code IS NULL OR
              ($4 AND o.error_code='missing_local_record' AND o.missing_socket<>r.socket))))
            AND r.wid=o.wid AND r.op_id=o.id AND r.socket=$2 AND r.reply IS NULL
            AND NOT EXISTS (SELECT FROM app.cli_agent_outbox q WHERE q.wid=o.wid AND q.op_id=o.id
                AND q.status NOT IN ('claimed','uncertain'))
            AND (o.op<>'answer' OR NOT $4 OR EXISTS(SELECT FROM app.cli_agent_requests a
                WHERE a.wid=o.wid AND a.id=o.args_json::jsonb->>'id' AND a.session_key=o.session_key
                  AND a.status='pending' AND a.decision_json IS NOT NULL))
            RETURNING o.op,o.session_key",
        )
        .bind(id)
        .bind(socket)
        .bind(now_ms())
        .bind(producer)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((op, key)) = row else {
            return Ok(false);
        };
        if op == "answer" {
            self.cli_settle_answer(id, "failed", Some("not_sent"))
                .await?;
        }
        self.cli_release_triage(id).await?;
        sqlx::query("UPDATE app.cli_agent_supervision_actions a SET status='failed',reason='not_executed',finished_at=$2
            FROM app.cli_op_receipts r WHERE r.wid=app.current_wid() AND r.op_id=$1
            AND r.source_key='supervision:'||a.id AND a.wid=r.wid AND a.status='sent'")
          .bind(id).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("DELETE FROM app.cli_op_receipts WHERE wid=app.current_wid() AND op_id=$1")
            .bind(id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        if matches!(op.as_str(), "start" | "continue") {
            self.cli_reconcile_launch(id, "failed", None, Some("not_sent"), c)
                .await?;
        }
        if matches!(op.as_str(), "archive" | "delete" | "stop_session") {
            self.cli_reap_settled_changes().await?;
        }
        if matches!(op.as_str(), "interrupt" | "stop_session") {
            sqlx::query("UPDATE app.cli_agent_queue_state q SET paused=0,pause_reason=NULL,updated_at=$2
                WHERE q.wid=app.current_wid() AND session_key=$1 AND pause_reason='stopped'
                AND NOT EXISTS(SELECT FROM app.cli_agent_ops o WHERE o.wid=q.wid AND o.session_key=q.session_key AND o.op IN ('interrupt','stop_session') AND o.status='sent')")
                .bind(key).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        }
        sqlx::query("DELETE FROM app.cli_agent_pastes WHERE wid=app.current_wid() AND op_id=$1")
            .bind(id)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let entry:Option<Value>=sqlx::query_scalar("SELECT to_jsonb(q) FROM app.cli_agent_outbox q
            WHERE wid=app.current_wid() AND op_id=$1 AND status IN ('claimed','uncertain') FOR UPDATE")
            .bind(id).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some(row) = entry {
            let wb = field(&row, "workbench_id")?;
            let body: Value = c.decrypt_json(field(&row, "body")?)?;
            // A team-only steer or replacement is tied to a specific turn.
            // It must never become a normal background send.
            let targeted = body["noQueueFallback"] == true
                || recovery::strict(&row, &body)
                || body["regenerate"] == true;
            if targeted {
                // Only the producer that proved pre-admission failure may
                // release this request. Keep the withdrawn row for history.
                let entry = field(&row, "id")?;
                sqlx::query(
                    "DELETE FROM app.cli_agent_send_requests WHERE wid=app.current_wid()
                    AND request_id=$1 AND outbox_id=$2",
                )
                .bind(field(&row, "request_id")?)
                .bind(entry)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
                sqlx::query(
                    "DELETE FROM app.cli_team_deliveries WHERE wid=app.current_wid()
                    AND op_id=$1 AND outbox_id=$2 AND NOT done",
                )
                .bind(id)
                .bind(entry)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            }
            sqlx::query("UPDATE app.cli_agent_outbox SET status=$2,op_id=NULL,error_code=$4,version=version+1,updated_at=$3
                WHERE wid=app.current_wid() AND op_id=$1")
                .bind(id).bind(if targeted {"withdrawn"} else {"pending"}).bind(now_ms()).bind(targeted.then_some("not_sent")).execute(self.connection()).await.map_err(db_error)?;
            self.cli_withdraw_pending(field(&row, "id")?, wb, c).await?;
            self.notify_on_commit(crate::postgres::topics::CLI_QUEUE);
            if producer {
                // Only the uncertainty created by a lost claim belongs to
                // this proof. Preserve user, failure, switch and retained pauses.
                sqlx::query("UPDATE app.cli_agent_queue_state q SET paused=0,pause_reason=NULL,updated_at=$2
                    WHERE wid=app.current_wid() AND workbench_id=$1 AND pause_reason='uncertain'
                    AND NOT EXISTS(SELECT FROM app.cli_agent_outbox o WHERE o.wid=q.wid AND o.workbench_id=q.workbench_id
                        AND (o.status='uncertain' OR (o.status='failed' AND o.seq<>0)))")
                    .bind(wb).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
            } else {
                self.cli_clear_pause(wb, false).await?;
            }
        }
        Ok(true)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codex_uses_dispatch_route_only() {
        let result = json!({"delivery":"unconfirmed"});
        for args in [
            json!(null),
            json!({}),
            json!({"sendVia":"terminal"}),
            json!({"liveIn":"nexbot","sendVia":"host"}),
        ] {
            assert!(unconfirmed("send", "d:codex:n", &result, &args))
        }
        assert!(!unconfirmed(
            "send",
            "d:codex:n",
            &result,
            &json!({"sendVia":"daemon"})
        ));
        assert!(unconfirmed(
            "steer",
            "d:codex:n",
            &json!({"accepted":false}),
            &Value::Null
        ));
        assert!(!unconfirmed(
            "send",
            "d:codex:n",
            &json!({"delivery":"unconfirmed","nativeQueued":true}),
            &Value::Null
        ));
    }
    #[test]
    fn account_upsert_meta_omits_access_code_and_api_key() {
        let pool_args = json!({
            "id": "acc_pool_1",
            "engine": "agy",
            "name": "pool.example.test",
            "team": true,
            "agyPool": {
                "gatewayUrl": "https://pool.example.test",
                "accessCode": "pool-onetime-code-secret-123"
            }
        });
        let pool_meta = op_args_meta(&pool_args, true);
        let pool_json = pool_meta.to_string();
        assert!(!pool_json.contains("pool-onetime-code-secret-123"));
        assert!(!pool_json.contains("accessCode"));
        assert_eq!(pool_meta["engine"], "agy");
        assert_eq!(pool_meta["id"], "acc_pool_1");
        assert_eq!(pool_meta["human"], true);

        let api_args = json!({
            "id": "acc_api_1",
            "engine": "claude",
            "name": "GLM",
            "api": {
                "baseUrl": "https://api.example.test",
                "key": "sk-synthetic-secret-key-456",
                "model": "glm-5"
            }
        });
        let api_meta = op_args_meta(&api_args, true);
        let api_json = api_meta.to_string();
        assert!(!api_json.contains("sk-synthetic-secret-key-456"));
        assert_eq!(api_meta["engine"], "claude");
        assert_eq!(api_meta["id"], "acc_api_1");
    }

}

#[test]
fn legacy_terminal_receipt_routes() {
    let cases: Value =
        serde_json::from_str(include_str!("../../../../../fixtures/D25/recovery.json")).unwrap();
    for row in cases["routes"].as_array().unwrap() {
        assert_eq!(
            unconfirmed("send", "d:codex:x", &row["result"], &row["args"]),
            row["unknown"]
        );
    }
}

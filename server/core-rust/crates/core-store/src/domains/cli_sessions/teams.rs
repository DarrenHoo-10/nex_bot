//! The source key identifies one D23 effect. This table only stores the
//! binding to its D25 receipt, never a copy of the caller's text or secrets.
use super::*;
use core_domain::access::EffectKey;
use core_domain::legacy_digest::{canonical, hash};

fn source(action: &Value) -> Result<(&str, &str)> {
    let id = field(action, "id")?;
    let op = match field(action, "op")? {
        "send" if action["dispatchId"].is_string() => "bot-send",
        "wake" if id.starts_with("wake:") => "wake-start",
        op => op,
    };
    let original = if op == "wake-start" {
        id.strip_prefix("wake:").ok_or(CoreError::Invalid)?
    } else {
        id
    };
    if original.is_empty() {
        return Err(CoreError::Invalid);
    }
    Ok((op, original))
}

fn matches_target(saved: &Value, a: &Value) -> bool {
    let Ok((op, id)) = source(a) else {
        return false;
    };
    if saved["op"] != op || saved["id"] != id {
        return false;
    }
    match op {
        "start" => {
            a.as_object().is_some_and(|fields| fields.len() == 4)
                && saved["deviceId"] == a["deviceId"]
                && saved["args"] == a["args"]
        }
        "wake" | "wake-start" => saved["deviceId"] == a["deviceId"],
        "send" | "bot-send" => {
            let actor = if op == "send" {
                let Some(run) = saved["runId"].as_str() else {
                    return false;
                };
                format!(
                    "team:{run}:{}",
                    if saved["workerId"].is_null() {
                        "lead"
                    } else {
                        "worker"
                    }
                )
            } else {
                if ["dispatchId", "toolCallId", "sentAt"]
                    .iter()
                    .any(|k| a[*k] != saved[*k])
                    || a["body"]["text"] != saved["text"]
                {
                    return false;
                }
                let Some(actor) = saved["actor"].as_str() else {
                    return false;
                };
                actor.to_owned()
            };
            saved["sessionKey"] == a["key"]
                && a["actor"] == actor
                && a["outboxId"] == saved["outboxId"]
                && a["body"].as_object().is_some_and(|b| b.len() == 4)
                && a["body"]["requestId"] == id
                && a["body"]["clientMessageId"] == id
                && a["body"]["delivery"]
                    == if saved["mode"] == "steer" {
                        "steer"
                    } else {
                        "send"
                    }
        }
        "stop" => {
            saved["sessionKey"] == a["key"]
                && a["force"] == (saved["force"] == true)
                && a["withdrawTeamOutbox"] == saved["withdrawTeamOutbox"]
        }
        "withdraw" | "approve" | "publish-requests" | "settle-steer" => {
            let mut copy = saved.clone();
            if let Some(o) = copy.as_object_mut() {
                o.remove("receipt");
            }
            copy == *a
        }
        _ => false,
    }
}

impl PgWrite {
    /// Unlike an ordinary launch, a resume must not bind a new child or
    /// resolve an old segment to a different active conversation. Do not
    /// use cli_resolve_board's most-recent tie breaker for this decision.
    pub(super) async fn cli_resume_board(&mut self, key: &str) -> Result<Option<String>> {
        let boards: Vec<(String, bool)> = sqlx::query_as(
            "SELECT w.id, coalesce(w.session_key=$1 AND w.deleted_at IS NULL AND w.archived=0
                AND w.kind IN ('main','worker') AND w.pending_handoff_json IS NULL
                AND w.device_id=s.device_id AND w.engine=s.engine
                AND (w.active_account_id IS NULL OR w.active_account_id=s.account_id)
                AND NOT EXISTS(SELECT FROM app.cli_board_changes c
                    WHERE (c.wid,c.workbench_id)=(w.wid,w.id))
                AND NOT EXISTS(SELECT FROM app.cli_agent_queue_state q
                    WHERE (q.wid,q.workbench_id)=(w.wid,w.id) AND q.paused<>0)
                AND NOT EXISTS(SELECT FROM app.cli_agent_outbox o
                    WHERE (o.wid,o.workbench_id)=(w.wid,w.id) AND o.status IN ('pending','claimed','uncertain')),false)
             FROM app.cli_agent_workbench w LEFT JOIN app.cli_agent_sessions s
               ON s.wid=w.wid AND s.key=$1
             WHERE w.wid=app.current_wid() AND (w.session_key=$1 OR w.id=$1 OR w.id=(
                 SELECT workbench_id FROM app.cli_agent_workbench_segments
                 WHERE wid=w.wid AND session_key=$1))
             LIMIT 2 FOR UPDATE OF w",
        )
        .bind(key)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        match boards.as_slice() {
            // First delivery, if necessary, will create the single board in cli_board_id.
            [] => Ok(None),
            [(id, true)] => Ok(Some(id.clone())),
            _ => Err(device_busy()),
        }
    }

    pub async fn cli_team_intent(&mut self, action: &Value, c: &WorkspaceCipher) -> Result<Value> {
        let (op, id) = source(action)?;
        let key = EffectKey::new("cli.team", id, op, 0)?;
        let epoch = i64::try_from(self.fence().epoch()).map_err(|_| CoreError::Invalid)?;
        let sealed:String=sqlx::query_scalar("SELECT e.payload FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key)
            WHERE e.wid=app.current_wid() AND e.effect_key=$1 AND e.operation=$2 AND o.payload_ref=$3 AND o.kind='cli.team'
             AND o.state='sending' AND o.claim_epoch=$4 AND o.claim_until>clock_timestamp() AND NOT e.lookup_only FOR SHARE OF e,o")
            .bind(key.as_str()).bind(op).bind(id).bind(epoch).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Forbidden)?;
        let saved: Value = c.decrypt_json(&sealed)?;
        if !matches_target(&saved, action) || saved["lookupOnly"] == true {
            return Err(CoreError::Forbidden);
        }
        Ok(saved)
    }

    /// Record the producer's explicit authorization refusal while the original
    /// lease is locked, before reserving a device operation. This tombstone
    /// competes for the same unique identity as a successful dispatch.
    pub async fn cli_reject_team_start(
        &mut self,
        action: &Value,
        live: &Value,
        c: &WorkspaceCipher,
    ) -> Result<Value> {
        let (op, id) = source(action)?;
        if op != "start" {
            return Err(CoreError::Forbidden);
        }
        self.cli_team_intent(action, c).await?;
        if self.cli_team_bound(action).await? {
            return self.cli_team_evidence(action, c).await;
        }
        let device = field(action, "deviceId")?;
        let socket = live["devices"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|d| d["id"] == device && d["online"] == true && d["syncing"] == false)
            .and_then(|d| d["generation"].as_str())
            .and_then(|s| Uuid::parse_str(s).ok());
        let online = match socket {
            Some(socket) => match self.cli_connected(device, socket).await {
                Ok(()) => true,
                Err(CoreError::Busy) => false,
                Err(e) => return Err(e),
            },
            None => false,
        };
        let mut safe = online;
        if let Some(proof) = team_resume(&action["args"])? {
            let key = format!("{device}:{}", proof.reference);
            let session = &live["sessions"][&key];
            safe &= session["teamBindingId"] != proof.binding_id
                && session["busy"] != true
                && session["writerUnknown"] != true
                && !matches!(session["state"].as_str(), Some("running" | "waiting"))
                && !self.cli_team_write_pending(&key).await?;
        }
        let identity = json!({"sourceKey":id,"deviceId":device,"online":online,
            "deniedStart":hash(&canonical(action)),"notExecuted":safe});
        // Never replace an earlier delivery, even an unresolved one. An
        // orphaned operation receipt is also evidence against this refusal.
        sqlx::query(
            "INSERT INTO app.cli_team_deliveries(wid,operation,source,identity_json,done)
             SELECT app.current_wid(),'start',$1,$2,true WHERE NOT EXISTS (
                SELECT FROM app.cli_op_receipts WHERE wid=app.current_wid() AND source_key=$3)
             ON CONFLICT(wid,operation,source) DO NOTHING",
        )
        .bind(id)
        .bind(identity)
        .bind(format!("team:start:{id}"))
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.cli_team_evidence(action, c).await
    }

    pub async fn cli_bind_team_effect(
        &mut self,
        action: &Value,
        op_id: Option<&str>,
        outbox: Option<&str>,
        done: bool,
    ) -> Result<()> {
        let (op, source) = source(action)?;
        let key = action["key"].as_str().or(action["sessionKey"].as_str());
        let mut identity = json!({"sourceKey":action["id"]});
        if let Some(k) = key {
            identity["key"] = json!(k);
        }
        for field in [
            "actor",
            "sentAt",
            "requestId",
            "deviceId",
            "dispatchId",
            "toolCallId",
        ] {
            if !action[field].is_null() {
                identity[field] = action[field].clone();
            }
        }
        let n=sqlx::query("INSERT INTO app.cli_team_deliveries AS d(wid,operation,source,identity_json,op_id,outbox_id,done)
           VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6)
           ON CONFLICT(wid,operation,source) DO UPDATE SET done=d.done OR excluded.done
           WHERE d.identity_json=excluded.identity_json AND d.op_id IS NOT DISTINCT FROM excluded.op_id AND d.outbox_id IS NOT DISTINCT FROM excluded.outbox_id")
            .bind(op).bind(source).bind(identity).bind(op_id).bind(outbox).bind(done).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    pub async fn cli_withdraw_team_pending(
        &mut self,
        key: &str,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(q) FROM app.cli_agent_outbox q WHERE wid=app.current_wid() AND session_key=$1 AND status='pending' ORDER BY id FOR UPDATE")
          .bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        for row in rows {
            let body: Value = c.decrypt_json(field(&row, "body")?)?;
            if body["actor"]
                .as_str()
                .is_some_and(|a| a.starts_with("team:"))
            {
                self.cli_edit(
                    "queue/withdraw",
                    &json!({"entryId":row["id"],"expectedVersion":row["version"]}),
                    c,
                )
                .await?;
            }
        }
        Ok(())
    }
    pub async fn cli_team_withdraw(&mut self, a: &Value, c: &WorkspaceCipher) -> Result<()> {
        let key = field(a, "sessionKey")?;
        let id = field(a, "outboxId")?;
        let row:Value=sqlx::query_scalar("SELECT to_jsonb(q) FROM app.cli_agent_outbox q WHERE wid=app.current_wid() AND id=$1 AND session_key=$2 AND request_id=$3 FOR UPDATE")
          .bind(id).bind(key).bind(field(a,"requestId")?).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        let b: Value = c.decrypt_json(field(&row, "body")?)?;
        if !field(&b, "actor")?.starts_with("team:") {
            return Err(CoreError::Forbidden);
        }
        if row["status"] != "withdrawn" {
            if row["status"] != "pending" {
                return Err(CoreError::UnknownEffect);
            }
            self.cli_edit(
                "queue/withdraw",
                &json!({"entryId":id,"expectedVersion":row["version"]}),
                c,
            )
            .await?;
        }
        self.cli_bind_team_effect(a, None, Some(id), true).await
    }
}

impl<M> PgTx<M> {
    pub async fn cli_team_bound(&mut self, action: &Value) -> Result<bool> {
        let (op, id) = source(action)?;
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_team_deliveries WHERE wid=app.current_wid() AND operation=$1 AND source=$2)")
            .bind(op).bind(id).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn cli_late_team_effect(&mut self, op_id: &str) -> Result<Option<(String, String)>> {
        sqlx::query_as("SELECT operation,source FROM app.cli_team_deliveries d WHERE wid=app.current_wid() AND
           (op_id=$1 OR outbox_id IN (SELECT id FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND op_id=$1))
           ORDER BY (operation='withdraw'),operation,source LIMIT 1").bind(op_id).fetch_optional(self.connection()).await.map_err(db_error)
    }
    /// Imported mail may lack a D25 binding. Accept only one exact
    /// actor/session match. The legacy batching delimiter is a literal plus.
    pub async fn cli_legacy_team_request(
        &mut self,
        a: &Value,
        c: &WorkspaceCipher,
    ) -> Result<Option<String>> {
        let key = field(a, "key")?;
        let actor = field(a, "actor")?;
        if !actor.starts_with("team:") {
            return Err(CoreError::Forbidden);
        }
        let exact = field(a, "id")?;
        let batch = if a["boundRequest"] == true {
            None
        } else {
            a["mailId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| format!("team-mail:{s}"))
        };
        let rows:Vec<(String,String)>=sqlx::query_as("SELECT q.request_id,q.body FROM app.cli_agent_outbox q JOIN app.cli_agent_workbench w ON w.wid=q.wid AND w.id=q.workbench_id
          WHERE q.wid=app.current_wid() AND q.session_key=$1 AND w.deleted_at IS NULL
            AND (q.status<>'withdrawn' OR q.error_code IS DISTINCT FROM 'not_sent')
            AND ($2::text IS NULL OR q.id=$2)
            AND (q.request_id=$3 OR $4::text IS NOT NULL AND ($2 IS NOT NULL OR q.request_id=$4 OR starts_with(q.request_id,$4||'+')))
          ORDER BY (q.request_id=$3) DESC LIMIT 2")
            .bind(key).bind(a["outboxId"].as_str()).bind(exact).bind(batch).fetch_all(self.connection()).await.map_err(db_error)?;
        let Some((req, body)) = rows.first() else {
            return Ok(None);
        };
        if (rows.len() > 1 && req != exact) || c.decrypt_json::<Value>(body)?["actor"] != actor {
            return Ok(None);
        }
        Ok(Some(req.clone()))
    }
    pub(super) async fn cli_team_write_pending(&mut self, key: &str) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.cli_agent_sessions WHERE wid=app.current_wid()
                           AND key=$1 AND state IN ('running','waiting'))
                OR EXISTS(SELECT FROM app.cli_agent_ops WHERE wid=app.current_wid() AND session_key=$1
                          AND (status IN ('sent','unknown') OR error_code='unknown'))
                OR EXISTS(SELECT FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND session_key=$1
                          AND status IN ('pending','claimed','uncertain'))
                OR EXISTS(SELECT FROM app.cli_turn_wait WHERE wid=app.current_wid() AND session_key=$1)
                OR EXISTS(SELECT FROM app.cli_agent_requests WHERE wid=app.current_wid()
                          AND session_key=$1 AND status='pending')",
        )
        .bind(key).fetch_one(self.connection()).await.map_err(db_error)
    }

    /// A failed status alone cannot authorize a second writer. Match the
    /// actual negative device receipt to the exact resume (including the
    /// account and binding), then check for work that arrived in the meantime.
    async fn cli_resume_rejected(
        &mut self,
        a: &Value,
        row: &Value,
        c: &WorkspaceCipher,
    ) -> Result<bool> {
        let Ok(Some(resume)) = team_resume(&a["args"]) else {
            return Ok(false);
        };
        let device = field(a, "deviceId")?;
        let key = format!("{device}:{}", resume.reference);
        if row["online"] != true
            || row["resultKey"] != key
            || self.cli_team_write_pending(&key).await?
        {
            return Ok(false);
        }
        let fingerprint = hash(&canonical(&json!([device, "start", a["args"]])));
        let sealed: Option<String> = sqlx::query_scalar(
            "SELECT r.reply FROM app.cli_op_receipts r
             JOIN app.cli_agent_ops o ON (o.wid,o.id)=(r.wid,r.op_id)
             JOIN app.cli_agent_sessions s ON (s.wid,s.key,s.device_id)=(o.wid,o.session_key,o.device_id)
             WHERE r.wid=app.current_wid() AND r.op_id=$1 AND r.source_key=$2
               AND r.fingerprint=$3 AND r.reply IS NOT NULL
               AND o.op='start' AND o.device_id=$4 AND o.session_key=$5 AND o.status='failed'
               AND o.args_json::jsonb->>'teamBindingHash'=$6
               AND s.account_id IS NOT DISTINCT FROM $7 AND s.hidden=0 AND s.state IN ('idle','stopped')",
        )
        .bind(field(row, "opId")?)
        .bind(format!("team:start:{}", field(a, "id")?))
        .bind(fingerprint)
        .bind(device)
        .bind(key)
        .bind(hash(resume.binding_id))
        .bind(a["args"]["accountId"].as_str())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some(sealed) = sealed else {
            return Ok(false);
        };
        let reply: Value = c.decrypt_json(&sealed)?;
        Ok(reply["opId"] == row["opId"]
            && reply["ok"] == false
            && reply["error"]["code"] == row["error"]
            && reply["result"].is_null()
            && reply.get("status").is_none_or(|status| status == "failed")
            && reply["uncertain"] != true
            && reply["notExecuted"] != false)
    }

    pub async fn cli_team_evidence(&mut self, a: &Value, c: &WorkspaceCipher) -> Result<Value> {
        let (op, id) = source(a)?;
        let row:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_object('identity',d.identity_json,'done',d.done,
            'unbound',d.op_id IS NULL AND d.outbox_id IS NULL,
            'online',EXISTS(SELECT FROM app.devices x JOIN app.cli_links l ON l.wid=x.wid AND l.device_id=x.id AND l.socket=x.connection
                WHERE x.wid=d.wid AND x.id=o.device_id AND x.status='bound'),
            'stopReply',CASE WHEN d.operation='stop' AND o.status='succeeded' THEN
               (SELECT r.reply FROM app.cli_op_receipts r WHERE (r.wid,r.op_id)=(o.wid,o.id)) END,
            'op',o.status,'opId',o.id,'resultKey',o.session_key,'error',o.error_code,'entry',q.status,'outboxId',q.id,'requestId',q.request_id,
            'body',q.body,'sessionKey',q.session_key,'deleted',w.deleted_at IS NOT NULL)
          FROM app.cli_team_deliveries d LEFT JOIN app.cli_agent_ops o ON o.wid=d.wid AND o.id=d.op_id
          LEFT JOIN app.cli_agent_outbox q ON q.wid=d.wid AND q.id=d.outbox_id
          LEFT JOIN app.cli_agent_workbench w ON w.wid=q.wid AND w.id=q.workbench_id
          WHERE d.wid=app.current_wid() AND d.operation=$1 AND d.source=$2")
          .bind(op).bind(id).fetch_optional(self.connection()).await.map_err(db_error)?;
        let unknown =
            || json!({"sourceKey":a["id"],"ok":false,"uncertain":true,"status":"unknown"});
        let Some(row) = row else { return Ok(unknown()) };
        let mut v = row["identity"].clone();
        if v["sourceKey"] != a["id"]
            || [
                "key",
                "deviceId",
                "requestId",
                "actor",
                "sentAt",
                "toolCallId",
                "dispatchId",
            ]
            .iter()
            .any(|k| !a[*k].is_null() && v[*k] != a[*k])
            || a["sessionKey"].is_string() && a["sessionKey"] != v["key"]
            || a["outboxId"].is_string() && row["outboxId"] != a["outboxId"]
        {
            return Err(CoreError::Conflict);
        }
        if let Some(digest) = v.get("deniedStart") {
            if op != "start"
                || row["done"] != true
                || row["unbound"] != true
                || digest != &hash(&canonical(a))
            {
                return Ok(unknown());
            }
            return Ok(
                json!({"sourceKey":id,"deviceId":v["deviceId"],"online":v["online"],
                "ok":false,"status":"failed","code":"forbidden","rejectedBeforeDispatch":true,
                "notExecuted":v["notExecuted"] == true,"error":"派工授权已失效，操作尚未发出"}),
            );
        }
        let status = if matches!(op, "send" | "bot-send") {
            if row["deleted"] == true
                || row["sessionKey"] != v["key"]
                || row["requestId"] != a["id"]
            {
                return Ok(unknown());
            }
            let b: Value = c.decrypt_json(field(&row, "body")?)?;
            if b["actor"] != v["actor"] {
                return Err(CoreError::Conflict);
            }
            v["deleted"] = row["deleted"].clone();
            v["outboxId"] = row["outboxId"].clone();
            v["requestId"] = row["requestId"].clone();
            match row["entry"].as_str() {
                Some("pending") => "queued",
                Some("claimed") if op == "send" => "queued",
                Some("confirmed" | "sent") => "sent",
                Some("failed") => "failed",
                Some("withdrawn") => "withdrawn",
                _ => "unknown",
            }
        } else if row["done"] == true {
            if op == "withdraw" {
                "withdrawn"
            } else {
                "succeeded"
            }
        } else if row["op"] == "succeeded" {
            if op == "stop" {
                let Some(receipt) = row["stopReply"].as_str() else {
                    return Ok(unknown());
                };
                let reply: Value = c.decrypt_json(receipt)?;
                if row["resultKey"] != v["key"] || reply["result"]["stopped"] != true {
                    return Ok(unknown());
                }
            }
            if op == "start" {
                // Both inline completion and lookup use the original, sealed
                // device reply. Never synthesize a binding from the intent.
                let Some(result) = self.cli_receipt_by_op(field(&row, "opId")?, c).await? else {
                    return Ok(unknown());
                };
                let Some((device, reference)) = row["resultKey"].as_str().and_then(session_key)
                else {
                    return Ok(unknown());
                };
                if v["deviceId"] != device
                    || result["ref"] != reference
                    || result["key"] != row["resultKey"]
                {
                    return Ok(unknown());
                }
                match team_resume(&a["args"]) {
                    Ok(Some(resume)) if resume.matches_result(device, &result) => {
                        v["teamBindingId"] = result["teamBindingId"].clone();
                        if result["workbenchId"].is_string() {
                            v["workbenchId"] = result["workbenchId"].clone();
                        }
                    }
                    Ok(None) if result.get("teamBindingId").is_none() => {}
                    _ => return Ok(unknown()),
                }
                v["ref"] = result["ref"].clone();
                if result["cwd"].as_str().is_some_and(|cwd| {
                    (1..=4096).contains(&cwd.encode_utf16().count()) && !cwd.contains('\0')
                }) {
                    v["cwd"] = result["cwd"].clone();
                }
                v["sessionKey"] = row["resultKey"].clone();
                v["key"] = row["resultKey"].clone();
            }
            "succeeded"
        } else if op == "start"
            && row["op"] == "failed"
            && a["args"]["team"].get("resume").is_some()
            && matches!(
                row["error"].as_str(),
                Some("conflict" | "not_found" | "invalid")
            )
        {
            if !self.cli_resume_rejected(a, &row, c).await? {
                return Ok(unknown());
            }
            v["online"] = json!(true);
            v["notExecuted"] = json!(true);
            v["code"] = row["error"].clone();
            "failed"
        } else if row["op"] == "failed" && row["error"] == "not_sent" {
            // This local outcome is only written after confirmed rejection
            // before D04 admission. A missing row cannot establish it.
            if row["online"] == true {
                v["online"] = json!(true);
                if op != "start" || a["args"]["team"].get("resume").is_none() {
                    v["notExecuted"] = json!(true);
                }
                "failed"
            } else {
                "unknown"
            }
        } else if row["op"] == "failed"
            && row["error"].is_string()
            && !matches!(
                row["error"].as_str(),
                Some(
                    "unknown"
                        | "internal"
                        | "timeout"
                        | "rate_limited"
                        | "device_offline"
                        | "hc_unavailable"
                )
            )
        {
            "failed"
        } else {
            "unknown"
        };
        // Only a bound, definitive device refusal can authorize a fresh stop.
        // Never infer this from an absent receipt or from a transport timeout.
        if op == "stop"
            && status == "failed"
            && row["error"] == "busy"
            && row["resultKey"] == v["key"]
        {
            v["code"] = json!("busy");
        }
        v["ok"] = json!(matches!(status, "sent" | "succeeded" | "queued"));
        v["status"] = json!(status);
        if status == "unknown" {
            v["uncertain"] = json!(true);
        }
        Ok(v)
    }
}

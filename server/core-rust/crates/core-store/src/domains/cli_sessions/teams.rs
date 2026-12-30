//! The source key identifies one D23 effect. This table only stores the
//! binding to its D25 receipt, never a copy of the caller's text or secrets.
use super::*;
use core_domain::access::EffectKey;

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
        "start" => saved["deviceId"] == a["deviceId"] && saved["args"] == a["args"],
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
    pub async fn cli_team_evidence(&mut self, a: &Value, c: &WorkspaceCipher) -> Result<Value> {
        let (op, id) = source(a)?;
        let row:Option<Value>=sqlx::query_scalar("SELECT jsonb_build_object('identity',d.identity_json,'done',d.done,
            'online',EXISTS(SELECT FROM app.devices x JOIN app.cli_links l ON l.wid=x.wid AND l.device_id=x.id AND l.socket=x.connection
                WHERE x.wid=d.wid AND x.id=o.device_id AND x.status='bound'),
            'stopReply',CASE WHEN d.operation='stop' AND o.status='succeeded' THEN
               (SELECT r.reply FROM app.cli_op_receipts r WHERE (r.wid,r.op_id)=(o.wid,o.id)) END,
            'op',o.status,'resultKey',o.session_key,'error',o.error_code,'entry',q.status,'outboxId',q.id,'requestId',q.request_id,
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
                if !row["resultKey"].is_string() {
                    return Ok(unknown());
                }
                v["sessionKey"] = row["resultKey"].clone();
                v["key"] = row["resultKey"].clone();
            }
            "succeeded"
        } else if row["op"] == "failed" && row["error"] == "not_sent" {
            // This local outcome is only written after confirmed rejection
            // before D04 admission. A missing row cannot establish it.
            if row["online"] == true {
                v["online"] = json!(true);
                v["notExecuted"] = json!(true);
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

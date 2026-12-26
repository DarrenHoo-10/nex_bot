use super::*;
use crate::ReadTx;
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
    if !matches!(op, "send" | "steer")
        || !session_key(key).is_some_and(|(_, r)| r.starts_with("codex:"))
    {
        return false;
    }
    if op == "steer" && result["accepted"] == false {
        return true;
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
    match op {
        "start" | "continue" => r["ref"].as_str().and_then(session_ref).is_some(),
        "send" => r["started"].is_boolean() && counter(&r["turn"]).is_ok(),
        "steer" => r["accepted"].is_boolean(),
        "stop_session" => r["stopped"].is_boolean(),
        "answer" | "interrupt" => r["outcome"].is_string(),
        "file" | "history_image" => r["data"].is_string(),
        "attach" => r["path"].is_string(),
        "read" => r["items"].is_array() && r["more"].is_boolean(),
        _ => true,
    }
}

impl<M> PgTx<M> {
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
impl PgWrite {
    pub async fn cli_reserve(
        &mut self,
        req: &Operation<'_>,
        cipher: &WorkspaceCipher,
    ) -> Result<Reservation> {
        if req.source.starts_with("supervision:") || req.source.starts_with("triage_answer:") {
            self.lock_workflow().await?;
        }
        if req.source.starts_with("triage_answer:") {
            // Keep an explicit failure readable by its original caller until
            // a new user decision replaces it. Never discard an unknown.
            sqlx::query(
                "DELETE FROM app.cli_op_receipts r USING app.cli_agent_ops o
                WHERE r.wid=app.current_wid() AND r.source_key=$1 AND o.wid=r.wid AND o.id=r.op_id
                AND o.status='failed' AND o.error_code IS NOT NULL AND o.error_code<>'unknown'",
            )
            .bind(req.source)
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
            if decision["id"] != card
                || decision["decision"] != "allow"
                || self.cli_triage_card(card, cipher).await?.is_none()
            {
                return Err(CoreError::Conflict);
            }
            let key = self.cli_answer(decision, cipher).await?;
            if key != format!("{}:{}", req.device, field(req.args, "ref")?) {
                return Err(CoreError::Forbidden);
            }
        }
        let id = Uuid::new_v4().to_string();
        let key = req.args["ref"]
            .as_str()
            .map(|r| format!("{}:{r}", req.device));
        let mut meta = json!({});
        if matches!(
            self.context().principal(),
            core_domain::access::Principal::User(_)
        ) && self.context().session().is_some_and(|s| s.id == req.actor)
        {
            meta["human"] = json!(true);
        }
        for k in [
            "ref",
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
            if let Some(v) = req.args.get(k) {
                meta[k] = v.clone()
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
            && !matches!(req.op, "interrupt" | "stop_session")
        {
            sqlx::query("SELECT key FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1 FOR UPDATE").bind(key).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
            let busy:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_agent_ops WHERE wid=app.current_wid() AND session_key=$1 AND status='sent' AND op NOT IN ('interrupt','stop_session'))").bind(key).fetch_one(self.connection()).await.map_err(db_error)?;
            if busy {
                return Err(CoreError::Busy);
            }
        }
        let now = now_ms();
        sqlx::query("INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,'sent',$6,$7)")
 .bind(&id).bind(req.device).bind(&key).bind(req.op).bind(meta.to_string()).bind(req.actor).bind(now).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("INSERT INTO app.cli_op_receipts(wid,source_key,fingerprint,op_id,socket,deadline) VALUES(app.current_wid(),$1,$2,$3,$4,$5)")
 .bind(req.source).bind(fp).bind(&id).bind(req.socket).bind(now+req.timeout).execute(self.connection()).await.map_err(db_error)?;
        if req.op == "stop_session"
            || req.op == "interrupt" && req.source.starts_with("user:interrupt:")
        {
            sqlx::query("UPDATE app.cli_agent_queue_state SET paused=1,pause_reason='stopped',updated_at=$2 WHERE wid=app.current_wid() AND session_key=$1").bind(&key).bind(now).execute(self.connection()).await.map_err(db_error)?;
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
        if matches!(status.as_str(), "failed" | "succeeded") {
            return Ok(true);
        }
        let args = serde_json::from_str(&meta).unwrap_or(Value::Null);
        let ok = v["ok"].as_bool().ok_or(CoreError::Invalid)?;
        let mut reply = v.clone();
        let result = &v["result"];
        let valid = if ok {
            valid(&op, result)
        } else {
            v["error"]["code"].is_string()
        };
        let uncertain =
            !valid || ok && unconfirmed(&op, key.as_deref().unwrap_or(""), result, &args);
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
            Some("unconfirmed")
        } else {
            v["error"]["code"].as_str()
        };
        if ok
            && !uncertain
            && matches!(op.as_str(), "send" | "steer" | "start" | "continue")
            && let Some(turn) = result["turn"].as_i64()
        {
            sqlx::query("UPDATE app.cli_agent_ops SET args_json=jsonb_set(args_json::jsonb,'{turn}',to_jsonb($2::bigint))::text WHERE wid=app.current_wid() AND id=$1")
                .bind(id).bind(turn).execute(self.connection()).await.map_err(db_error)?;
        }
        let mut target = key;
        if matches!(op.as_str(), "start" | "continue") && ok && valid {
            let key = format!("{device}:{}", field(result, "ref")?);
            reply["result"]["key"] = json!(key);
            target = Some(key);
        }
        let now = now_ms();
        sqlx::query("UPDATE app.cli_agent_ops SET status=$2,error_code=$3,finished_at=$4,session_key=$5 WHERE wid=app.current_wid() AND id=$1").bind(id).bind(state).bind(code).bind(now).bind(&target).execute(self.connection()).await.map_err(db_error)?;
        if op == "answer"
            && ok
            && !uncertain
            && let Some(card) = args["id"].as_str()
        {
            sqlx::query("UPDATE app.cli_agent_requests SET status='answered',decided_by='user' WHERE wid=app.current_wid() AND id=$1 AND split_part(session_key,':',1)=$2 AND status='pending'").bind(card).bind(device).execute(self.connection()).await.map_err(db_error)?;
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
        let wb:Option<String>=sqlx::query_scalar("UPDATE app.cli_agent_outbox SET status=$2,error_code=$3,updated_at=$4,version=version+1 WHERE wid=app.current_wid() AND op_id=$1 AND status IN ('claimed','uncertain') RETURNING workbench_id")
 .bind(id).bind(if uncertain{"uncertain"}else if ok&&op=="compact"{"confirmed"}else if ok{"sent"}else{"failed"}).bind(code).bind(now).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some(wb) = wb {
            if status == "unknown" && ok && !uncertain {
                self.cli_clear_pause(&wb, op != "compact").await?;
                return Ok(valid);
            }
            sqlx::query("UPDATE app.cli_agent_queue_state SET paused=$2,pause_reason=$3,updated_at=$4 WHERE wid=app.current_wid() AND workbench_id=$1 AND (pause_reason IS NULL OR pause_reason='uncertain')")
 .bind(wb).bind(i64::from(uncertain||!ok)).bind(if uncertain{Some("uncertain")}else if !ok{Some("failed")}else{None}).bind(now).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(valid)
    }
    pub async fn cli_recover(&mut self, restart: bool) -> Result<bool> {
        let now = now_ms();
        let n=sqlx::query("WITH expired AS (SELECT o.id FROM app.cli_agent_ops o LEFT JOIN app.cli_op_receipts r ON r.wid=o.wid AND r.op_id=o.id
 WHERE o.wid=app.current_wid() AND o.status='sent' AND ($1 OR coalesce(r.deadline,o.created_at+300000)<=$2)
 ORDER BY o.created_at,o.id LIMIT 100 FOR UPDATE OF o SKIP LOCKED)
 UPDATE app.cli_agent_ops SET status='unknown',finished_at=$2 WHERE wid=app.current_wid() AND id IN(SELECT id FROM expired)")
 .bind(restart).bind(now).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        let m=sqlx::query("WITH lost AS (SELECT q.id FROM app.cli_agent_outbox q LEFT JOIN app.cli_agent_ops o ON o.wid=q.wid AND o.id=q.op_id WHERE q.wid=app.current_wid() AND q.status='claimed' AND (o.status='unknown' OR (o.id IS NULL AND ($1 OR q.updated_at<$2::bigint-300000))) ORDER BY q.created_at,q.id LIMIT 100 FOR UPDATE OF q SKIP LOCKED),
 changed AS (UPDATE app.cli_agent_outbox SET status='uncertain',version=version+1,updated_at=$2 WHERE wid=app.current_wid() AND id IN(SELECT id FROM lost) RETURNING workbench_id)
 UPDATE app.cli_agent_queue_state SET paused=1,pause_reason='uncertain',updated_at=$2 WHERE wid=app.current_wid() AND (pause_reason IS NULL OR pause_reason IN ('failed','uncertain')) AND workbench_id IN(SELECT workbench_id FROM changed)")
 .bind(restart).bind(now).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        Ok(n == 100 || m == 100)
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
}

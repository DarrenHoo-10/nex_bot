use super::*;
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
        let fp = hash(&canonical(&json!([req.device, req.op, req.args])));
        if let Some(v) = self.cli_receipt(req.source, Some(&fp), cipher).await? {
            return Ok(Reservation::Replay(v));
        }
        self.cli_connected(req.device, req.socket).await?;
        let id = Uuid::new_v4().to_string();
        let mut key = req.args["ref"]
            .as_str()
            .map(|r| format!("{}:{r}", req.device));
        if req.op == "answer" {
            key=Some(sqlx::query_scalar("SELECT session_key FROM app.cli_agent_requests WHERE wid=app.current_wid() AND id=$1 AND split_part(session_key,':',1)=$2 AND status='pending' AND tool NOT LIKE 'nexbot:%' AND expires_at>$3 FOR UPDATE")
            .bind(field(req.args,"id")?).bind(req.device).bind(now_ms()).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?);
        }
        let mut meta = json!({});
        for k in [
            "ref",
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
            && !matches!(req.op, "interrupt" | "stop_session" | "archive" | "delete")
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
            && !req.source.starts_with("switch:")
            && !req.source.starts_with("abandoned:")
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
        if status=="succeeded" || status=="failed" && !sqlx::query_scalar::<_,bool>("SELECT coalesce(error_code='unknown',false) FROM app.cli_agent_ops WHERE wid=app.current_wid() AND id=$1").bind(id).fetch_one(self.connection()).await.map_err(db_error)? {
            return Ok(true);
        }
        let args = serde_json::from_str(&meta).unwrap_or(Value::Null);
        let ok = v["ok"].as_bool().ok_or(CoreError::Invalid)?;
        let mut reply = v.clone();
        let result = &v["result"];
        let valid = if ok {
            valid(&op, result)
                && !(op == "answer"
                    && key
                        .as_deref()
                        .and_then(session_key)
                        .is_some_and(|(_, r)| r.starts_with("codex:"))
                    && !matches!(result["outcome"].as_str(), Some("ok" | "queued")))
        } else {
            v["error"]["code"].is_string()
        };
        let uncertain = !valid
            || !ok && v["error"]["code"] == "unknown"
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
            sqlx::query("UPDATE app.cli_agent_requests SET status='answered',decided_by='user' WHERE wid=app.current_wid() AND id=$1 AND split_part(session_key,':',1)=$2 AND status='pending' AND tool NOT LIKE 'nexbot:%'").bind(card).bind(device).execute(self.connection()).await.map_err(db_error)?;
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
        Ok(valid)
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

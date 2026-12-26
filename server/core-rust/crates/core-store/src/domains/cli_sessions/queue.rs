use super::*;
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
        v["errorCode"] = row["error_code"].take()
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

impl<M> PgTx<M> {
    pub async fn cli_queue(&mut self, key: &str, cipher: &WorkspaceCipher) -> Result<Value> {
        let (wb,k,p,reason):(String,String,i64,Option<String>)=sqlx::query_as("SELECT w.id,coalesce(w.session_key,''),coalesce(q.paused,0),q.pause_reason FROM app.cli_agent_workbench w LEFT JOIN app.cli_agent_queue_state q ON q.wid=w.wid AND q.workbench_id=w.id WHERE w.wid=app.current_wid() AND (w.id=$1 OR w.session_key=$1) AND w.deleted_at IS NULL ORDER BY w.updated_at DESC,w.legacy_seq DESC LIMIT 1")
 .bind(key).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(q) FROM app.cli_agent_outbox q WHERE wid=app.current_wid() AND workbench_id=$1 AND status NOT IN ('confirmed','withdrawn') ORDER BY seq,id LIMIT 500")
 .bind(&wb).fetch_all(self.connection()).await.map_err(db_error)?;
        let mut view = json!({"workbenchId":wb,"sessionKey":k,"paused":p!=0,"entries":rows.into_iter().map(|r|entry(r,cipher)).collect::<Result<Vec<_>>>()?});
        if let Some(r) = reason.filter(|s| s != "uncertain") {
            view["pauseReason"] = json!(r)
        }
        Ok(view)
    }
    pub async fn cli_send_receipt(&mut self, key: &str, req: &str, client: &str) -> Result<Value> {
        let (id,status,version):(String,String,i64)=sqlx::query_as("SELECT id,status,version FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2 AND client_message_id=$3")
 .bind(key).bind(req).bind(client).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        let mut v = json!({"messageId":id,"operationId":null,"status":public_status(&status),"version":version,"queued":!matches!(status.as_str(),"sent"|"confirmed")});
        if status == "failed" {
            v["errorMessage"] = json!("发送失败")
        }
        Ok(v)
    }
    pub async fn cli_heads(&mut self, devices: &[String]) -> Result<Vec<String>> {
        sqlx::query_scalar("SELECT w.session_key FROM app.cli_agent_workbench w JOIN app.cli_agent_queue_state q ON q.wid=w.wid AND q.workbench_id=w.id
 JOIN app.cli_agent_sessions s ON s.wid=w.wid AND s.key=w.session_key
 JOIN LATERAL (SELECT status,created_at,delivery FROM app.cli_agent_outbox o WHERE o.wid=w.wid AND o.workbench_id=w.id AND status IN ('pending','claimed','uncertain') ORDER BY seq,id LIMIT 1) h ON h.status='pending'
 WHERE w.wid=app.current_wid() AND w.device_id=ANY($1) AND w.deleted_at IS NULL AND w.pending_handoff_json IS NULL AND q.paused=0
 AND (s.state='idle' OR (h.delivery='steer' AND s.state='running')) ORDER BY h.created_at,w.id LIMIT 32")
 .bind(devices).fetch_all(self.connection()).await.map_err(db_error)
    }
}
impl PgWrite {
    pub async fn cli_board_id(&mut self, key: &str) -> Result<String> {
        let s:Value=sqlx::query_scalar("SELECT to_jsonb(s) FROM app.cli_agent_sessions s WHERE wid=app.current_wid() AND key=$1 FOR UPDATE").bind(key).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        if let Some(id)=sqlx::query_scalar("SELECT id FROM app.cli_agent_workbench WHERE wid=app.current_wid() AND session_key=$1 AND deleted_at IS NULL ORDER BY updated_at DESC,legacy_seq DESC LIMIT 1 FOR UPDATE").bind(key).fetch_optional(self.connection()).await.map_err(db_error)?{return Ok(id)}
        let id = uid();
        sqlx::query("INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,cwd,title,created_at,updated_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$7)")
 .bind(&id).bind(key).bind(field(&s,"device_id")?).bind(field(&s,"engine")?).bind(field(&s,"cwd")?).bind(field(&s,"title")?).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        Ok(id)
    }
    pub async fn cli_submit(
        &mut self,
        key: &str,
        b: &Value,
        cipher: &WorkspaceCipher,
    ) -> Result<Value> {
        text(b)?;
        let req = field(b, "requestId")?;
        let client = field(b, "clientMessageId")?;
        if ![req, client]
            .iter()
            .all(|s| (1..=128).contains(&s.encode_utf16().count()))
            || !matches!(field(b, "delivery")?, "send" | "queue" | "steer")
        {
            return Err(CoreError::Invalid);
        }
        let wb = self.cli_board_id(key).await?;
        let shape = fingerprint(key, b)?;
        let digest = hash(&shape);
        if let Some(fp)=sqlx::query_scalar::<_,String>("SELECT fingerprint FROM app.cli_agent_send_requests WHERE wid=app.current_wid() AND request_id=$1").bind(req).fetch_optional(self.connection()).await.map_err(db_error)?{
 if fp!=shape&&fp!=digest{return Err(CoreError::Conflict)}
 return self.cli_send_receipt(key,req,client).await.map_err(|e|if e==CoreError::NotFound{CoreError::Conflict}else{e})
 }
        let now = now_ms();
        let id = uid();
        let seq:i64=sqlx::query_scalar("INSERT INTO app.cli_agent_queue_state AS q(wid,workbench_id,session_key,next_seq,updated_at) VALUES(app.current_wid(),$1,$2,2,$3)
 ON CONFLICT(wid,workbench_id) DO UPDATE SET next_seq=q.next_seq+1,updated_at=$3 RETURNING next_seq-1")
 .bind(&wb).bind(key).bind(now).fetch_one(self.connection()).await.map_err(db_error)?;
        sqlx::query("INSERT INTO app.cli_agent_outbox(wid,id,workbench_id,session_key,seq,client_message_id,request_id,body,revises_message_id,delivery,status,created_at,updated_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,'pending',$10,$10)")
 .bind(&id).bind(wb).bind(key).bind(seq).bind(client).bind(req).bind(cipher.encrypt_json(b)?).bind(b["revisesMessageId"].as_str()).bind(field(b,"delivery")?).bind(now).execute(self.connection()).await.map_err(db_error)?;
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
        self.cli_send_receipt(key, req, client).await
    }
    pub async fn cli_claim(
        &mut self,
        key: &str,
        socket: Uuid,
        via: Option<&str>,
        cipher: &WorkspaceCipher,
    ) -> Result<Option<Dispatch>> {
        let (device, r) = session_key(key).ok_or(CoreError::Invalid)?;
        let wb = self.cli_board_id(key).await?;
        let row:Option<Value>=sqlx::query_scalar("SELECT to_jsonb(o)||jsonb_build_object('state',s.state) FROM app.cli_agent_outbox o JOIN app.cli_agent_queue_state q ON o.wid=q.wid AND o.workbench_id=q.workbench_id JOIN app.cli_agent_sessions s ON o.wid=s.wid AND o.session_key=s.key
 JOIN app.cli_agent_workbench w ON w.wid=o.wid AND w.id=o.workbench_id
 WHERE o.wid=app.current_wid() AND o.workbench_id=$1 AND o.session_key=$2 AND w.pending_handoff_json IS NULL AND q.paused=0 AND o.status IN ('pending','uncertain','claimed')
 ORDER BY o.seq,o.id LIMIT 1 FOR UPDATE OF o,q")
 .bind(wb).bind(key).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(row) = row else { return Ok(None) };
        let steer = row["delivery"] == "steer";
        if row["status"] != "pending"
            || row["state"] != "idle" && !(steer && row["state"] == "running")
        {
            return Ok(None);
        }
        let b: Value = cipher.decrypt_json(field(&row, "body")?)?;
        let mut args = json!({"ref":r,"text":text(&b)?});
        let mut op = if steer { "steer" } else { "send" };
        let mut timeout = 70000;
        if row["seq"] == 0 {
            op = "compact";
            args = json!({"ref":r,"instructions":b["text"],"requestedAt":row["created_at"]});
            timeout = 300000
        } else if !steer {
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
        let entry = field(&row, "id")?;
        let req = Operation {
            actor: b["actor"].as_str().unwrap_or("user"),
            device,
            source: &format!("queue:{entry}"),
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
        Ok(Some(Dispatch {
            device: device.into(),
            op: op.into(),
            id,
            args,
            timeout,
        }))
    }
    pub async fn cli_edit(
        &mut self,
        action: &str,
        data: &Value,
        cipher: &WorkspaceCipher,
    ) -> Result<Value> {
        if action == "queue/resume" {
            let key = field(data, "key")?;
            let n=sqlx::query("UPDATE app.cli_agent_queue_state SET paused=0,pause_reason=NULL,updated_at=$2 WHERE wid=app.current_wid() AND (session_key=$1 OR workbench_id=$1) AND pause_reason IS DISTINCT FROM 'uncertain'")
 .bind(key).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
            if n.rows_affected() == 0 {
                return Err(CoreError::Conflict);
            }
            return Ok(json!({"ok":true}));
        }
        let id = field(data, "entryId")?;
        let version = counter(&data["expectedVersion"])?;
        let row:Value=sqlx::query_scalar("SELECT to_jsonb(o) FROM app.cli_agent_outbox o WHERE wid=app.current_wid() AND id=$1 FOR UPDATE").bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        if row["version"] != version
            || row["status"] != "pending"
                && !(action == "queue/withdraw" && row["status"] == "failed")
        {
            return Err(CoreError::Conflict);
        }
        let mut b: Value = cipher.decrypt_json(field(&row, "body")?)?;
        if action == "queue/edit" {
            b["text"] = json!(text(data)?);
            if let Some(m) = b.as_object_mut() {
                m.remove("pasteRanges");
            }
        }
        let updated:Value=sqlx::query_scalar("UPDATE app.cli_agent_outbox AS q SET status=CASE WHEN $2='queue/withdraw' THEN 'withdrawn' ELSE status END,
 delivery=CASE WHEN $2='queue/steer' THEN 'steer' ELSE delivery END,body=$3,version=version+1,updated_at=$4 WHERE wid=app.current_wid() AND id=$1 RETURNING to_jsonb(q)")
 .bind(id).bind(action).bind(cipher.encrypt_json(&b)?).bind(now_ms()).fetch_one(self.connection()).await.map_err(db_error)?;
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

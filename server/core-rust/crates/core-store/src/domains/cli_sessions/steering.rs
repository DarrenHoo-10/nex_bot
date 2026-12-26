//! Waiting guidance is a two-operation protocol. A failed or unknown
//! interrupt must never be interpreted as permission to send.
use super::*;

fn changed() -> CoreError {
    CoreError::Cli {
        code: core_wire::public::CliErrorCode::TurnChanged,
        message: "".into(),
    }
}

pub(super) fn edit_body(b: &Value, text: &str) -> Value {
    let mut updated = json!({"text":text});
    if let Some(settings) = b.get("claudeSettings") {
        updated["claudeSettings"] = settings.clone()
    }
    let Some(original) = b["text"].as_str() else {
        return updated;
    };
    if paste_layout(original, &b["pasteRanges"]).is_err() {
        return updated;
    }
    let old: Vec<_> = original.encode_utf16().collect();
    let new: Vec<_> = text.encode_utf16().collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mut kept = vec![];
    for r in b["pasteRanges"].as_array().into_iter().flatten() {
        let start = r["start"].as_u64().unwrap_or_default() as usize;
        let len = r["length"].as_u64().unwrap_or_default() as usize;
        if start + len <= prefix {
            kept.push(r.clone())
        } else if start >= old.len() - suffix {
            kept.push(json!({"start":start+new.len()-old.len(),"length":len}))
        }
    }
    if !kept.is_empty() {
        updated["pasteRanges"] = Value::Array(kept)
    }
    updated
}

impl PgWrite {
    pub(super) async fn cli_guidance(&mut self, key: &str, b: &Value, text: &str) -> Result<()> {
        let (engine,state,managed):(String,String,bool)=sqlx::query_as("SELECT engine,state,coalesce(live_in='nexbot' AND terminal<>'',false) FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1 FOR UPDATE")
        .bind(key).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        let pending:Vec<(String,String,String)>=sqlx::query_as("SELECT id,kind,tool FROM app.cli_agent_requests WHERE wid=app.current_wid() AND session_key=$1 AND status='pending' AND expires_at>$2 LIMIT 2 FOR UPDATE")
        .bind(key).bind(now_ms()).fetch_all(self.connection()).await.map_err(db_error)?;
        if let Some(q) = b["questionId"].as_str() {
            if b["interruptWaiting"] == true
                || !managed
                || engine != "claude"
                || !matches!(state.as_str(), "running" | "waiting")
                || !matches!(&pending[..],[(id,kind,tool)] if id==q && kind=="question" && tool=="AskUserQuestion")
            {
                return Err(changed());
            }
            if guidance(text).encode_utf16().count() > 2000 {
                return Err(CoreError::TooLarge);
            }
        } else if !pending.is_empty()
            || if b["interruptWaiting"] == true {
                !managed || engine != "claude" || state != "waiting"
            } else {
                !matches!(state.as_str(), "running" | "idle")
            }
        {
            return Err(changed());
        }
        Ok(())
    }

    pub(super) async fn cli_expected_turn(
        &mut self,
        key: &str,
        expected: &str,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let items:Vec<String>=sqlx::query_scalar("SELECT body FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 ORDER BY seq DESC,ts DESC,legacy_seq DESC LIMIT 50")
        .bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        for encrypted in items {
            let item: Value = c.decrypt_json(&encrypted)?;
            let actual = if item["kind"] == "turn" {
                if item["phase"] != "started" {
                    return Err(changed());
                }
                item["id"].as_str()
            } else {
                item["turnId"].as_str()
            };
            if let Some(id) = actual {
                return if id == expected || id == format!("{expected}:started") {
                    Ok(())
                } else {
                    Err(changed())
                };
            }
        }
        Err(changed())
    }

    pub(super) async fn cli_after_interrupt(
        &mut self,
        row: &Value,
        body: &mut Value,
        op_id: &str,
        result: &Value,
        c: &WorkspaceCipher,
    ) -> Result<bool> {
        let key = field(row, "session_key")?;
        let wb = field(row, "workbench_id")?;
        if body["interruptWaiting"] != true || result["outcome"] != "interrupted" {
            return Ok(false);
        }
        let generation:Option<Uuid>=sqlx::query_scalar("SELECT r.socket FROM app.cli_op_receipts r JOIN app.cli_links l ON l.wid=r.wid AND l.socket=r.socket
        JOIN app.cli_agent_queue_state q ON q.wid=r.wid AND q.workbench_id=$2 AND q.session_key=$3 AND q.paused=0
        WHERE r.wid=app.current_wid() AND r.op_id=$1 AND l.device_id=split_part($3,':',1)
        AND NOT EXISTS(SELECT FROM app.cli_agent_requests WHERE wid=r.wid AND session_key=$3 AND status='pending' AND expires_at>$4)")
        .bind(op_id).bind(wb).bind(key).bind(now_ms()).fetch_optional(self.connection()).await.map_err(db_error)?;
        let Some(socket) = generation else {
            return Ok(false);
        };
        body["interruptWaiting"] = json!(false);
        body["afterInterrupt"] = json!(socket);
        sqlx::query("UPDATE app.cli_agent_outbox SET status='pending',op_id=NULL,version=version+1,body=$2,updated_at=$3 WHERE wid=app.current_wid() AND id=$1")
        .bind(field(row,"id")?).bind(c.encrypt_json(body)?).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        Ok(true)
    }
    pub(super) async fn cli_return_entry(
        &mut self,
        row: &Value,
        b: &Value,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let mut edited = b.clone();
        let obj = edited.as_object_mut().ok_or(CoreError::Invalid)?;
        for field in [
            "interruptWaiting",
            "questionId",
            "afterInterrupt",
            "expectedTurnId",
            "fromQueue",
        ] {
            obj.remove(field);
        }
        sqlx::query("UPDATE app.cli_agent_outbox SET status='pending',op_id=NULL,error_code=NULL,delivery=CASE WHEN delivery='steer' THEN 'queue' ELSE delivery END,version=version+1,body=$2,updated_at=$3 WHERE wid=app.current_wid() AND id=$1")
        .bind(field(row,"id")?).bind(c.encrypt_json(&edited)?).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
pub(super) fn guidance(text: &str) -> String {
    format!("用户取消了当前提问，改为以下指示：\n{text}")
}
impl PgWrite {
    pub(super) async fn cli_pending_card(&mut self, key: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_agent_requests WHERE wid=app.current_wid() AND session_key=$1 AND status='pending' AND expires_at>$2)")
.bind(key).bind(now_ms()).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub(super) async fn cli_wait_for_turn(
        &mut self,
        key: &str,
        id: &str,
        result: &Value,
    ) -> Result<()> {
        if result["started"] != true {
            return Ok(());
        }
        sqlx::query("INSERT INTO app.cli_turn_wait(wid,session_key,socket,turn)
SELECT r.wid,$1,r.socket,$3 FROM app.cli_op_receipts r JOIN app.cli_agent_ops o ON r.wid=o.wid AND r.op_id=o.id
WHERE r.wid=app.current_wid() AND r.op_id=$2 AND NOT EXISTS(
SELECT FROM app.cli_session_attention a JOIN app.cli_turn_end t USING(wid,session_key) WHERE a.wid=r.wid AND a.session_key=$1 AND a.turn_ended_at>=o.created_at AND (t.turn=$3 OR $3::bigint IS NULL))
ON CONFLICT(wid,session_key) DO UPDATE SET socket=excluded.socket,turn=excluded.turn")
.bind(key).bind(id).bind(result["turn"].as_i64()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
#[test]
fn legacy_edit_keeps_only_complete_utf16_blocks() {
    let data: Value =
        serde_json::from_str(include_str!("../../../../../fixtures/D25/waiting.json")).unwrap();
    let b = json!({"text":data["previous"],"pasteRanges":data["ranges"],"questionId":"old","actor":"old"});
    for case in data["edits"].as_array().unwrap() {
        let edited = edit_body(&b, case["text"].as_str().unwrap());
        assert_eq!(edited["pasteRanges"], case["kept"]);
        assert!(edited.get("questionId").is_none());
    }
}

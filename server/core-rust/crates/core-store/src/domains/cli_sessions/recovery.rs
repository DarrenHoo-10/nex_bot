//! Receipt recovery never dispatches an operation. A queue claim and its
//! operation are committed together; older imports can lack either side.
use super::*;

pub(super) fn strict(row: &Value, body: &Value) -> bool {
    let worker = body["actor"]
        .as_str()
        .and_then(|a| a.strip_prefix("team:"))
        .and_then(|a| a.strip_suffix(":worker"))
        .is_some_and(|run| !run.is_empty() && !run.contains(':'));
    row["request_id"]
        .as_str()
        .is_some_and(|s| s.starts_with("team-steer:"))
        && (body["noQueueFallback"] == true || worker)
}
pub(super) fn human(actor: &str) -> bool {
    !matches!(
        actor,
        "" | "team" | "supervisor" | "system" | "bot-links" | "core" | "group" | "bot"
    ) && !["team:", "bot:", "secret:", "agent:", "group:"]
        .iter()
        .any(|prefix| actor.starts_with(prefix))
}
pub(super) fn human_op(actor: &str, args_json: Option<&str>) -> bool {
    if !human(actor) {
        return false;
    }
    if actor == "workbench"
        && args_json
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .and_then(|v| v.as_object().cloned())
            .is_some_and(|o| o.contains_key("handoffContext"))
    {
        return false;
    }
    true
}
fn hidden_command(body: &Value) -> bool {
    matches!(
        body["text"]
            .as_str()
            .and_then(|s| s.split_whitespace().next()),
        Some("/model" | "/effort")
    )
}
fn settled(row: &Value, b: &Value, success: bool, result: &Value) -> &'static str {
    if !success {
        return if b["regenerate"] == true || strict(row, b) || b["noQueueFallback"] == true {
            "withdrawn"
        } else {
            "failed"
        };
    }
    // A successful device receipt is sufficient for engines which do not
    // project clientMessageId into their transcript. Preserve explicit holds.
    if row["seq"] != 0
        && !hidden_command(b)
        && (result["nativeQueued"] == true
            || result["held"] == true
            || result["delivery"] == "unconfirmed")
    {
        "sent"
    } else {
        "confirmed"
    }
}

impl<M> PgTx<M> {
    pub async fn cli_op_status(&mut self, id: &str) -> Result<Option<String>> {
        sqlx::query_scalar(
            "SELECT status FROM app.cli_agent_ops WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)
    }
    /// Internal receipt for D23. Never expose the dispatch body on HTTP.
    pub async fn cli_team_receipt(
        &mut self,
        key: &str,
        request: &str,
        actor: &str,
        c: &WorkspaceCipher,
    ) -> Result<Value> {
        let row:Value=sqlx::query_scalar("SELECT to_jsonb(q)||jsonb_build_object('sentAt',o.created_at,'actor',o.created_by,'turnEndedAt',a.turn_ended_at,'turnDeviceEndedAt',a.turn_device_ended_at,
        'idle',s.state='idle' AND w.archived=0 AND w.deleted_at IS NULL AND w.session_key=q.session_key AND w.pending_handoff_json IS NULL
          AND NOT EXISTS(SELECT FROM app.cli_agent_requests r WHERE r.wid=q.wid AND r.session_key=q.session_key AND r.status='pending' AND r.expires_at>$3))
        FROM app.cli_agent_outbox q JOIN app.cli_agent_workbench w ON w.wid=q.wid AND w.id=q.workbench_id
        JOIN app.cli_agent_sessions s ON q.wid=s.wid AND q.session_key=s.key
        LEFT JOIN app.cli_agent_ops o ON o.wid=q.wid AND o.id=q.op_id AND o.session_key=q.session_key
        LEFT JOIN app.cli_session_attention a ON a.wid=q.wid AND a.session_key=q.session_key
        WHERE q.wid=app.current_wid() AND q.session_key=$1 AND q.request_id=$2
        AND (q.status<>'withdrawn' OR q.error_code IS DISTINCT FROM 'not_sent')")
        .bind(key).bind(request).bind(now_ms()).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        let b: Value = c.decrypt_json(field(&row, "body")?)?;
        if !actor.starts_with("team:")
            || b["actor"] != actor
            || (row["actor"].is_string() && row["actor"] != actor)
        {
            return Err(CoreError::Conflict);
        }
        let mut v = json!({"key":key,"requestId":request,"outboxId":row["id"],"actor":actor,"status":row["status"],"version":row["version"],"uncertain":row["status"]=="uncertain"});
        if row["delivery"] == "steer"
            && strict(&row, &b)
            && v["uncertain"] == true
            && row["idle"] == true
            && row["sentAt"].is_number()
        {
            v["proof"] = json!({"outboxText":b["text"],"turnEndedAt":row["turnEndedAt"],"turnDeviceEndedAt":row["turnDeviceEndedAt"],"sentAt":row["sentAt"]});
        }
        Ok(v)
    }
}

impl PgWrite {
    /// Settle the D23 mail in this same transaction.
    pub async fn cli_settle_steer(&mut self, input: &Value, c: &WorkspaceCipher) -> Result<bool> {
        let key = field(input, "sessionKey")?;
        let id = field(input, "outboxId")?;
        let req = field(input, "requestId")?;
        let version = counter(&input["expectedVersion"])?;
        let code = match field(input, "outcome")? {
            "confirmed" => None,
            "undelivered" => Some("turn_changed"),
            "unverified" => Some("unknown"),
            _ => return Err(CoreError::Invalid),
        };
        let Some(row)=sqlx::query_scalar::<_,Value>("SELECT to_jsonb(q) FROM app.cli_agent_outbox q WHERE wid=app.current_wid() AND id=$1 AND session_key=$2 AND request_id=$3 AND delivery='steer' AND version=$4 AND status='uncertain' FOR UPDATE")
        .bind(id).bind(key).bind(req).bind(version).fetch_optional(self.connection()).await.map_err(db_error)? else{return Ok(false)};
        if !strict(&row, &c.decrypt_json(field(&row, "body")?)?) {
            return Ok(false);
        }
        sqlx::query("UPDATE app.cli_agent_outbox SET status=$2,error_code=$3,version=version+1,updated_at=$4 WHERE wid=app.current_wid() AND id=$1")
        .bind(id).bind(if code.is_some(){"withdrawn"}else{"confirmed"}).bind(code).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        self.cli_clear_pause(field(&row, "workbench_id")?, code == Some("unknown"))
            .await?;
        Ok(true)
    }
    pub(super) async fn cli_pause_issue(&mut self, wb: &str, reason: &str) -> Result<()> {
        sqlx::query("UPDATE app.cli_agent_queue_state SET paused=1,pause_reason=$2,updated_at=$3 WHERE wid=app.current_wid() AND workbench_id=$1 AND coalesce(pause_reason,'') NOT IN ('stopped','switching','uncertain_retained') AND pause_reason IS DISTINCT FROM $2
        AND ($2 <> 'uncertain' OR (paused=0 AND EXISTS(SELECT FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND workbench_id=$1 AND status='pending')))")
        .bind(wb).bind(reason).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub(super) async fn cli_mark_uncertain(&mut self, id: &str, code: Option<&str>) -> Result<()> {
        let board: Option<String> = sqlx::query_scalar(
            "UPDATE app.cli_agent_outbox SET status='uncertain',
            error_code=coalesce($2,'unknown'),version=version+1,updated_at=$3
            WHERE wid=app.current_wid() AND op_id=$1 AND status='claimed' RETURNING workbench_id",
        )
        .bind(id)
        .bind(code)
        .bind(now_ms())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let Some(wb) = board {
            self.cli_pause_issue(&wb, "uncertain").await?;
        }
        Ok(())
    }

    pub(super) async fn cli_settle_entry(
        &mut self,
        op_id: &str,
        state: &str,
        code: Option<&str>,
        result: &Value,
        late: bool,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        if state == "unknown" {
            return self.cli_mark_uncertain(op_id, code).await;
        }
        let Some(row)=sqlx::query_scalar::<_,Value>("SELECT to_jsonb(q) FROM app.cli_agent_outbox q WHERE wid=app.current_wid() AND op_id=$1 AND status IN ('claimed','uncertain') FOR UPDATE")
        .bind(op_id).fetch_optional(self.connection()).await.map_err(db_error)? else{return Ok(())};
        let wb = field(&row, "workbench_id")?;
        let late = late || row["status"] == "uncertain";
        let mut b: Value = c.decrypt_json(field(&row, "body")?)?;
        let interrupt = b["interruptWaiting"] == true;
        if interrupt
            && state == "succeeded"
            && !late
            && self
                .cli_after_interrupt(&row, &mut b, op_id, result, c)
                .await?
        {
            return Ok(());
        }
        let success = state == "succeeded" && !interrupt;
        let code = if interrupt && state == "succeeded" {
            Some("turn_changed")
        } else {
            code
        };
        if state == "failed"
            && !late
            && !strict(&row, &b)
            && b["noQueueFallback"] != true
            && b["regenerate"] != true
            && (matches!(
                code,
                Some("device_offline" | "busy" | "paused" | "turn_changed")
            ) || b["fromQueue"] == true && code != Some("read_only"))
        {
            self.cli_return_entry(&row, &b, c).await?;
            return Ok(());
        }
        if success && !late && !hidden_command(&b) {
            self.cli_wait_for_turn(field(&row, "session_key")?, op_id, result)
                .await?;
        }
        let status = settled(&row, &b, success, result);
        let mut ack = None;
        if status == "sent" {
            b["delivery"] = json!("unconfirmed");
            for k in ["nativeQueued", "held"] {
                if result[k] == true {
                    b[k] = json!(true)
                }
            }
            ack = Some(c.encrypt_json(&b)?);
        }
        sqlx::query("UPDATE app.cli_agent_outbox SET status=$2,error_code=$3,version=version+1,updated_at=$4,body=coalesce($5,body) WHERE wid=app.current_wid() AND id=$1")
        .bind(field(&row,"id")?).bind(status).bind(code).bind(now_ms()).bind(ack).execute(self.connection()).await.map_err(db_error)?;
        if success {
            self.cli_commit_first(&row, op_id, c).await?
        }
        if status == "failed" && row["seq"] != 0 && !late {
            self.cli_pause_issue(wb, "failed").await?;
        } else if late {
            if status == "sent" && !human(b["actor"].as_str().unwrap_or("user")) {
                // A bot receipt cannot release a queue on behalf of a human.
                let pending:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND workbench_id=$1 AND status='pending')")
                .bind(wb).fetch_one(self.connection()).await.map_err(db_error)?;
                if pending {
                    return Ok(());
                }
            }
            let retain = success && row["seq"] != 0 && result["delivery"] != "confirmed";
            self.cli_clear_pause(wb, retain).await?;
        }
        Ok(())
    }
    /// Scan by id so an untrusted client using a scheduler-shaped request id
    /// cannot wedge recovery or cause a user entry to be retired.
    pub async fn cli_boot_page(
        &mut self,
        after: &str,
        c: &WorkspaceCipher,
    ) -> Result<Option<String>> {
        let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(q)||jsonb_build_object('handoff',w.pending_handoff_json IS NOT NULL)
        FROM app.cli_agent_outbox q JOIN app.cli_agent_workbench w ON w.wid=q.wid AND w.id=q.workbench_id
        WHERE q.wid=app.current_wid() AND q.id>$1 AND ((q.status='claimed' AND q.op_id IS NULL AND
        (q.seq=0 OR q.revises_message_id IS NOT NULL OR q.delivery='steer' OR q.request_id LIKE 'team-steer:%' OR w.pending_handoff_json IS NOT NULL))
        OR (q.status='pending' AND (q.request_id LIKE 'team-steer:%' OR q.request_id LIKE 'nex-open:%')))
        ORDER BY q.id LIMIT 50 FOR UPDATE OF q").bind(after).fetch_all(self.connection()).await.map_err(db_error)?;
        for row in &rows {
            let b: Value = c.decrypt_json(field(row, "body")?)?;
            let status = if strict(row, &b) {
                if row["op_id"].is_null() {
                    "withdrawn"
                } else {
                    "uncertain"
                }
            } else if row["status"] == "claimed" {
                if row["seq"] == 0
                    || row["revises_message_id"].is_string()
                    || row["delivery"] == "steer"
                {
                    "uncertain"
                } else {
                    "pending"
                }
            } else if b["actor"] == "team:open"
                && field(row, "request_id")?.starts_with("nex-open:")
            {
                "withdrawn"
            } else {
                continue;
            };
            sqlx::query("UPDATE app.cli_agent_outbox SET status=$2,version=version+1,updated_at=$3 WHERE wid=app.current_wid() AND id=$1")
            .bind(field(row,"id")?).bind(status).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
            if status == "uncertain" {
                self.cli_pause_issue(field(row, "workbench_id")?, "uncertain")
                    .await?;
            }
        }
        Ok(if rows.len() == 50 {
            Some(field(&rows[49], "id")?.to_owned())
        } else {
            None
        })
    }
    pub async fn cli_recover(&mut self, restart: bool, c: &WorkspaceCipher) -> Result<bool> {
        let more_bridges = self.cli_recover_bridge(c).await?;
        let now = now_ms();
        if restart {
            // Older roots copied the temporary Codex name before the first prompt arrived.
            // A rename bumps version, even when the user deliberately chose the same text.
            sqlx::query(
                "UPDATE app.cli_agent_workbench w SET title='',version=w.version+1,updated_at=$1
                 FROM app.cli_agent_sessions s
                 WHERE w.wid=app.current_wid() AND s.wid=w.wid AND s.key=w.session_key
                   AND w.kind='main' AND w.parent_id IS NULL AND w.deleted_at IS NULL
                   AND w.version=1 AND w.updated_at=w.created_at
                   AND w.engine='codex' AND s.engine='codex'
                   AND w.title='NexAgent 新会话 · ' || right(s.native_id,8)",
            )
            .bind(now)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            sqlx::query("UPDATE app.cli_agent_queue_state q SET paused=0,pause_reason=NULL,updated_at=$1
            WHERE q.wid=app.current_wid() AND paused=1 AND (pause_reason='switching' OR (pause_reason IN ('uncertain','uncertain_retained','stopped','failed')
            AND NOT EXISTS(SELECT FROM app.cli_agent_outbox o WHERE o.wid=q.wid AND o.workbench_id=q.workbench_id AND (status IN ('pending','claimed') OR (status='failed' AND seq<>0 AND q.pause_reason='failed')))))")
            .bind(now).execute(self.connection()).await.map_err(db_error)?;
        }
        let expired:Vec<Option<String>>=sqlx::query_scalar("WITH expired AS (SELECT o.id FROM app.cli_agent_ops o LEFT JOIN app.cli_op_receipts r ON r.wid=o.wid AND r.op_id=o.id
        WHERE o.wid=app.current_wid() AND ((o.status='sent' AND ($1 OR coalesce(r.deadline,o.created_at+300000)<=$2))
        OR ($1 AND o.status='failed' AND o.error_code='unknown'))
        ORDER BY o.created_at,o.id LIMIT 100 FOR UPDATE OF o SKIP LOCKED)
        UPDATE app.cli_agent_ops SET status='unknown',finished_at=$2 WHERE wid=app.current_wid() AND id IN(SELECT id FROM expired) RETURNING session_key")
        .bind(restart).bind(now).fetch_all(self.connection()).await.map_err(db_error)?;
        let n = expired.len();
        for key in expired.into_iter().flatten() {
            self.cli_unstop_empty(Some(&key)).await?;
        }
        let lost:Vec<(String,Option<String>,Option<String>)>=sqlx::query_as("SELECT q.op_id,o.status,o.error_code FROM app.cli_agent_outbox q LEFT JOIN app.cli_agent_ops o ON o.wid=q.wid AND o.id=q.op_id
        WHERE q.wid=app.current_wid() AND q.op_id IS NOT NULL AND
        ((q.status='claimed' AND (o.status IS DISTINCT FROM 'sent')) OR
        (q.status='uncertain' AND (o.status='succeeded' OR (o.status='failed' AND o.error_code IS NOT NULL AND o.error_code<>'unknown'))))
        ORDER BY q.created_at,q.id LIMIT 50")
        .fetch_all(self.connection()).await.map_err(db_error)?;
        for (id, status, code) in &lost {
            let mut state = status.as_deref().unwrap_or("unknown");
            if state == "failed" && matches!(code.as_deref(), None | Some("unknown")) {
                state = "unknown"
            }
            self.cli_settle_entry(id, state, code.as_deref(), &Value::Null, true, c)
                .await?;
            if let Some(key) = self.cli_queue_key(id).await? {
                self.cli_unstop_empty(Some(&key)).await?;
            }
        }
        self.cli_reap_settled_changes().await?;
        Ok(more_bridges || n == 100 || lost.len() == 50)
    }
}

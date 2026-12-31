//! The target segment remains provisional until its first input is
//! acknowledged. Every transition is bound to an operation and a generation.
use super::*;
use core_domain::domains::cli_environment::{parse_key, sessions::launch};

pub(super) fn pending(board: &Value, c: &WorkspaceCipher) -> Result<Value> {
    let mut p: Value = c.decrypt_json(field(board, "pending_handoff_json")?)?;
    if !p.is_object() {
        return Err(CoreError::Conflict);
    }
    if !p["handoffGen"].is_string() {
        p["handoffGen"] = json!(Uuid::new_v4())
    }
    Ok(p)
}

/// A saved launch may contain an old grant or an automatic terminal default.
/// Only a new choice staged for the next launch can override damaged history.
pub(super) fn recover_permission(
    p: &mut Value,
    history: &CliSessionPermission,
    key: &str,
) -> Result<()> {
    if p["permissionSelected"] == true && p["permissions"].is_string() {
        return Ok(());
    }
    let _ = history.inherited()?;
    if let CliSessionPermission::Recovered(mode) = history {
        let (_, engine, _) = parse_key(key)?;
        launch(engine, &json!({"permissions":mode}))?;
        p["permissions"] = json!(mode);
    }
    Ok(())
}

impl PgWrite {
    async fn cli_bind_segment(
        &mut self,
        id: &str,
        key: &str,
        account: Option<&str>,
        name: &str,
        mode: &str,
    ) -> Result<()> {
        let n=sqlx::query("INSERT INTO app.cli_agent_workbench_segments AS seg(wid,workbench_id,seq,session_key,account_id,account_name,transition,created_at)
        SELECT app.current_wid(),$1,coalesce(max(seq),0)+1,$2,$3,$4,$5,$6 FROM app.cli_agent_workbench_segments WHERE wid=app.current_wid() AND workbench_id=$1
        ON CONFLICT(wid,session_key) DO UPDATE SET session_key=excluded.session_key WHERE seg.workbench_id=excluded.workbench_id")
        .bind(id).bind(key).bind(account).bind(name).bind(mode).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() == 0 {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    pub(super) async fn cli_point_board(
        &mut self,
        id: &str,
        key: &str,
        account: Option<&str>,
        payload: Option<String>,
    ) -> Result<()> {
        let now = now_ms();
        sqlx::query("UPDATE app.cli_agent_workbench SET session_key=$2,active_account_id=$3,pending_handoff_json=$4,version=version+1,updated_at=$5 WHERE wid=app.current_wid() AND id=$1")
        .bind(id).bind(key).bind(account).bind(payload).bind(now).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("UPDATE app.cli_agent_queue_state SET session_key=$2,updated_at=$3 WHERE wid=app.current_wid() AND workbench_id=$1")
        .bind(id).bind(key).bind(now).execute(self.connection()).await.map_err(db_error)?;
        // A confirmed agent message may not migrate to another native
        // session or become the first input that launches a handoff.
        sqlx::query("UPDATE app.cli_agent_outbox SET status='withdrawn',version=version+1,updated_at=$2
            WHERE wid=app.current_wid() AND workbench_id=$1 AND status='pending' AND starts_with(id,$3)")
            .bind(id).bind(now).bind(messages::ID_PREFIX).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("UPDATE app.cli_agent_outbox SET session_key=$2 WHERE wid=app.current_wid() AND workbench_id=$1 AND status='pending'")
        .bind(id).bind(key).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    /// D24 validates the account and mode and stops the previous writer first.
    pub async fn cli_switch(&mut self, input: &Value, c: &WorkspaceCipher) -> Result<Value> {
        let id = field(input, "id")?;
        let board = self.cli_lock_board(id).await?;
        if board["version"] != input["expectedVersion"] || board["session_key"] != input["key"] {
            return Err(CoreError::Conflict);
        }
        if self.cli_changing(id).await? {
            return Err(device_busy());
        }
        let target = field(input, "accountId")?;
        let mode = field(input, "mode")?;
        let name = input["accountName"].as_str().unwrap_or_default();
        if !matches!(mode, "native" | "handoff" | "bind" | "cancel") || target.is_empty() {
            return Err(CoreError::Invalid);
        }
        let mut key = field(&board, "session_key")?;
        let mut source = board["active_account_id"]
            .as_str()
            .or(input["sourceAccountId"].as_str());
        let old;
        if board["pending_handoff_json"].is_string() {
            old = pending(&board, c)?;
            if old["resumeOpId"].is_string() {
                return Err(device_busy());
            }
            if old["firstSendOpId"].is_string() && sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND workbench_id=$1 AND op_id=$2 AND status IN ('sent','confirmed','claimed','uncertain'))")
            .bind(id).bind(old["firstSendOpId"].as_str()).fetch_one(self.connection()).await.map_err(db_error)?{return Err(device_busy())}
            source = old["sourceAccountId"].as_str();
            if let Some(provisional) = old["startedKey"].as_str() {
                if input["stoppedKey"] != provisional || input.get("expectedStartOpId").is_some() {
                    return Err(CoreError::Conflict);
                }
                key = field(&old, "sourceSessionKey")?;
                sqlx::query("DELETE FROM app.cli_agent_workbench_segments WHERE wid=app.current_wid() AND workbench_id=$1 AND session_key=$2 AND transition='handoff'")
                .bind(id).bind(provisional).execute(self.connection()).await.map_err(db_error)?;
            } else if let Some(op) = old["startOpId"].as_str() {
                if input["expectedStartOpId"] != op {
                    return Err(device_busy());
                }
                self.notify_on_commit(crate::postgres::topics::CLI_QUEUE);
                let n=sqlx::query("INSERT INTO app.cli_agent_abandoned_starts(wid,op_id,workbench_id,device_id,created_at)
                SELECT wid,id,$2,device_id,$3 FROM app.cli_agent_ops WHERE wid=app.current_wid() AND id=$1 AND op='start' AND status='unknown' AND finished_at IS NOT NULL FOR UPDATE")
                .bind(op).bind(id).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
                if n.rows_affected() != 1 {
                    return Err(CoreError::Conflict);
                }
                let n=sqlx::query("UPDATE app.cli_agent_outbox SET status='failed',error_code='unknown',version=version+1,updated_at=$2
                WHERE wid=app.current_wid() AND workbench_id=$1 AND seq<>0 AND (status='pending' OR (op_id IS NULL AND ((status='claimed' AND delivery IN ('send','queue')) OR (status='uncertain' AND id IN ($3,$4)))))")
                .bind(id).bind(now_ms()).bind(old["firstEntryId"].as_str()).bind(old["waitingEntryId"].as_str()).execute(self.connection()).await.map_err(db_error)?;
                if n.rows_affected() > 0 {
                    self.cli_pause_issue(id, "failed").await?
                }
            } else if input.get("expectedStartOpId").is_some() {
                return Err(CoreError::Conflict);
            }
        } else if input.get("expectedStartOpId").is_some() {
            return Err(CoreError::Conflict);
        }
        if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND workbench_id=$1 AND status='claimed')")
        .bind(id).fetch_one(self.connection()).await.map_err(db_error)?{return Err(device_busy())}
        sqlx::query("DELETE FROM app.cli_agent_workbench_events WHERE wid=app.current_wid() AND workbench_id=$1 AND pending=1")
        .bind(id).execute(self.connection()).await.map_err(db_error)?;
        let mut payload = None;
        if mode == "handoff" {
            self.cli_bind_segment(
                id,
                key,
                source,
                input["sourceAccountName"].as_str().unwrap_or_default(),
                "initial",
            )
            .await?;
            let mut p = json!({"handoffGen":Uuid::new_v4(),"sourceSessionKey":key,"sourceAccountId":source,"targetAccountId":target,"targetAccountName":name,"cwd":board["cwd"],"engine":board["engine"],"handoffContext":input["handoffContext"].as_str().unwrap_or_default()});
            for k in ["model", "effort", "permissions"] {
                if let Some(v) = input.get(k) {
                    p[k] = v.clone()
                }
            }
            payload = Some(c.encrypt_json(&p)?)
        }
        if matches!(mode, "native" | "handoff") {
            sqlx::query("INSERT INTO app.cli_agent_workbench_events(wid,id,workbench_id,after_session_key,after_turn_id,account_id,account_name,transition,pending,created_at)
            VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9)")
            .bind(Uuid::new_v4().to_string()).bind(id).bind(key).bind(input["afterTurnId"].as_str()).bind(target).bind(name).bind(mode).bind(i64::from(mode=="handoff")).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        }
        self.cli_point_board(id, key, Some(target), payload).await?;
        self.cli_view(id).await
    }
    pub(super) async fn cli_save_pending(
        &mut self,
        id: &str,
        p: &Value,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        sqlx::query("UPDATE app.cli_agent_workbench SET pending_handoff_json=$2,updated_at=$3,version=version+1 WHERE wid=app.current_wid() AND id=$1 AND deleted_at IS NULL")
        .bind(id).bind(c.encrypt_json(p)?).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub(super) async fn cli_launch_handoff(
        &mut self,
        board: &Value,
        socket: Uuid,
        c: &WorkspaceCipher,
        entry: Option<&str>,
    ) -> Result<Option<Dispatch>> {
        let id = field(board, "id")?;
        let mut p = pending(board, c)?;
        let resumed = p["startedKey"].is_string();
        if p["resumeOpId"].is_string() || (!resumed && p["startOpId"].is_string()) {
            return Ok(None);
        }
        let kind = if resumed { "continue" } else { "start" };
        let d = field(board, "device_id")?;
        let mut args =
            json!({"engine":board["engine"],"cwd":p["cwd"],"accountId":p["targetAccountId"]});
        if resumed {
            let current = field(&p, "startedKey")?;
            let state: Option<String> = sqlx::query_scalar(
                "SELECT state FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1",
            )
            .bind(current)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
            if state.is_none() || (state.as_deref() != Some("stopped") && p["launchDirty"] != true)
            {
                return Ok(None);
            }
            let (_, r) = session_key(current).ok_or(CoreError::Invalid)?;
            args = json!({"ref":r,"accountId":p["targetAccountId"]});
        }
        // Only probe on an actual launch, never while polling an in-flight
        // operation or delivering to an already running session.
        let selected = p
            .as_object_mut()
            .ok_or(CoreError::Conflict)?
            .remove("permissionSelected");
        if selected != Some(json!(true)) || !p["permissions"].is_string() {
            let key = field(board, "session_key")?;
            let history = self.cli_session_permission(key).await?;
            if let Err(error) = recover_permission(&mut p, &history, key) {
                if entry.is_none() {
                    return Err(error);
                }
                // Leave the first message pending, without reserving an op.
                // The queue pump must not retry this every second.
                self.cli_pause_issue(id, "failed").await?;
                return Ok(None);
            }
        }
        for k in ["model", "permissions", "effort"] {
            if let Some(v) = p.get(k) {
                args[k] = v.clone()
            }
        }
        let source = format!(
            "handoff:{id}:{}:{}",
            field(&p, "handoffGen")?,
            counter(&board["version"])?
        );
        let req = Operation {
            source: &source,
            actor: "workbench",
            device: d,
            op: kind,
            args: &args,
            socket,
            timeout: 30000,
            via: None,
        };
        let Reservation::New(op) = self.cli_reserve(&req, c).await? else {
            return Err(CoreError::Conflict);
        };
        p[if resumed { "resumeOpId" } else { "startOpId" }] = json!(op);
        p["waitingEntryId"] = json!(entry);
        p["startedLaunchVersion"] = json!(p["launchVersion"].as_i64().unwrap_or_default());
        self.cli_save_pending(id, &p, c).await?;
        Ok(Some(Dispatch {
            device: d.to_owned(),
            op: kind.to_owned(),
            id: op,
            args,
            timeout: 30000,
        }))
    }

    pub(super) async fn cli_reconcile_launch(
        &mut self,
        op: &str,
        state: &str,
        key: Option<&str>,
        code: Option<&str>,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        if state == "unknown" {
            return Ok(());
        }
        let abandoned=sqlx::query("UPDATE app.cli_agent_abandoned_starts SET session_key=coalesce(session_key,$2),stopped=CASE WHEN $3 THEN 1 ELSE stopped END WHERE wid=app.current_wid() AND op_id=$1")
        .bind(op).bind(key).bind(state=="failed").execute(self.connection()).await.map_err(db_error)?;
        if abandoned.rows_affected() > 0 {
            return Ok(());
        }
        let pending_rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(w) FROM app.cli_agent_workbench w WHERE wid=app.current_wid() AND deleted_at IS NULL AND pending_handoff_json IS NOT NULL AND device_id=(SELECT device_id FROM app.cli_agent_ops WHERE wid=w.wid AND id=$1) ORDER BY id FOR UPDATE")
        .bind(op).fetch_all(self.connection()).await.map_err(db_error)?;
        for board in pending_rows {
            let mut p = pending(&board, c)?;
            let resumed = p["resumeOpId"] == op;
            if !resumed && (p["startOpId"] != op || p["startedKey"].is_string()) {
                continue;
            }
            let id = field(&board, "id")?;
            let waiting = p["waitingEntryId"].clone();
            p.as_object_mut()
                .ok_or(CoreError::Conflict)?
                .remove("waitingEntryId");
            if state == "failed" {
                p.as_object_mut()
                    .ok_or(CoreError::Conflict)?
                    .remove(if resumed { "resumeOpId" } else { "startOpId" });
                self.cli_save_pending(id, &p, c).await?;
                if matches!(
                    code,
                    Some("not_sent" | "busy" | "device_offline" | "paused" | "turn_changed")
                ) {
                    continue;
                }
                let n=sqlx::query("UPDATE app.cli_agent_outbox SET status='failed',error_code=$4,version=version+1,updated_at=$5 WHERE wid=app.current_wid() AND workbench_id=$1 AND id IN ($2,$3) AND status IN ('pending','claimed','uncertain') AND op_id IS NULL")
                .bind(id).bind(waiting.as_str()).bind(p["firstEntryId"].as_str()).bind(code).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
                if n.rows_affected() > 0 {
                    self.cli_pause_issue(id, "failed").await?
                }
                continue;
            }
            let new = key.ok_or(CoreError::Conflict)?;
            if resumed {
                let old = field(&board, "session_key")?;
                if new != old {
                    if session_key(new).map(|(d, r)| (d, r.split(':').next()))
                        != session_key(old).map(|(d, r)| (d, r.split(':').next()))
                        || self.cli_resolve_board(new).await?.is_some()
                    {
                        return Err(CoreError::Conflict);
                    }
                    sqlx::query("UPDATE app.cli_agent_workbench_segments SET session_key=$3 WHERE wid=app.current_wid() AND workbench_id=$1 AND session_key=$2 AND transition='handoff'").bind(id).bind(old).bind(new).execute(self.connection()).await.map_err(db_error)?;
                }
                p["startedKey"] = json!(new);
                p["launchDirty"] = json!(
                    p["startedLaunchVersion"].as_i64().unwrap_or_default()
                        != p["launchVersion"].as_i64().unwrap_or_default()
                );
                p.as_object_mut()
                    .ok_or(CoreError::Conflict)?
                    .remove("resumeOpId");
                self.cli_point_board(
                    id,
                    new,
                    p["targetAccountId"].as_str(),
                    Some(c.encrypt_json(&p)?),
                )
                .await?;
                continue;
            }
            let previous = field(&board, "session_key")?;
            if session_key(new).map(|(d, r)| (d, r.split(':').next()))
                != session_key(previous).map(|(d, r)| (d, r.split(':').next()))
                || new == previous
            {
                return Err(CoreError::Conflict);
            }
            if let Some(other) = self.cli_resolve_board(new).await?
                && other["id"] != id
            {
                return Err(CoreError::Conflict);
            }
            self.cli_bind_segment(id, previous, p["sourceAccountId"].as_str(), "", "initial")
                .await?;
            self.cli_bind_segment(
                id,
                new,
                p["targetAccountId"].as_str(),
                p["targetAccountName"].as_str().unwrap_or_default(),
                "handoff",
            )
            .await?;
            p["startedKey"] = json!(new);
            p["startedAt"] = json!(now_ms());
            if p["startedLaunchVersion"].as_i64().unwrap_or_default()
                != p["launchVersion"].as_i64().unwrap_or_default()
            {
                p["launchDirty"] = json!(true)
            }
            self.cli_point_board(
                id,
                new,
                p["targetAccountId"].as_str(),
                Some(c.encrypt_json(&p)?),
            )
            .await?;
            sqlx::query("UPDATE app.cli_agent_outbox SET status='pending',session_key=$3,version=version+1,updated_at=$4 WHERE wid=app.current_wid() AND workbench_id=$1 AND id=$2 AND status='uncertain' AND op_id IS NULL")
            .bind(id).bind(waiting.as_str()).bind(new).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
            self.cli_clear_pause(id, false).await?;
        }
        Ok(())
    }
    pub(super) async fn cli_commit_first(
        &mut self,
        row: &Value,
        op: &str,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let id = field(row, "workbench_id")?;
        let Some(raw)=sqlx::query_scalar::<_,String>("SELECT pending_handoff_json FROM app.cli_agent_workbench WHERE wid=app.current_wid() AND id=$1 AND deleted_at IS NULL AND pending_handoff_json IS NOT NULL FOR UPDATE")
        .bind(id).fetch_optional(self.connection()).await.map_err(db_error)? else{return Ok(())};
        let p: Value = c.decrypt_json(&raw)?;
        if p["firstEntryId"] != row["id"]
            || p["startedKey"] != row["session_key"]
            || (p["firstSendOpId"] != op
                && (p["handoffGen"].is_string() || p["firstSendOpId"].is_string()))
        {
            return Ok(());
        }
        sqlx::query("UPDATE app.cli_agent_workbench_events SET pending=0 WHERE wid=app.current_wid() AND workbench_id=$1 AND pending=1")
        .bind(id).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("UPDATE app.cli_agent_workbench SET pending_handoff_json=NULL,updated_at=$2,version=version+1 WHERE wid=app.current_wid() AND id=$1")
        .bind(id).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub(super) async fn cli_record_first(
        &mut self,
        board: &Value,
        entry: &str,
        op: &str,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let mut p = pending(board, c)?;
        p["firstEntryId"] = json!(entry);
        p["firstSendOpId"] = json!(op);
        self.cli_save_pending(field(board, "id")?, &p, c).await
    }
    pub(super) async fn cli_pending_send(
        &mut self,
        board: &Value,
        b: &mut Value,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let p = pending(board, c)?;
        if p["startedKey"] != board["session_key"] || p["launchDirty"] == true {
            return Err(device_busy());
        }
        if let Some(context) = p["handoffContext"].as_str().filter(|s| !s.is_empty()) {
            let msg = field(b, "text")?;
            let sep = "\n\n---\n\n";
            let len = (32768usize).saturating_sub(msg.len() + sep.len() + 256);
            let end = context.floor_char_boundary(len.min(context.len()));
            if end > 0 {
                let prefix = format!("{}{sep}", &context[..end]);
                let size = prefix.encode_utf16().count();
                b["text"] = json!(format!("{prefix}{msg}"));
                if let Some(ranges) = b.get_mut("pasteRanges").and_then(Value::as_array_mut) {
                    for r in ranges {
                        r["start"] = json!(counter(&r["start"])? + size as i64)
                    }
                }
            }
        }
        b.as_object_mut()
            .ok_or(CoreError::Invalid)?
            .remove("recoverTerminal");
        Ok(())
    }
}
impl PgWrite {
    pub async fn cli_continue_board(
        &mut self,
        id: &str,
        version: i64,
        old: &str,
        key: &str,
        account: Option<&str>,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let board = self.cli_lock_board(id).await?;
        if board["version"] != version || board["session_key"] != old {
            return Err(CoreError::Conflict);
        }
        if key == old {
            return Ok(());
        }
        if session_key(key).map(|(d, r)| (d, r.split(':').next()))
            != session_key(old).map(|(d, r)| (d, r.split(':').next()))
            || session_key(key).is_none()
        {
            return Err(CoreError::Conflict);
        }
        if let Some(other) = self.cli_resolve_board(key).await?
            && other["id"] != id
        {
            return Err(CoreError::Conflict);
        }
        let current = account.or(board["active_account_id"].as_str());
        let mut payload = None;
        if board["pending_handoff_json"].is_string() {
            let mut p = pending(&board, c)?;
            if p["startedKey"] != old || p["firstSendOpId"].is_string() {
                return Err(device_busy());
            }
            p["startedKey"] = json!(key);
            p["launchDirty"] = json!(false);
            payload = Some(c.encrypt_json(&p)?);
            sqlx::query("UPDATE app.cli_agent_workbench_segments SET session_key=$3 WHERE wid=app.current_wid() AND workbench_id=$1 AND session_key=$2 AND transition='handoff'")
            .bind(id).bind(old).bind(key).execute(self.connection()).await.map_err(db_error)?;
        } else {
            self.cli_bind_segment(id, old, board["active_account_id"].as_str(), "", "initial")
                .await?;
            self.cli_bind_segment(id, key, current, "", "native")
                .await?;
        }
        self.cli_point_board(id, key, current, payload).await
    }
    pub async fn cli_restore_launches(
        &mut self,
        after: &str,
        c: &WorkspaceCipher,
    ) -> Result<Option<String>> {
        let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(w) FROM app.cli_agent_workbench w WHERE wid=app.current_wid() AND deleted_at IS NULL AND pending_handoff_json IS NOT NULL AND id>$1 ORDER BY id LIMIT 25 FOR UPDATE")
        .bind(after).fetch_all(self.connection()).await.map_err(db_error)?;
        for board in &rows {
            let p = pending(board, c)?;
            if let Some(op) = p["startOpId"]
                .as_str()
                .filter(|_| p["startedKey"].is_null())
            {
                let row:Option<(String,Option<String>,Option<String>)>=sqlx::query_as("SELECT status,session_key,error_code FROM app.cli_agent_ops WHERE wid=app.current_wid() AND id=$1 AND op='start' AND status IN ('succeeded','failed')")
                .bind(op).fetch_optional(self.connection()).await.map_err(db_error)?;
                if let Some((state, key, code)) = row
                    && (state == "succeeded" || code.as_deref().is_some_and(|v| v != "unknown"))
                {
                    self.cli_reconcile_launch(op, &state, key.as_deref(), code.as_deref(), c)
                        .await?;
                }
            }
        }
        Ok(if rows.len() == 25 {
            Some(field(&rows[24], "id")?.to_owned())
        } else {
            None
        })
    }
    pub async fn cli_abandoned(&mut self, devices: &[String]) -> Result<Vec<(String, String)>> {
        sqlx::query("UPDATE app.cli_agent_abandoned_starts a SET session_key=o.session_key FROM app.cli_agent_ops o WHERE a.wid=app.current_wid() AND a.wid=o.wid AND a.op_id=o.id AND a.session_key IS NULL AND o.status='succeeded' AND a.stopped=0 AND o.session_key IS NOT NULL")
        .execute(self.connection()).await.map_err(db_error)?;
        sqlx::query_as("SELECT a.op_id,a.session_key FROM app.cli_agent_abandoned_starts a WHERE a.wid=app.current_wid() AND stopped=0 AND device_id=ANY($1) AND session_key IS NOT NULL
        AND NOT EXISTS(SELECT FROM app.cli_agent_workbench w WHERE w.wid=a.wid AND w.session_key=a.session_key AND w.deleted_at IS NULL)
        ORDER BY a.created_at,a.op_id LIMIT 20")
        .bind(devices).fetch_all(self.connection()).await.map_err(db_error)
    }
    pub async fn cli_stopped_abandoned(&mut self, op: &str, key: &str) -> Result<()> {
        let stopped:i64=sqlx::query_scalar("SELECT stopped FROM app.cli_agent_abandoned_starts WHERE wid=app.current_wid() AND op_id=$1 AND session_key=$2 FOR UPDATE")
            .bind(op).bind(key).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Conflict)?;
        if stopped == 0 {
            sqlx::query("UPDATE app.cli_agent_abandoned_starts SET stopped=1 WHERE wid=app.current_wid() AND op_id=$1 AND session_key=$2 AND stopped=0")
        .bind(op).bind(key).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
    pub(super) async fn cli_withdraw_pending(
        &mut self,
        id: &str,
        wb: &str,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let board = self.cli_lock_board(wb).await?;
        if !board["pending_handoff_json"].is_string() {
            return Ok(());
        }
        let mut p = pending(&board, c)?;
        if p["firstEntryId"] == id || p["waitingEntryId"] == id {
            for k in ["firstEntryId", "firstSendOpId", "waitingEntryId"] {
                p.as_object_mut().ok_or(CoreError::Conflict)?.remove(k);
            }
            self.cli_save_pending(wb, &p, c).await?;
        }
        Ok(())
    }
}
impl PgWrite {
    pub async fn cli_launch_options(
        &mut self,
        id: &str,
        args: &Value,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let board = self.cli_lock_board(id).await?;
        let mut p = pending(&board, c)?;
        if args["accountId"].is_string() && args["accountId"] != p["targetAccountId"] {
            return Err(CoreError::Conflict);
        }
        if p["firstSendOpId"].is_string() {
            return Err(device_busy());
        }
        let key = field(&board, "session_key")?;
        let mut changed = false;
        if let Some(mode) = args.get("permissions") {
            let (_, engine, _) = parse_key(key)?;
            launch(engine, args)?;
            if p["permissionSelected"] != true
                && (p["permissions"] != *mode
                    || matches!(
                        self.cli_session_permission(key).await?,
                        CliSessionPermission::Recovered(_) | CliSessionPermission::Unknown
                    ))
            {
                p["permissionSelected"] = json!(true);
                changed = true;
            }
        } else if p["permissionSelected"] != true {
            let previous = p["permissions"].clone();
            let history = self.cli_session_permission(key).await?;
            recover_permission(&mut p, &history, key)?;
            changed = p["permissions"] != previous;
        }
        for k in ["model", "effort", "permissions"] {
            if let Some(v) = args.get(k)
                && p[k] != *v
            {
                changed = true;
                p[k] = v.clone();
            }
        }
        if changed {
            p["launchVersion"] = json!(p["launchVersion"].as_i64().unwrap_or_default() + 1);
            p["launchDirty"] = json!(p["startedKey"].is_string());
            self.cli_save_pending(id, &p, c).await?;
        }
        Ok(())
    }
    pub async fn cli_terminal_launch(
        &mut self,
        id: &str,
        generation: &str,
        version: i64,
        socket: Uuid,
        c: &WorkspaceCipher,
    ) -> Result<Option<Dispatch>> {
        let board = self.cli_lock_board(id).await?;
        let p = pending(&board, c)?;
        if p["handoffGen"] != generation || board["version"] != version {
            return Err(CoreError::Conflict);
        }
        if self.cli_changing(id).await? {
            return Err(device_busy());
        }
        self.cli_launch_handoff(&board, socket, c, None).await
    }
}

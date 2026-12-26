use super::*;
impl PgWrite {
    pub async fn cli_event(
        &mut self,
        key: &str,
        v: &Value,
        cipher: &WorkspaceCipher,
        workspace: &str,
        owner: &str,
    ) -> Result<()> {
        let now = now_ms();
        match field(v, "type")? {
            "cli.request" => {
                let id = field(v, "id")?;
                session_key(key).ok_or(CoreError::Invalid)?;
                if id.is_empty()
                    || id.len() > 128
                    || !matches!(field(v, "kind")?, "permission" | "question")
                {
                    return Err(CoreError::Invalid);
                }
                let mut extra = json!({});
                for k in ["options", "questions", "detail", "always"] {
                    if let Some(x) = v.get(k) {
                        extra[k] = x.clone()
                    }
                }

                sqlx::query("INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,options_json,status,created_at,expires_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,'pending',$7,$8) ON CONFLICT DO NOTHING")
 .bind(id).bind(key).bind(field(v,"kind")?).bind(field(v,"tool")?).bind(cipher.encrypt_json(&json!({"summary":field(v,"summary")?}))?).bind(cipher.encrypt_json(&extra)?).bind(now).bind(counter(&v["expiresAt"])?).execute(self.connection()).await.map_err(db_error)?;
            }
            "cli.turns" => {
                let offset = now - counter(&v["deviceNow"])?;
                for t in list(v, "turns", 200)? {
                    let start = counter(&t["startedAt"])? + offset;
                    let end = if t["endedAt"].is_null() {
                        None
                    } else {
                        Some(counter(&t["endedAt"])? + offset)
                    };
                    let outcome = field(t, "outcome")?;
                    let range = (now - 8 * 86400000)..=(now + 300000);
                    if !range.contains(&start)
                        || end.is_some_and(|e| !range.contains(&e) || e < start)
                        || end.is_none() != (outcome == "open")
                    {
                        continue;
                    }
                    sqlx::query("INSERT INTO app.cli_agent_turns AS old(wid,session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at)
 VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7) ON CONFLICT(wid,session_key,turn_id) DO UPDATE SET started_at=$3,ended_at=$4,outcome=$5,digest_json=$6,updated_at=$7 WHERE old.outcome='open' OR excluded.outcome<>'open'")
 .bind(key).bind(field(t,"turnId")?).bind(start).bind(end).bind(outcome).bind(cipher.encrypt_json(t)?).bind(now).execute(self.connection()).await.map_err(db_error)?;
                }
            }
            "cli.turn" => {
                let reason = field(v, "reason")?;
                let error = v["error"].as_str().filter(|s| !s.is_empty()).map(|s| {
                    let mut len = 0;
                    s.chars()
                        .take_while(|c| {
                            len += c.len_utf16();
                            len <= 1000
                        })
                        .collect::<String>()
                });
                // Only positively attributed human turns are mobile-eligible.
                let human=sqlx::query_scalar::<_,bool>("SELECT status='succeeded' AND (created_by='user' OR coalesce(args_json::jsonb->>'human','')='true')
                    AND coalesce(args_json::jsonb->>'turn','')=$2 FROM app.cli_agent_ops
                    WHERE wid=app.current_wid() AND session_key=$1 AND op IN ('send','steer','start','continue')
                    ORDER BY created_at DESC,legacy_seq DESC LIMIT 1")
                    .bind(key).bind(counter(&v["turn"])?.to_string()).fetch_optional(self.connection()).await.map_err(db_error)?.unwrap_or(false);
                sqlx::query("INSERT INTO app.cli_session_attention AS old(wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_device_ended_at,turn_reason,turn_error,turn_by_bot)
 VALUES(app.current_wid(),$1,$2,$3,$4,$5,$5,$6,$7,$8,$9) ON CONFLICT(wid,session_key) DO UPDATE SET phase=$4,phase_since=$5,turn_ended_at=$5,turn_device_ended_at=$6,turn_reason=$7,turn_error=$8,turn_by_bot=$9 WHERE old.turn_device_ended_at IS NULL OR old.turn_device_ended_at<$6")
 .bind(key).bind(workspace).bind(owner).bind(if reason=="error"{"error"}else{"done"}).bind(now).bind(counter(&v["endedAt"])?).bind(reason).bind(error).bind(i64::from(!human)).execute(self.connection()).await.map_err(db_error)?;
            }
            _ => return Err(CoreError::Invalid),
        }
        Ok(())
    }
    pub async fn cli_expire(&mut self) -> Result<bool> {
        let rows=sqlx::query("UPDATE app.cli_agent_requests SET status='expired',decided_by='expired' WHERE wid=app.current_wid() AND id IN(SELECT id FROM app.cli_agent_requests WHERE wid=app.current_wid() AND status='pending' AND expires_at<=$1 ORDER BY expires_at,id LIMIT 100 FOR UPDATE SKIP LOCKED)")
 .bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        Ok(rows.rows_affected() == 100)
    }
    pub async fn cli_resolve(
        &mut self,
        id: &str,
        device: &str,
        by: &str,
    ) -> Result<Option<String>> {
        sqlx::query_scalar("UPDATE app.cli_agent_requests SET status='resolved',decided_by=$3 WHERE wid=app.current_wid() AND id=$1 AND split_part(session_key,':',1)=$2 AND status='pending' RETURNING session_key")
 .bind(id).bind(device).bind(by).fetch_optional(self.connection()).await.map_err(db_error)
    }
    pub async fn cli_answer(&mut self, b: &Value, cipher: &WorkspaceCipher) -> Result<String> {
        let id = field(b, "id")?;
        if !matches!(field(b, "decision")?, "allow" | "deny" | "discuss" | "skip") {
            return Err(CoreError::Invalid);
        }
        let (key,decision):(String,Option<String>)=sqlx::query_as("SELECT session_key,decision_json FROM app.cli_agent_requests WHERE wid=app.current_wid() AND id=$1 AND status='pending' AND expires_at>$2 FOR UPDATE").bind(id).bind(now_ms()).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        if let Some(saved) = decision {
            if cipher.decrypt_json::<Value>(&saved)? != *b {
                return Err(CoreError::Conflict);
            }
        } else {
            sqlx::query("UPDATE app.cli_agent_requests SET decision_json=$2 WHERE wid=app.current_wid() AND id=$1").bind(id).bind(cipher.encrypt_json(b)?).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(key)
    }
    pub async fn cli_mark(&mut self, action: &str, b: &Value) -> Result<Value> {
        let now = now_ms();
        match action {
            "seen" => {
                let all = b["all"] == true;
                if all == b["key"].is_string() {
                    return Err(CoreError::Invalid);
                }
                let source = match b.get("source") {
                    None => "explicit",
                    Some(s) => s.as_str().ok_or(CoreError::Invalid)?,
                };
                if !matches!(source, "desktop-auto" | "mobile" | "explicit")
                    || all && source != "explicit"
                {
                    return Err(CoreError::Invalid);
                }
                self.cli_mobile_seen(b["key"].as_str(), source == "desktop-auto")
                    .await?;
                sqlx::query("UPDATE app.cli_session_attention SET seen_at=greatest(seen_at,$3) WHERE wid=app.current_wid() AND ($1 OR session_key=$2)").bind(all).bind(b["key"].as_str()).bind(now).execute(self.connection()).await.map_err(db_error)?;
            }
            "hide" => {
                let ids = if b.get("keys").is_some() {
                    list(b, "keys", 500)?
                        .iter()
                        .map(|v| v.as_str().ok_or(CoreError::Invalid))
                        .collect::<Result<Vec<_>>>()?
                } else {
                    vec![field(b, "key")?]
                };
                if ids.is_empty() || ids.iter().any(|k| session_key(k).is_none()) {
                    return Err(CoreError::Invalid);
                }
                let count=sqlx::query("UPDATE app.cli_agent_sessions SET hidden=$2 WHERE wid=app.current_wid() AND key=ANY($1)").bind(ids).bind(i64::from(b["hidden"].as_bool().ok_or(CoreError::Invalid)?)).execute(self.connection()).await.map_err(db_error)?.rows_affected();
                if count == 0 {
                    return Err(CoreError::NotFound);
                }
                if b.get("keys").is_some() {
                    return Ok(json!({"ok":true,"count":count}));
                }
            }
            "sessions/reorder" => {
                let mut count = 0;
                for row in list(b, "orders", 500)? {
                    count+=sqlx::query("UPDATE app.cli_agent_sessions SET sort_order=$2 WHERE wid=app.current_wid() AND key=$1").bind(field(row,"key")?).bind(if row["sortOrder"].is_null(){None}else{Some(row["sortOrder"].as_f64().filter(|x|x.abs()<=1e15).ok_or(CoreError::Invalid)?)}).execute(self.connection()).await.map_err(db_error)?.rows_affected();
                }
                return Ok(json!({"ok":true,"count":count}));
            }
            "sessions/rename" | "sessions/archive" | "sessions/restore" | "sessions/delete" => {
                let key = field(b, "key")?;
                let id = self.cli_board_id(key).await?;
                let expected = b.get("expectedVersion").map(counter).transpose()?;
                if expected.is_some_and(|n| n < 1) {
                    return Err(CoreError::Conflict);
                }
                let title = if action == "sessions/rename" {
                    let title = field(b, "title")?.trim();
                    if title.is_empty() || title.encode_utf16().count() > 200 {
                        return Err(CoreError::Invalid);
                    }
                    Some(title)
                } else {
                    None
                };
                let n=sqlx::query("UPDATE app.cli_agent_workbench SET title=coalesce($2,title),archived=CASE WHEN $3='sessions/archive' THEN 1 WHEN $3='sessions/restore' THEN 0 ELSE archived END,deleted_at=CASE WHEN $3='sessions/delete' THEN $4 ELSE deleted_at END,version=version+1,updated_at=$4 WHERE wid=app.current_wid() AND id=$1 AND ($5::bigint IS NULL OR version=$5)")
 .bind(&id).bind(title).bind(action).bind(now).bind(expected).execute(self.connection()).await.map_err(db_error)?;
                if n.rows_affected() != 1 {
                    return Err(CoreError::Conflict);
                }
                if action == "sessions/delete" {
                    for sql in [
                        "DELETE FROM app.cli_agent_notes WHERE wid=app.current_wid() AND workbench_id=$1",
                        "DELETE FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND workbench_id=$1",
                    ] {
                        sqlx::query(sql)
                            .bind(&id)
                            .execute(self.connection())
                            .await
                            .map_err(db_error)?;
                    }
                    for sql in [
                        "DELETE FROM app.cli_agent_requests WHERE wid=app.current_wid() AND session_key=$1",
                        "DELETE FROM app.cli_agent_pastes WHERE wid=app.current_wid() AND session_key=$1",
                        "DELETE FROM app.cli_session_attention WHERE wid=app.current_wid() AND session_key=$1",
                        "DELETE FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1",
                    ] {
                        sqlx::query(sql)
                            .bind(key)
                            .execute(self.connection())
                            .await
                            .map_err(db_error)?;
                    }
                }
                let session = self
                    .cli_board()
                    .await?
                    .into_iter()
                    .find(|v| v["id"] == id)
                    .ok_or(CoreError::NotFound)?;
                return Ok(if action == "sessions/delete" {
                    json!({"session":session,"deleted":true,"deletedKeys":[key]})
                } else {
                    json!({"session":session})
                });
            }
            _ => return Err(CoreError::Invalid),
        }
        Ok(json!({"ok":true}))
    }
}
impl<M> PgTx<M> {
    pub async fn cli_requests(
        &mut self,
        key: Option<&str>,
        cipher: &WorkspaceCipher,
    ) -> Result<Vec<Value>> {
        let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(r) FROM app.cli_agent_requests r WHERE wid=app.current_wid() AND status='pending' AND expires_at>$1 AND ($2::text IS NULL OR session_key=$2) ORDER BY created_at,id LIMIT 500").bind(now_ms()).bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        rows.iter().map(|r|{
 let s:Value=cipher.decrypt_json(field(r,"summary_json")?)?;
 let mut view=json!({"id":r["id"],"key":r["session_key"],"kind":r["kind"],"tool":r["tool"],"summary":s["summary"],"createdAt":r["created_at"],"expiresAt":r["expires_at"]});
 if let Some(x)=r["options_json"].as_str(){
 let extra:Value=cipher.decrypt_json(x)?;
 for k in ["detail","options","questions","always"]{if let Some(v)=extra.get(k){view[k]=v.clone()}}
 }
 Ok(view)
 }).collect()
    }
    pub async fn cli_board(&mut self) -> Result<Vec<Value>> {
        sqlx::query_scalar("SELECT jsonb_build_object('id',id,'sessionKey',session_key,'deviceId',device_id,'engine',engine,'cwd',cwd,'parentId',parent_id,'kind',kind,'title',title,'archived',archived=1,'deleted',deleted_at IS NOT NULL,'version',version,'createdAt',created_at,'updatedAt',updated_at)||jsonb_strip_nulls(jsonb_build_object('activeAccountId',active_account_id,'hasPendingHandoff',CASE WHEN pending_handoff_json IS NOT NULL THEN true END)) FROM app.cli_agent_workbench WHERE wid=app.current_wid() ORDER BY updated_at DESC,legacy_seq DESC LIMIT 5000")
 .fetch_all(self.connection()).await.map_err(db_error)
    }
}
impl<M> PgTx<M> {
    pub async fn cli_paused(&mut self) -> Result<bool> {
        Ok(sqlx::query_scalar::<_,bool>("SELECT coalesce((settings_json::jsonb->>'paused')::boolean,false) FROM app.cli_agent_supervision WHERE wid=app.current_wid() AND scope='__pause__'").fetch_optional(self.connection()).await.map_err(db_error)?.unwrap_or(false))
    }
    pub async fn cli_live_queues(&mut self) -> Result<Vec<String>> {
        sqlx::query_scalar("SELECT w.id FROM app.cli_agent_workbench w LEFT JOIN app.cli_agent_queue_state q ON w.wid=q.wid AND w.id=q.workbench_id WHERE w.wid=app.current_wid() AND w.deleted_at IS NULL AND (q.paused=1 OR EXISTS (SELECT 1 FROM app.cli_agent_outbox o WHERE o.wid=w.wid AND o.workbench_id=w.id AND o.status NOT IN ('confirmed','withdrawn'))) ORDER BY w.id LIMIT 500").fetch_all(self.connection()).await.map_err(db_error)
    }
}

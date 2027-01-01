use std::borrow::Cow;

use super::*;

fn sanitize_turn_digest(t: &Value) -> Cow<'_, Value> {
    let invalid_lead = t.get("replyLead").is_some_and(|lead| {
        !lead
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.encode_utf16().count() <= 120)
    });
    if !invalid_lead {
        return Cow::Borrowed(t);
    }
    let mut cleaned = t.clone();
    if let Some(obj) = cleaned.as_object_mut() {
        obj.remove("replyLead");
    }
    Cow::Owned(cleaned)
}
impl PgWrite {
    async fn is_automated_turn(
        &mut self,
        key: &str,
        prev_turn_ended_at: Option<i64>,
    ) -> Result<bool> {
        let op: Option<(String, i64, String)> = sqlx::query_as(
            "SELECT created_by, created_at, args_json
             FROM app.cli_agent_ops
             WHERE wid = app.current_wid() AND session_key = $1
               AND op IN ('send', 'steer') AND status <> 'failed'
             ORDER BY created_at DESC, legacy_seq DESC
             LIMIT 1",
        )
        .bind(key)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let Some((actor, created_at, args_json)) = op
            && prev_turn_ended_at.is_none_or(|prev| created_at >= prev)
        {
            if let Some(run_id) = actor
                .strip_prefix("team:")
                .and_then(|s| s.strip_suffix(":lead"))
                .filter(|id| !id.is_empty())
            {
                let lead_run: bool = sqlx::query_scalar(
                    "SELECT EXISTS (
                       SELECT 1 FROM app.cli_team_runs
                       WHERE wid = app.current_wid() AND id = $1 AND lead_key = $2
                         AND (status = 'active'
                              OR (status = 'finished'
                                  AND COALESCE(finished_at, updated_at) >= $3))
                     )",
                )
                .bind(run_id)
                .bind(key)
                .bind(created_at)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
                if lead_run {
                    return Ok(false);
                }
            }
            return Ok(!recovery::human_op(&actor, Some(&args_json)));
        }
        sqlx::query_scalar(
            "SELECT EXISTS (
               SELECT 1 FROM app.cli_team_workers
               WHERE wid = app.current_wid() AND session_key = $1
             ) OR EXISTS (
               SELECT 1 FROM app.cli_team_worker_pool
               WHERE wid = app.current_wid() AND session_key = $1
             ) OR EXISTS (
               SELECT 1 FROM app.bot_cli_dispatches
               WHERE wid = app.current_wid() AND session_key = $1 AND status = 'running'
             )",
        )
        .bind(key)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn cli_event(
        &mut self,
        key: &str,
        v: &Value,
        cipher: &WorkspaceCipher,
        workspace: &str,
        owner: &str,
    ) -> Result<Option<i64>> {
        let now = now_ms();
        match field(v, "type")? {
            "cli.request" => {
                let id = field(v, "id")?;
                session_key(key).ok_or(CoreError::Invalid)?;
                if field(v, "tool")?.starts_with("nexbot:") {
                    return Ok(None);
                }
                if !self.team_approval_matches(key, v).await? {
                    return Ok(None);
                }
                if let Some(binding) = v["teamBindingId"].as_str()
                    && !self.cli_current_team_launch(key, binding, None).await?
                {
                    return Ok(None);
                }
                if id.is_empty()
                    || id.len() > 128
                    || !matches!(field(v, "kind")?, "permission" | "question")
                {
                    return Err(CoreError::Invalid);
                }
                // A reconnect must neither inherit the device clock nor renew a hold.
                let expires = now + 7_200_000;
                let session=sqlx::query("SELECT key FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1 FOR UPDATE")
                  .bind(key).fetch_optional(self.connection()).await.map_err(db_error)?;
                if session.is_none() {
                    return Err(CoreError::NotFound);
                }
                let count:i64=sqlx::query_scalar("SELECT count(*) FROM (SELECT 1 FROM app.cli_agent_requests
                   WHERE wid=app.current_wid() AND session_key=$1 AND status='pending' AND expires_at>$2 LIMIT 50) cards")
                   .bind(key).bind(now).fetch_one(self.connection()).await.map_err(db_error)?;
                if count >= 50 {
                    return Ok(None);
                }
                let mut extra = json!({});
                for k in [
                    "options",
                    "questions",
                    "detail",
                    "always",
                    "sensitive",
                    "secret",
                ] {
                    if let Some(x) = v.get(k) {
                        extra[k] = x.clone()
                    }
                }

                let created=sqlx::query("INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,options_json,status,created_at,expires_at) VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,'pending',$7,$8) ON CONFLICT DO NOTHING")
 .bind(id).bind(key).bind(field(v,"kind")?).bind(field(v,"tool")?).bind(cipher.encrypt_json(&json!({"summary":field(v,"summary")?}))?).bind(cipher.encrypt_json(&extra)?).bind(now).bind(expires).execute(self.connection()).await.map_err(db_error)?;
                if created.rows_affected() == 1 {
                    self.notify_on_commit(crate::postgres::topics::CLI_REQUESTS);
                }
                return Ok((created.rows_affected() == 1).then_some(expires));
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
                    if !matches!(outcome, "open" | "end" | "error" | "interrupted") {
                        return Err(CoreError::Invalid);
                    }
                    let range = (now - 8 * 86400000)..=(now + 300000);
                    if !range.contains(&start)
                        || end.is_some_and(|e| !range.contains(&e) || e < start)
                        || end.is_none() != (outcome == "open")
                    {
                        continue;
                    }
                    for event in list(t, "events", 10000)? {
                        let at = counter(&event["ts"])? + offset;
                        if !range.contains(&at) {
                            return Err(CoreError::Invalid);
                        }
                    }
                    let digest = sanitize_turn_digest(t);
                    let turn_id = field(t, "turnId")?;
                    let old:Option<(String,String)>=sqlx::query_as("SELECT outcome,digest_json FROM app.cli_agent_turns WHERE wid=app.current_wid() AND session_key=$1 AND turn_id=$2 FOR UPDATE")
                      .bind(key).bind(turn_id).fetch_optional(self.connection()).await.map_err(db_error)?;
                    if let Some((state, sealed)) = old
                        && (state != "open" && outcome == "open"
                            || cipher.decrypt_json::<Value>(&sealed)? == *digest)
                    {
                        continue;
                    }
                    sqlx::query("INSERT INTO app.cli_agent_turns AS old(wid,session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at)
 VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7) ON CONFLICT(wid,session_key,turn_id) DO UPDATE SET started_at=$3,ended_at=$4,outcome=$5,digest_json=$6,updated_at=$7 WHERE old.outcome='open' OR excluded.outcome<>'open'")
 .bind(key).bind(field(t,"turnId")?).bind(start).bind(end).bind(outcome).bind(cipher.encrypt_json(digest.as_ref())?).bind(now).execute(self.connection()).await.map_err(db_error)?;
                }
                let _ = self.backfill_turn_reply(key, cipher).await?;
            }
            "cli.turn" => {
                let reason = field(v, "reason")?;
                if !matches!(reason, "end" | "error" | "interrupted") {
                    return Err(CoreError::Invalid);
                }
                let ended_at = counter(&v["endedAt"])?;
                let existing: Option<(Option<i64>, Option<i64>)> = sqlx::query_as(
                    "SELECT turn_ended_at, turn_device_ended_at
                     FROM app.cli_session_attention
                     WHERE wid = app.current_wid() AND session_key = $1",
                )
                .bind(key)
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?;
                let prev_turn_ended_at = existing.and_then(|(t, _)| t);
                let prev_device_end = existing.and_then(|(_, d)| d);
                if prev_device_end == Some(ended_at) {
                    return Ok(None);
                }
                let error = v["error"].as_str().filter(|s| !s.is_empty()).map(|s| {
                    let mut len = 0;
                    s.chars()
                        .take_while(|c| {
                            len += c.len_utf16();
                            len <= 1000
                        })
                        .collect::<String>()
                });
                // Mirror legacy `isAutomatedTurn`: terminal-initiated turns on
                // main sessions and lead summaries notify; Bot/team/supervisor/
                // secret-wakeup/core/worker turns do not.
                let automated = self.is_automated_turn(key, prev_turn_ended_at).await?;
                let (asked, reply_enc) = if reason == "end" {
                    if let Some(extracted) = self
                        .extract_turn_reply(key, ended_at, prev_device_end, now, cipher)
                        .await?
                    {
                        (extracted.asked, Some(cipher.encrypt(&extracted.text)?))
                    } else {
                        (false, None)
                    }
                } else {
                    (false, None)
                };
                sqlx::query("INSERT INTO app.cli_session_attention AS old(wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_device_ended_at,turn_reason,turn_error,turn_by_bot,asked,reply)
 VALUES(app.current_wid(),$1,$2,$3,$4,$5,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT(wid,session_key) DO UPDATE SET workspace_id=CASE WHEN old.workspace_id='' THEN excluded.workspace_id ELSE old.workspace_id END,owner_user_id=CASE WHEN old.owner_user_id='' THEN excluded.owner_user_id ELSE old.owner_user_id END,phase=$4,phase_since=$5,turn_ended_at=$5,turn_device_ended_at=$6,turn_reason=$7,turn_error=$8,turn_by_bot=$9,asked=$10,reply=$11 WHERE old.turn_device_ended_at IS NULL OR old.turn_device_ended_at<$6")
 .bind(key).bind(workspace).bind(owner).bind(if reason=="error"{"error"}else{"done"}).bind(now).bind(ended_at).bind(reason).bind(error).bind(i64::from(automated)).bind(asked).bind(reply_enc).execute(self.connection()).await.map_err(db_error)?;
                self.notify_push_activity();
            }
            _ => return Err(CoreError::Invalid),
        }
        Ok(None)
    }
    pub async fn cli_hold_request(&mut self, key: &str, id: &str, held: bool) -> Result<()> {
        let res = sqlx::query("UPDATE app.cli_agent_requests SET team_held=$3 WHERE wid=app.current_wid() AND session_key=$1 AND id=$2 AND status='pending' AND team_held<>$3 AND tool NOT LIKE 'nexbot:%'")
            .bind(key).bind(id).bind(held).execute(self.connection()).await.map_err(db_error)?;
        if res.rows_affected() == 1 {
            let now = now_ms();
            if held {
                self.queue_withdraw("request", id, now).await?;
            } else {
                self.queue_apple_if_enabled(
                    &format!("card:{id}"),
                    crate::domains::sync_push::Audience::Cli,
                    now,
                )
                .await?;
            }
            self.notify_push_activity();
        }
        Ok(())
    }
    pub async fn cli_held_requests(&mut self, device: &str) -> Result<Vec<(String, String)>> {
        sqlx::query_as("SELECT session_key,id FROM app.cli_agent_requests WHERE wid=app.current_wid() AND split_part(session_key,':',1)=$1 AND status='pending' AND team_held")
          .bind(device).fetch_all(self.connection()).await.map_err(db_error)
    }
    pub async fn cli_expire(&mut self) -> Result<Vec<(String, String)>> {
        let now = now_ms();
        let expired: Vec<(String, String)> = sqlx::query_as("UPDATE app.cli_agent_requests SET status='expired',decided_by='timeout' WHERE wid=app.current_wid() AND id IN(SELECT id FROM app.cli_agent_requests WHERE wid=app.current_wid() AND status='pending' AND expires_at<=$1 ORDER BY expires_at,id LIMIT 100 FOR UPDATE SKIP LOCKED) RETURNING session_key,id")
 .bind(now).fetch_all(self.connection()).await.map_err(db_error)?;
        if !expired.is_empty() {
            for (_, id) in &expired {
                self.queue_withdraw("request", id, now).await?;
            }
            self.notify_push_activity();
        }
        Ok(expired)
    }
    pub(super) fn cli_card_closed(&mut self) {
        self.notify_push_activity();
        self.notify_on_commit(crate::postgres::topics::CLI_REQUESTS);
        // Wake the regular claim path. It rechecks all other cards, turn
        // waits, queue pauses and operation ownership before any dispatch.
        self.notify_on_commit(crate::postgres::topics::CLI_QUEUE);
    }

    /// Older versions reopened even definitive stale-question refusals.
    /// Only the latest operation for this exact device/session/call and
    /// request lifetime can repair a row. No inference from directory state.
    pub async fn cli_reconcile_codex_answers(
        &mut self,
        device: &str,
    ) -> Result<Vec<(String, String, String)>> {
        let closed: Vec<(String, String, String)> = sqlx::query_as(
            "WITH evidence AS (
                SELECT r.id,r.session_key,r.created_at,r.decision_json,o.status
                FROM app.cli_agent_requests r
                JOIN LATERAL (
                    SELECT status,error_code,args_json::jsonb->>'decision' AS decision
                    FROM app.cli_agent_ops
                    WHERE wid=r.wid AND session_key=r.session_key AND device_id=$1
                      AND op='answer' AND created_at>=r.created_at AND args_json::jsonb->>'id'=r.id
                    ORDER BY created_at DESC,legacy_seq DESC LIMIT 1
                ) o ON true
                WHERE r.wid=app.current_wid() AND r.status='pending'
                  AND split_part(r.session_key,':',1)=$1 AND split_part(r.session_key,':',2)='codex'
                  AND r.kind='question' AND r.tool='request_user_input_async'
                  AND (o.status='succeeded' OR (o.status='failed' AND
                    (o.error_code='not_found' OR (o.error_code='turn_changed' AND o.decision='allow'))))
            )
            UPDATE app.cli_agent_requests r
            SET status=CASE WHEN e.status='succeeded' THEN 'answered' ELSE 'resolved' END,
                decided_by=CASE WHEN e.status='succeeded' THEN 'nexbot' ELSE 'terminal' END,
                decision_json=CASE WHEN e.status='succeeded' THEN r.decision_json END
            FROM evidence e
            WHERE r.wid=app.current_wid() AND r.id=e.id AND r.session_key=e.session_key
              AND r.created_at=e.created_at AND r.status='pending'
              AND r.decision_json IS NOT DISTINCT FROM e.decision_json
            RETURNING r.session_key,r.id,r.decided_by",
        )
        .bind(device)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        if !closed.is_empty() {
            let now = now_ms();
            for (_, id, _) in &closed {
                self.queue_withdraw("request", id, now).await?;
            }
            self.cli_card_closed();
        }
        Ok(closed)
    }

    pub async fn cli_resolve(
        &mut self,
        id: &str,
        device: &str,
        by: &str,
    ) -> Result<Option<String>> {
        // A locally uncertain answer suppresses retries but can still be
        // followed by a real terminal closure. Preserve that stronger proof
        // before a late retryable failure can reopen the question.
        let resolved: Option<String> = sqlx::query_scalar(
            "UPDATE app.cli_agent_requests a SET status='resolved',decided_by=$3
             WHERE a.wid=app.current_wid() AND a.id=$1 AND split_part(a.session_key,':',1)=$2
               AND a.tool NOT LIKE 'nexbot:%'
               AND (a.id NOT LIKE 'codex-ask:%' OR (split_part(a.session_key,':',2)='codex'
                    AND a.kind='question' AND a.tool='request_user_input_async'))
               AND (a.status='pending' OR (a.status='answered' AND a.decided_by='nexbot'
                   AND a.kind='question' AND a.tool='request_user_input_async'
                   AND split_part(a.session_key,':',2)='codex' AND (
                       SELECT o.status FROM app.cli_agent_ops o WHERE o.wid=a.wid
                       AND o.session_key=a.session_key AND o.device_id=$2 AND o.op='answer'
                       AND o.created_at>=a.created_at AND o.args_json::jsonb->>'id'=a.id
                       ORDER BY o.created_at DESC,o.legacy_seq DESC LIMIT 1
                   )='unknown'))
             RETURNING a.session_key",
        )
        .bind(id)
        .bind(device)
        .bind(by)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if resolved.is_some() {
            self.queue_withdraw("request", id, now_ms()).await?;
            self.cli_card_closed();
        }
        Ok(resolved)
    }
    pub async fn cli_answer(&mut self, b: &Value, cipher: &WorkspaceCipher) -> Result<String> {
        let id = field(b, "id")?;
        if !matches!(field(b, "decision")?, "allow" | "deny" | "discuss" | "skip") {
            return Err(CoreError::Invalid);
        }
        let (key,decision):(String,Option<String>)=sqlx::query_as("SELECT session_key,decision_json FROM app.cli_agent_requests WHERE wid=app.current_wid() AND id=$1 AND status='pending' AND tool NOT LIKE 'nexbot:%' AND expires_at>$2 FOR UPDATE").bind(id).bind(now_ms()).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        if let Some(saved) = decision {
            return Err(if cipher.decrypt_json::<Value>(&saved)? == *b {
                CoreError::UnknownEffect
            } else {
                CoreError::Conflict
            });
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
                if all {
                    sqlx::query("UPDATE app.cli_session_attention SET seen_at=$1 WHERE wid=app.current_wid() AND seen_at<$1")
                        .bind(now).execute(self.connection()).await.map_err(db_error)?;
                    self.queue_withdraw_all_sessions(now).await?;
                } else {
                    let key = field(b, "key")?;
                    let skip_withdraw = if source == "desktop-auto" {
                        // Mirror cli_mobile_seen: desktop-auto within the 20s grace window
                        // does not withdraw mobile notifications for non-asked completions.
                        let in_grace: bool = sqlx::query_scalar(
                            "SELECT EXISTS(
                               SELECT 1 FROM app.cli_mobile_pending
                               WHERE wid=app.current_wid() AND session_key=$1
                                 AND desktop_seen AND due_at>$2
                             ) OR EXISTS(
                               SELECT 1 FROM app.cli_session_attention a
                               WHERE a.wid=app.current_wid() AND a.session_key=$1
                                 AND a.turn_ended_at IS NOT NULL
                                 AND a.turn_ended_at + 20000 > $2
                                 AND NOT COALESCE(a.asked, false)
                                 AND NOT EXISTS(
                                   SELECT 1 FROM app.cli_agent_requests r
                                   WHERE r.wid=a.wid AND r.session_key=a.session_key
                                     AND r.kind='question' AND r.status='pending'
                                 )
                             )",
                        )
                        .bind(key)
                        .bind(now)
                        .fetch_one(self.connection())
                        .await
                        .map_err(db_error)?;
                        in_grace
                    } else {
                        false
                    };
                    sqlx::query("UPDATE app.cli_session_attention SET seen_at=$2 WHERE wid=app.current_wid() AND session_key=$1 AND seen_at<$2")
                        .bind(key).bind(now).execute(self.connection()).await.map_err(db_error)?;
                    if !skip_withdraw {
                        self.queue_withdraw("session", key, now).await?;
                    }
                }
                self.notify_push_activity();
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
                let hidden = b["hidden"].as_bool().ok_or(CoreError::Invalid)?;
                let count=sqlx::query("UPDATE app.cli_agent_sessions SET hidden=$2 WHERE wid=app.current_wid() AND key=ANY($1)").bind(&ids).bind(i64::from(hidden)).execute(self.connection()).await.map_err(db_error)?.rows_affected();
                if count == 0 {
                    return Err(CoreError::NotFound);
                }
                if hidden {
                    sqlx::query("DELETE FROM app.cli_mobile_pending WHERE wid=app.current_wid() AND session_key=ANY($1)")
                        .bind(&ids).execute(self.connection()).await.map_err(db_error)?;
                    for key in &ids {
                        self.queue_withdraw("session", key, now).await?;
                    }
                }
                self.notify_push_activity();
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
            "sessions/archive" | "sessions/restore" | "sessions/delete" => {
                let plan = self
                    .cli_lifecycle_plan(
                        field(b, "key")?,
                        b["expectedVersion"].as_i64(),
                        &[],
                        action == "sessions/delete",
                    )
                    .await?;
                return self.cli_finish_lifecycle(&plan, action).await;
            }
            "sessions/rename" => {
                let key = field(b, "key")?;
                let id = self.cli_board_id(key).await?;
                let expected = b.get("expectedVersion").map(counter).transpose()?;
                if expected.is_some_and(|n| n < 1) {
                    return Err(CoreError::Conflict);
                }
                if self.cli_changing(&id).await? {
                    return Err(device_busy());
                }
                let title = field(b, "title")?.trim();
                if title.is_empty() || title.encode_utf16().count() > 200 {
                    return Err(CoreError::Invalid);
                }
                let n=sqlx::query("UPDATE app.cli_agent_workbench SET title=$2,updated_at=$3,version=version+1 WHERE wid=app.current_wid() AND id=$1 AND deleted_at IS NULL AND ($4::bigint IS NULL OR version=$4)")
                .bind(&id).bind(title).bind(now).bind(expected).execute(self.connection()).await.map_err(db_error)?;
                if n.rows_affected() != 1 {
                    return Err(CoreError::Conflict);
                }
                return Ok(json!({"session":self.cli_view(&id).await?}));
            }
            _ => return Err(CoreError::Invalid),
        }
        Ok(json!({"ok":true}))
    }
}
impl<M> PgTx<M> {
    pub async fn cli_has_device_request(&mut self, device: &str, id: &str) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.cli_agent_requests
            WHERE wid=app.current_wid() AND id=$1 AND split_part(session_key,':',1)=$2
              AND tool NOT LIKE 'nexbot:%'
              AND (id NOT LIKE 'codex-ask:%' OR (kind='question' AND tool='request_user_input_async'
                  AND split_part(session_key,':',2)='codex' AND status IN ('pending','answered'))))",
        )
        .bind(id)
        .bind(device)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    async fn cli_vault_request_rows(&mut self, key: Option<&str>, now: i64) -> Result<Vec<Value>> {
        let rows: Vec<(String, String, String, String, i64, i64, Value)> = sqlx::query_as(
            "SELECT r.id, r.cli_request_id, r.requester, r.kind, r.created_at, r.expires_at,
                jsonb_strip_nulls(jsonb_build_object(
                    'requestId', r.id,
                    'kind', r.kind,
                    'itemId', nullif(r.item_id, ''),
                    'scene', coalesce(nullif(r.scene, ''), v.scene, ''),
                    'form', CASE
                        WHEN r.form_json IS NOT NULL
                          AND jsonb_typeof(r.form_json->'fields') = 'array'
                          AND jsonb_array_length(r.form_json->'fields') > 0
                            THEN r.form_json
                        WHEN v.form_json IS NOT NULL
                            THEN v.form_json
                        ELSE '{\"fields\":[]}'::jsonb
                    END,
                    'status', 'pending',
                    'update', r.kind = 'fill' AND nullif(r.item_id, '') IS NOT NULL,
                    'expiresAt', r.expires_at
                ))
             FROM app.vault_requests r
             LEFT JOIN app.vault_items v ON r.wid = v.wid AND r.item_id = v.id
             WHERE r.wid = app.current_wid()
               AND r.status = 'pending'
               AND r.expires_at > $1
               AND r.cli_request_id IS NOT NULL
               AND r.cli_request_id <> ''
               AND (($2::text IS NULL AND r.requester LIKE 'cli:%') OR r.requester = 'cli:' || $2)
             ORDER BY r.created_at, r.id
             LIMIT 500",
        )
        .bind(now)
        .bind(key)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut views = Vec::with_capacity(rows.len());
        for (_rid, cli_id, requester, kind, created_at, expires_at, card) in rows {
            let Some(sess_key) = requester.strip_prefix("cli:") else {
                continue;
            };
            if session_key(sess_key).is_none()
                || cli_id.is_empty()
                || cli_id.encode_utf16().count() > 128
                || !card["form"]["fields"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty() && a.len() <= 8)
            {
                continue;
            }
            let reveal = kind == "reveal";
            let summary = card["scene"].as_str().unwrap_or("");
            views.push(json!({
                "id": cli_id,
                "key": sess_key,
                "kind": if reveal { "secret-reveal" } else { "secret-fill" },
                "tool": if reveal { "nexbot:secret:reveal" } else { "nexbot:secret:fill" },
                "summary": summary,
                "secret": card,
                "createdAt": created_at,
                "expiresAt": expires_at,
            }));
        }
        Ok(views)
    }

    pub async fn cli_vault_pending(&mut self) -> Result<Vec<(String, String, String)>> {
        let views = self.cli_vault_request_rows(None, now_ms()).await?;
        let mut out = Vec::with_capacity(views.len());
        for view in views {
            if let (Some(cli_id), Some(key), Some(rid)) = (
                view["id"].as_str(),
                view["key"].as_str(),
                view["secret"]["requestId"].as_str(),
            ) {
                out.push((cli_id.to_owned(), key.to_owned(), rid.to_owned()));
            }
        }
        Ok(out)
    }

    pub async fn cli_requests(
        &mut self,
        key: Option<&str>,
        cipher: &WorkspaceCipher,
    ) -> Result<Vec<Value>> {
        self.cli_requests_with_masks(key, cipher, &core_domain::domains::vault::Masks::default())
            .await
    }

    pub async fn cli_requests_with_masks(
        &mut self,
        key: Option<&str>,
        cipher: &WorkspaceCipher,
        masks: &core_domain::domains::vault::Masks,
    ) -> Result<Vec<Value>> {
        let now = now_ms();
        let rows:Vec<Value>=sqlx::query_scalar("SELECT to_jsonb(r) FROM app.cli_agent_requests r WHERE wid=app.current_wid() AND status='pending' AND NOT team_held AND expires_at>$1 AND ($2::text IS NULL OR session_key=$2)
          AND NOT EXISTS(SELECT FROM app.approval_reviews a WHERE (a.wid,a.source,a.request_id)=(r.wid,split_part(r.session_key,':',2),r.id) AND a.deadline>$1) ORDER BY created_at,id LIMIT 500").bind(now).bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        let mut views: Vec<Value> = rows
            .iter()
            .map(|r| {
                let s: Value = cipher.decrypt_json(field(r, "summary_json")?)?;
                let mut view = json!({"id":r["id"],"key":r["session_key"],"kind":r["kind"],"tool":r["tool"],"summary":s["summary"],"createdAt":r["created_at"],"expiresAt":r["expires_at"]});
                if let Some(x) = r["options_json"].as_str() {
                    let extra: Value = cipher.decrypt_json(x)?;
                    for k in ["detail", "options", "questions", "always"] {
                        if let Some(v) = extra.get(k) {
                            view[k] = v.clone()
                        }
                    }
                }
                Ok(view)
            })
            .collect::<Result<Vec<_>>>()?;
        let secret_views = self.cli_vault_request_rows(key, now).await?;
        if !secret_views.is_empty() {
            views.extend(secret_views);
            views.sort_by(|a, b| {
                let a_ts = a["createdAt"].as_i64().unwrap_or(0);
                let b_ts = b["createdAt"].as_i64().unwrap_or(0);
                let a_id = a["id"].as_str().unwrap_or("");
                let b_id = b["id"].as_str().unwrap_or("");
                a_ts.cmp(&b_ts).then_with(|| a_id.cmp(b_id))
            });
        }
        self.enrich_requests_mobile(&mut views, masks).await?;
        Ok(views)
    }
    pub async fn cli_view(&mut self, id: &str) -> Result<Value> {
        sqlx::query_scalar("SELECT jsonb_build_object('id',id,'sessionKey',session_key,'deviceId',device_id,'engine',engine,'cwd',cwd,'parentId',parent_id,'kind',kind,'title',title,'archived',archived=1,'deleted',deleted_at IS NOT NULL,'version',version,'createdAt',created_at,'updatedAt',updated_at)||jsonb_strip_nulls(jsonb_build_object('activeAccountId',active_account_id,'hasPendingHandoff',CASE WHEN pending_handoff_json IS NOT NULL THEN true END)) || jsonb_strip_nulls(jsonb_build_object('segmentCount', CASE WHEN counts.n>1 THEN counts.n END)) FROM app.cli_agent_workbench w
        LEFT JOIN LATERAL (SELECT count(*) AS n FROM app.cli_agent_workbench_segments g WHERE g.wid=w.wid AND g.workbench_id=w.id) counts ON true
        WHERE w.wid=app.current_wid() AND w.id=$1")
        .bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)
    }
    pub async fn cli_board(&mut self) -> Result<Vec<Value>> {
        sqlx::query_scalar("SELECT jsonb_build_object('id',id,'sessionKey',session_key,'deviceId',device_id,'engine',engine,'cwd',cwd,'parentId',parent_id,'kind',kind,'title',title,'archived',archived=1,'deleted',deleted_at IS NOT NULL,'version',version,'createdAt',created_at,'updatedAt',updated_at)||jsonb_strip_nulls(jsonb_build_object('activeAccountId',active_account_id,'hasPendingHandoff',CASE WHEN pending_handoff_json IS NOT NULL THEN true END)) || jsonb_strip_nulls(jsonb_build_object('segmentCount', CASE WHEN counts.n>1 THEN counts.n END)) FROM app.cli_agent_workbench w
        LEFT JOIN (SELECT workbench_id,count(*) AS n FROM app.cli_agent_workbench_segments WHERE wid=app.current_wid() GROUP BY workbench_id) counts ON counts.workbench_id=w.id
        WHERE w.wid=app.current_wid() AND w.deleted_at IS NULL ORDER BY w.created_at,w.legacy_seq LIMIT 5000")
 .fetch_all(self.connection()).await.map_err(db_error)
    }
}
impl<M> PgTx<M> {
    pub async fn cli_paused(&mut self) -> Result<bool> {
        Ok(sqlx::query_scalar::<_,bool>("SELECT coalesce((settings_json::jsonb->>'paused')::boolean,false) FROM app.cli_agent_supervision WHERE wid=app.current_wid() AND scope='__pause__'").fetch_optional(self.connection()).await.map_err(db_error)?.unwrap_or(false))
    }
    pub async fn cli_live_queues(&mut self) -> Result<Vec<String>> {
        sqlx::query_scalar("SELECT w.id FROM app.cli_agent_workbench w LEFT JOIN app.cli_agent_queue_state q ON w.wid=q.wid AND w.id=q.workbench_id WHERE w.wid=app.current_wid() AND w.deleted_at IS NULL AND w.session_key IS NOT NULL AND (q.paused=1 OR EXISTS (SELECT 1 FROM app.cli_agent_outbox o WHERE o.wid=w.wid AND o.workbench_id=w.id AND o.status NOT IN ('confirmed','withdrawn'))) ORDER BY w.id LIMIT 500").fetch_all(self.connection()).await.map_err(db_error)
    }
}

impl<M> PgTx<M> {
    pub async fn cli_card(&mut self, id: &str, cipher: &WorkspaceCipher) -> Result<Value> {
        let (key,kind,tool,opts):(String,String,String,Option<String>)=sqlx::query_as(
            "SELECT session_key,kind,tool,options_json FROM app.cli_agent_requests WHERE wid=app.current_wid() AND id=$1 AND tool NOT LIKE 'nexbot:%'")
            .bind(id).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        let extra: Value = opts
            .as_deref()
            .map(|v| cipher.decrypt_json(v))
            .transpose()?
            .unwrap_or_default();
        Ok(
            json!({"key":key,"kind":kind,"tool":tool,"always":extra["always"],"questions":extra["questions"]}),
        )
    }
    pub async fn cli_reply_card(
        &mut self,
        device: &str,
        op: &str,
    ) -> Result<Option<(String, String)>> {
        sqlx::query_as(
            "SELECT a.session_key,a.id FROM app.cli_agent_ops o
            JOIN app.cli_agent_requests a ON a.wid=o.wid AND a.session_key=o.session_key
              AND a.id=o.args_json::jsonb->>'id' AND a.created_at<=o.created_at
            WHERE o.wid=app.current_wid() AND o.id=$1 AND o.device_id=$2 AND o.op='answer'
              AND split_part(a.session_key,':',1)=$2 AND a.tool NOT LIKE 'nexbot:%'
              AND NOT EXISTS(SELECT FROM app.cli_agent_ops newer WHERE newer.wid=o.wid
                  AND newer.session_key=o.session_key AND newer.op='answer'
                  AND newer.created_at>=a.created_at AND newer.legacy_seq>o.legacy_seq AND newer.args_json::jsonb->>'id'=a.id)
            UNION ALL
            SELECT a.session_key,a.id FROM app.cli_agent_ops o
            JOIN app.cli_op_receipts r ON r.wid=o.wid AND r.op_id=o.id
            JOIN app.cli_agent_requests a ON a.wid=r.wid AND r.source_key='triage_answer:'||a.id
            WHERE o.wid=app.current_wid() AND o.id=$1 AND o.device_id=$2 AND o.status='failed'
            AND a.status='pending' AND a.tool='nexbot:triage'",
        )
        .bind(op)
        .bind(device)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn cli_card_resolved_by(&mut self, key: &str, id: &str) -> Result<Option<String>> {
        sqlx::query_scalar(
            "SELECT coalesce(decided_by,'nexbot') FROM app.cli_agent_requests
             WHERE wid=app.current_wid() AND session_key=$1 AND id=$2
               AND status IN ('answered','resolved','expired')",
        )
        .bind(key)
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)
    }
}

impl PgWrite {
    pub async fn cli_close_orphans(&mut self, device: &str) -> Result<Vec<(String, String)>> {
        let closed: Vec<(String, String)> = sqlx::query_as("UPDATE app.cli_agent_requests r SET status='resolved',decided_by='gone'
            WHERE r.wid=app.current_wid() AND r.status='pending' AND split_part(r.session_key,':',1)=$1
            AND NOT EXISTS(SELECT FROM app.cli_agent_sessions s WHERE s.wid=r.wid AND s.key=r.session_key)
            RETURNING session_key,id").bind(device).fetch_all(self.connection()).await.map_err(db_error)?;
        let now = now_ms();
        for (_, id) in &closed {
            self.queue_withdraw("request", id, now).await?;
        }
        Ok(closed)
    }
}

impl PgWrite {
    pub async fn cli_reserve_triage_decision(
        &mut self,
        id: &str,
        key: &str,
        choice: &Value,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let now = now_ms();
        let n=sqlx::query("UPDATE app.cli_agent_requests SET status='answered',decided_by='nexbot',decision_json=$3
            WHERE wid=app.current_wid() AND id=$1 AND session_key=$2 AND tool='nexbot:triage' AND status='pending' AND expires_at>$4")
            .bind(id).bind(key).bind(c.encrypt_json(choice)?).bind(now).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() != 1 {
            return Err(CoreError::Conflict);
        }
        self.queue_withdraw("request", id, now).await?;
        Ok(())
    }
}

impl crate::postgres::PgRead {
    /// Use the same clocks and filters as cli_expire and vault_expire_cli.
    pub async fn cli_expiry_delay(&mut self, now: i64) -> Result<Option<i64>> {
        sqlx::query_scalar(
            "SELECT least(
          (SELECT min(expires_at) FROM app.cli_agent_requests
            WHERE wid=app.current_wid() AND status='pending') - $1::bigint,
          (SELECT min(expires_at) FROM app.vault_requests
            WHERE wid=app.current_wid() AND status='pending' AND cli_request_id IS NOT NULL
              AND cli_request_id<>'' AND requester LIKE 'cli:%')
            - floor(extract(epoch FROM clock_timestamp())*1000)::bigint)",
        )
        .bind(now)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_turn_digest_drops_only_invalid_reply_lead() {
        let valid_lead = format!("{}🟢", "汉".repeat(118));
        assert_eq!(valid_lead.encode_utf16().count(), 120);
        let valid = json!({ "turnId": "t1", "replyLead": valid_lead });
        assert_eq!(
            sanitize_turn_digest(&valid)["replyLead"],
            valid["replyLead"]
        );

        // 119 Han + 1 astral emoji = 121 UTF-16 code units -> drop replyLead only, preserve turn.
        let over_utf16 = format!("{}🟢", "汉".repeat(119));
        assert_eq!(over_utf16.chars().count(), 120);
        assert_eq!(over_utf16.encode_utf16().count(), 121);
        let over_turn = json!({ "turnId": "t1", "replyLead": over_utf16, "prompt": "ok" });
        let cleaned = sanitize_turn_digest(&over_turn);
        assert_eq!(cleaned["turnId"], "t1");
        assert_eq!(cleaned["prompt"], "ok");
        assert!(cleaned.get("replyLead").is_none());

        let non_str_turn = json!({ "turnId": "t1", "replyLead": 123, "prompt": "ok" });
        let non_str = sanitize_turn_digest(&non_str_turn);
        assert_eq!(non_str["turnId"], "t1");
        assert!(non_str.get("replyLead").is_none());
    }
}

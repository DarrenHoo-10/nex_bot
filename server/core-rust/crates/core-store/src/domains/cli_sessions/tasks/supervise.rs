use super::*;

impl<M> PgTx<M> {
    pub async fn cli_turn_boundary(&mut self, key: &str, end: i64) -> Result<Option<Value>> {
        sqlx::query_scalar("SELECT jsonb_build_object('reason',turn_reason,'error',turn_error,'waiting',s.waiting_for)
            FROM app.cli_session_attention a JOIN app.cli_agent_sessions s ON a.wid=s.wid AND a.session_key=s.key
            WHERE a.wid=app.current_wid() AND a.session_key=$1 AND a.turn_device_ended_at=$2")
            .bind(key).bind(end).fetch_optional(self.connection()).await.map_err(db_error)
    }
    pub async fn cli_policy(&mut self, key: &str) -> Result<Value> {
        let session = self
            .cli_list(Some(key))
            .await?
            .pop()
            .ok_or(CoreError::NotFound)?;
        let cwd = scope(field(&session, "cwd")?);
        let policies: Vec<Value> = sqlx::query_scalar(
            "SELECT settings_json::jsonb->'settings' FROM app.cli_agent_supervision
            WHERE wid=app.current_wid() AND scope IN ('*',$1) ORDER BY (scope=$1)",
        )
        .bind(cwd)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut result = json!({"transientRetry":true,"usageLimit":false,"wakeup":false,"triage":false,"decide":false,"wake":false});
        for policy in policies {
            for (k, v) in result.as_object_mut().ok_or(CoreError::Invalid)? {
                if policy[k].is_boolean() {
                    *v = policy[k].clone()
                }
            }
        }
        Ok(result)
    }

    pub async fn cli_action(&mut self, t: &Task) -> Result<Option<Value>> {
        sqlx::query_scalar("SELECT jsonb_build_object('due',a.due_at,'kind',a.kind,'reason',a.reason,'attempt',a.attempt)
         FROM app.cli_agent_supervision_actions a JOIN app.cli_tasks q ON a.wid=q.wid AND q.kind='supervision' AND q.source_key=a.id
         WHERE a.wid=app.current_wid() AND a.session_key=$1 AND a.id=$2 AND a.status='pending' AND q.state='running' AND q.attempts=$3")
        .bind(&t.key).bind(&t.source).bind(t.attempt).fetch_optional(self.connection()).await.map_err(db_error)
    }

    pub async fn cli_wake_chain(&mut self, t: &Task) -> Result<usize> {
        let rows:Vec<(String,Option<String>)>=sqlx::query_as("SELECT status,reason FROM app.cli_agent_supervision_actions
          WHERE wid=app.current_wid() AND session_key=$1 AND id<>$2 AND created_at>=$3 ORDER BY created_at DESC,legacy_seq DESC LIMIT 7")
        .bind(&t.key).bind(&t.source).bind(now_ms()-86400000).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(rows
            .iter()
            .take_while(|(s, r)| {
                matches!(s.as_str(), "sent" | "recovered")
                    && matches!(
                        r.as_deref(),
                        Some("triage:ci" | "triage:agent" | "triage:deploy" | "triage:external")
                    )
            })
            .count())
    }
}

impl PgWrite {
    pub(in crate::domains::cli_sessions) async fn cli_release_triage(
        &mut self,
        op: &str,
    ) -> Result<()> {
        sqlx::query("UPDATE app.cli_agent_requests a SET decision_json=NULL,status='pending',decided_by=NULL FROM app.cli_op_receipts r
            WHERE r.wid=app.current_wid() AND r.op_id=$1 AND a.wid=r.wid AND r.source_key='triage_answer:'||a.id AND a.status='answered' AND a.decided_by='nexbot' AND a.tool='nexbot:triage'")
            .bind(op).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn cli_close_triage(&mut self, op: &str) -> Result<Option<(String, String)>> {
        sqlx::query_as("UPDATE app.cli_agent_requests a SET status='resolved',decided_by='nexbot'
            FROM app.cli_op_receipts r JOIN app.cli_agent_ops o ON o.wid=r.wid AND o.id=r.op_id
            WHERE r.wid=app.current_wid() AND r.op_id=$1 AND o.status='succeeded' AND a.wid=r.wid
              AND r.source_key='triage_answer:'||a.id AND a.status='answered' AND a.decided_by='nexbot' AND a.tool='nexbot:triage'
            RETURNING a.session_key,a.id")
            .bind(op).fetch_optional(self.connection()).await.map_err(db_error)
    }
    pub async fn cli_cancel_supervision(
        &mut self,
        key: &str,
        reason: &str,
        now: i64,
    ) -> Result<()> {
        if key.is_empty() {
            return Ok(());
        }
        sqlx::query(
            "UPDATE app.cli_agent_supervision_actions SET status='cancelled',reason=$2,finished_at=$3
             WHERE wid=app.current_wid() AND session_key=$1 AND status='pending'",
        )
        .bind(key)
        .bind(reason)
        .bind(now)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "UPDATE app.cli_tasks SET state='done',updated_at=$2
             WHERE wid=app.current_wid() AND kind='supervision' AND session_key=$1 AND state='pending'",
        )
        .bind(key)
        .bind(now)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    pub(super) async fn plan_supervision(
        &mut self,
        key: &str,
        v: &Value,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let now = now_ms();
        let end = counter(&v["endedAt"])?;
        let turn = counter(&v["turn"])?;
        let current:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_session_attention WHERE wid=app.current_wid() AND session_key=$1 AND turn_device_ended_at=$2)")
           .bind(key).bind(end).fetch_one(self.connection()).await.map_err(db_error)?;
        if !current {
            return Ok(());
        }
        sqlx::query("UPDATE app.cli_agent_requests SET status='resolved',decided_by='terminal'
            WHERE wid=app.current_wid() AND session_key=$1 AND tool='nexbot:triage' AND status='pending' AND created_at<$2")
            .bind(key).bind(now).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("UPDATE app.cli_agent_supervision_actions SET status='cancelled',reason='newer_turn',finished_at=$4
            WHERE wid=app.current_wid() AND session_key=$1 AND status='pending' AND (turn,ended_at)<>($2,$3)")
            .bind(key).bind(turn).bind(end).bind(now).execute(self.connection()).await.map_err(db_error)?;
        if v["reason"] == "end" || v["reason"] == "interrupted" {
            sqlx::query("UPDATE app.cli_agent_supervision_actions SET status='recovered',finished_at=$2 WHERE wid=app.current_wid() AND session_key=$1 AND status='sent'")
                .bind(key).bind(now).execute(self.connection()).await.map_err(db_error)?;
        }
        if self.cli_paused().await? {
            return Ok(());
        }
        let team_excluded: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM app.cli_team_workers w
                WHERE w.wid=app.current_wid() AND w.session_key=$1
                  AND (w.status='stopped'
                    OR w.review_replaced_by IS NOT NULL
                    OR EXISTS(
                        SELECT FROM app.cli_team_handoffs h
                        WHERE h.wid=w.wid AND h.old_worker_id=w.id
                          AND h.status IN ('requested','stopping')
                    ))
            )",
        )
        .bind(key)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if team_excluded {
            return Ok(());
        }
        let p = self.cli_policy(key).await?;
        let mut attempt = 1_i64;
        let mut reason = None;
        let mut event = v.clone();
        let (kind, due) = match field(v, "reason")? {
            "error" => {
                let error = v["error"].as_str().unwrap_or("");
                // Cancellation of an intervening pending action cannot undo
                // a send. A clean turn marks earlier sends recovered.
                attempt=sqlx::query_scalar("SELECT CASE WHEN status='sent' AND coalesce(reason,'') NOT LIKE 'triage:%' THEN least(attempt,3)+1 ELSE 1 END
                    FROM app.cli_agent_supervision_actions WHERE wid=app.current_wid() AND session_key=$1
                    AND status IN ('sent','recovered') ORDER BY created_at DESC,legacy_seq DESC LIMIT 1")
                    .bind(key).fetch_optional(self.connection()).await.map_err(db_error)?.unwrap_or(1);
                if supervision::usage_limit(error) {
                    if p["usageLimit"] != true {
                        return Ok(());
                    }
                    let reset = match supervision::reset_time(error, now) {
                        None => {
                            reason = Some("no_reset_time");
                            now
                        }
                        Some(at) if at > now + 86400000 => {
                            reason = Some("reset_too_far");
                            now
                        }
                        Some(at) => at.max(now),
                    };
                    if attempt > 3 {
                        reason = Some("max_attempts");
                    }
                    ("usage_limit", reset + 60000)
                } else {
                    if p["transientRetry"] != true {
                        return Ok(());
                    }
                    let delay = supervision::backoff(error, attempt);
                    if delay.is_none() {
                        reason = Some(if attempt > 3 {
                            "max_attempts"
                        } else {
                            "not_transient"
                        })
                    }
                    ("retry", now + delay.unwrap_or(0))
                }
            }
            "end"
                if p["wakeup"] == true
                    || p["triage"] == true && (p["decide"] == true || p["wake"] == true) =>
            {
                event["observe"] = json!(true);
                ("wakeup", now + 2000)
            }
            _ => return Ok(()),
        };
        let id = Uuid::new_v4().to_string();
        let count=sqlx::query("INSERT INTO app.cli_agent_supervision_actions(wid,id,session_key,turn,ended_at,kind,attempt,due_at,status,created_at,reason,finished_at)
         VALUES(app.current_wid(),$1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT DO NOTHING")
        .bind(&id).bind(key).bind(turn).bind(end).bind(kind).bind(attempt).bind(due).bind(if reason.is_some(){"skipped"}else{"pending"})
        .bind(now).bind(reason).bind(reason.map(|_|now)).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if count == 1 && reason.is_none() {
            event["id"] = json!(id);
            event["kind"] = json!(kind);
            self.cli_schedule("supervision", key, &id, &event, due, c)
                .await?;
        }
        Ok(())
    }

    pub(super) async fn finish_supervision(
        &mut self,
        t: &Task,
        result: &Result<Value>,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let now = now_ms();
        // Mobile delivery may have deferred a grace reminder for this action.
        self.wake_cli_task("attention");
        if let Ok(v) = result {
            if let Some(due) = v["reschedule"].as_i64() {
                let mut event = t.input.clone();
                event["observe"] = json!(false);
                let updated=sqlx::query("UPDATE app.cli_agent_supervision_actions SET due_at=$2,reason=$3,attempt=$4 WHERE wid=app.current_wid() AND id=$1 AND status='pending'")
                    .bind(&t.source).bind(due).bind(v["reason"].as_str()).bind(v["attempt"].as_i64().unwrap_or(1)).execute(self.connection()).await.map_err(db_error)?;
                if updated.rows_affected() == 1 {
                    self.wake_cli_task("supervision");
                    sqlx::query("UPDATE app.cli_tasks SET input=$2,state='pending',due_at=$3,result=NULL WHERE wid=app.current_wid() AND kind='supervision' AND source_key=$1")
                        .bind(&t.source).bind(c.encrypt_json(&event)?).bind(due).execute(self.connection()).await.map_err(db_error)?;
                }
                return Ok(());
            }
            if let Some(questions) = v["questions"].as_array()
                && !self.cli_paused().await?
                && self
                    .cli_eligible(&t.key, counter(&t.input["endedAt"])?)
                    .await?
                && self.cli_policy(&t.key).await?["decide"] == true
                && self.cli_policy(&t.key).await?["triage"] == true
            {
                let created = sqlx::query("INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,options_json,status,created_at,expires_at)
                    SELECT app.current_wid(),$1,$2,'question','nexbot:triage',$3,$4,'pending',$5,$6
                    WHERE EXISTS(SELECT FROM app.cli_agent_supervision_actions WHERE wid=app.current_wid() AND id=$1 AND status='pending')
                    ON CONFLICT DO NOTHING")
                    .bind(&t.source).bind(&t.key).bind(c.encrypt_json(&json!({"summary":v["summary"]}))?).bind(c.encrypt_json(&json!({"questions":questions}))?)
                    .bind(now).bind(now+86400000).execute(self.connection()).await.map_err(db_error)?;
                if created.rows_affected() == 1 {
                    self.notify_on_commit(crate::postgres::topics::CLI_REQUESTS);
                }
            }
        }
        let status = match result {
            Ok(v) if v["sent"] == true => "sent",
            Ok(v) if v["reason"] == "disabled" => "cancelled",
            Ok(_) => "skipped",
            Err(_) => "failed",
        };
        sqlx::query("UPDATE app.cli_agent_supervision_actions SET status=$2,finished_at=$3,reason=coalesce($4,reason) WHERE wid=app.current_wid() AND id=$1 AND status='pending'")
            .bind(&t.source).bind(status).bind(now).bind(result.as_ref().ok().and_then(|v|v["reason"].as_str())).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}
impl<M> PgTx<M> {
    pub async fn cli_triage_card(
        &mut self,
        id: &str,
        c: &WorkspaceCipher,
    ) -> Result<Option<(String, Value)>> {
        let row:Option<(String,String)>=sqlx::query_as("SELECT r.session_key,r.options_json FROM app.cli_agent_requests r
         JOIN app.cli_agent_supervision_actions a ON a.wid=r.wid AND a.id=r.id AND a.session_key=r.session_key
         WHERE r.wid=app.current_wid() AND r.id=$1 AND r.tool='nexbot:triage' AND a.reason='triage:card'
            AND r.status='pending' AND r.expires_at>$2").bind(id).bind(now_ms()).fetch_optional(self.connection()).await.map_err(db_error)?;
        row.map(|(key, data)| Ok((key, c.decrypt_json(&data)?)))
            .transpose()
    }
}
impl PgWrite {
    /// Wake exactly one receipt check after a definitive provider callback.
    /// The task remains 'unknown', so the worker cannot resend its payload.
    pub async fn cli_recheck_receipt(&mut self, kind: &str, source: &str) -> Result<bool> {
        let n=sqlx::query("UPDATE app.cli_tasks SET due_at=0 WHERE wid=app.current_wid() AND kind=$1 AND source_key=$2 AND state='unknown'")
            .bind(kind).bind(source).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() == 1 {
            self.wake_cli_task(kind);
            return Ok(true);
        }
        Ok(false)
    }
}

//! A reported worker remains reusable until its seat or the whole run closes.
//! Close the seat atomically with the run. The existing outbox owns process
//! retirement after commit, independently of task, transcript and review state.
use super::*;

const MAX_RETRIES: u64 = 4;

fn stop_id(worker: &str, retry: u64) -> String {
    if retry == 0 {
        format!("stop:{worker}")
    } else {
        format!("stop-retry:{retry}:{worker}")
    }
}

fn force_stop_id(worker: &str, seq: u64) -> String {
    format!("force-stop:{seq}:{worker}")
}

// Late starts have an assignment receipt but no bound worker session yet.
pub(super) fn late_start(op: &V) -> Option<&str> {
    let id = s(op, "id");
    let retry = op["stopRetry"].as_u64().unwrap_or(0);
    if op["op"] != "stop"
        || op["retire"] != true
        || retry > MAX_RETRIES
        || !op["workerId"].is_null()
    {
        return None;
    }
    let prefix = if retry == 0 {
        "late:".to_string()
    } else {
        format!("late-retry:{retry}:")
    };
    id.strip_prefix(&prefix).filter(|v| !v.is_empty())
}

pub(super) fn worker_stop(op: &V) -> bool {
    let worker = s(op, "workerId");
    let retry = op["stopRetry"].as_u64().unwrap_or(0);
    op["op"] == "stop"
        && !worker.is_empty()
        && !s(op, "runId").is_empty()
        && retry <= MAX_RETRIES
        && op["id"] == stop_id(worker, retry)
}

pub(super) fn force_worker_stop(op: &V) -> bool {
    let worker = s(op, "workerId");
    let seq = op["forceStopSeq"].as_u64().unwrap_or(0);
    op["op"] == "stop"
        && op["force"] == true
        && !worker.is_empty()
        && !s(op, "runId").is_empty()
        && seq >= 1
        && op["id"] == force_stop_id(worker, seq)
}

impl PgWrite {
    pub(super) async fn team_finish_workers(
        &mut self,
        cipher: &WorkspaceCipher,
        run: &str,
        now: i64,
    ) -> Result<()> {
        // Do not rewrite reported dispatches, failed tasks or past approvals.
        // A failed seat can still have a live process after a delivery error.
        // Pool sources must retain their delivery status for selection and
        // delayed idle confirmation. A finished run grants no execution rights.
        let workers = rows!(
            self,
            "WITH released AS (
            UPDATE app.cli_team_workers w SET status='stopped',updated_at=$2
            WHERE w.wid=app.current_wid() AND w.run_id=$1 AND w.status IN ('active','starting')
              AND NOT EXISTS(SELECT FROM app.cli_team_worker_pool p
                WHERE (p.wid,p.session_key,p.source_worker_id)=(w.wid,w.session_key,w.id)
                  AND p.state<>'disabled')
            RETURNING id,run_id,session_key)
            SELECT to_jsonb(w) FROM released w WHERE session_key IS NOT NULL
            UNION ALL
            SELECT jsonb_build_object('id',w.id,'run_id',w.run_id,'session_key',w.session_key)
            FROM app.cli_team_workers w WHERE w.wid=app.current_wid() AND w.run_id=$1
            AND w.status='failed' AND w.session_key IS NOT NULL",
            run,
            now
        );
        for worker in workers {
            self.team_stop_process(cipher, &worker, now).await?;
        }
        Ok(())
    }

    pub(super) async fn team_stop_process(
        &mut self,
        cipher: &WorkspaceCipher,
        w: &V,
        now: i64,
    ) -> Result<()> {
        self.team_stop_process_with_force(cipher, w, now, false, None)
            .await
    }

    pub(super) async fn team_stop_process_with_force(
        &mut self,
        cipher: &WorkspaceCipher,
        w: &V,
        now: i64,
        force: bool,
        facts: Option<&Snapshot>,
    ) -> Result<()> {
        let Some(key) = w["session_key"].as_str().filter(|k| !k.is_empty()) else {
            return Ok(());
        };
        let worker = s(w, "id");
        // Never allow pending supervision to wake a worker that is being stopped.
        self.cli_cancel_supervision(key, "stopped", now).await?;
        if force {
            let state = one!(
                self,
                "SELECT jsonb_build_object(
                    'inflight', EXISTS(
                        SELECT FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key)
                        WHERE e.wid=app.current_wid() AND e.worker_id=$1 AND e.operation='stop'
                          AND (o.state IN ('claimed','sending')
                               OR (o.state='unknown' AND e.lookup_attempts=0)
                               OR (o.state='ready' AND o.payload_ref='force-stop:'||split_part(o.payload_ref,':',2)||':'||$1))
                    ),
                    'confirmed', EXISTS(
                        SELECT FROM app.outbox o
                        WHERE o.wid=app.current_wid() AND o.kind='cli.team' AND o.state='sent'
                          AND (o.payload_ref='stop:'||$1
                               OR o.payload_ref='stop-retry:'||split_part(o.payload_ref,':',2)||':'||$1
                               OR o.payload_ref='force-stop:'||split_part(o.payload_ref,':',2)||':'||$1)
                    ),
                    'last_stop_at', (
                        SELECT max(coalesce(op.finished_at, op.created_at))
                        FROM app.cli_team_deliveries d
                        JOIN app.cli_agent_ops op ON (op.wid,op.id)=(d.wid,d.op_id)
                        WHERE d.wid=app.current_wid() AND d.operation='stop'
                          AND (d.source='stop:'||$1
                               OR d.source='stop-retry:'||split_part(d.source,':',2)||':'||$1
                               OR d.source='force-stop:'||split_part(d.source,':',2)||':'||$1)
                          AND op.session_key=$2 AND op.op='stop_session' AND op.status='succeeded'
                    ),
                    'db_state', (
                        SELECT state FROM app.cli_agent_sessions
                        WHERE wid=app.current_wid() AND key=$2
                    ),
                    'next_seq', (
                        SELECT count(*)::bigint + 1 FROM app.outbox o
                        WHERE o.wid=app.current_wid() AND o.kind='cli.team'
                          AND o.payload_ref='force-stop:'||split_part(o.payload_ref,':',2)||':'||$1
                    ),
                    'session', (
                        SELECT jsonb_build_array(first_seen_at,account_id) FROM app.cli_agent_sessions
                        WHERE wid=app.current_wid() AND key=$2
                    )
                )",
                worker,
                key
            );
            if state["inflight"] == true {
                if exec!(
                    self,
                    "UPDATE app.cli_team_effects e SET due_ms=0,retry_device=NULL
                     FROM app.outbox o WHERE e.wid=app.current_wid() AND e.worker_id=$1
                     AND e.operation='stop' AND (o.wid,o.effect_key)=(e.wid,e.effect_key)
                     AND o.state='ready' AND e.due_ms>$2",
                    worker,
                    now
                ) > 0
                {
                    self.notify_on_commit(TOPIC);
                }
                return Ok(());
            }
            if state["confirmed"] == true {
                let live_active = facts
                    .and_then(|f| f.sessions.get(key))
                    .is_some_and(|v| matches!(s(v, "state"), "running" | "waiting") || v["busy"] == true);
                let db_active = matches!(s(&state, "db_state"), "running" | "waiting");
                let newer_activity = state["last_stop_at"].as_i64().is_some_and(|at| at >= 0)
                    && one!(
                        self,
                        "SELECT to_jsonb(EXISTS(
                            SELECT FROM app.cli_agent_ops
                            WHERE wid=app.current_wid() AND session_key=$1
                              AND op IN ('start','continue','send','steer')
                              AND created_at>$2
                        ))",
                        key,
                        state["last_stop_at"].as_i64().unwrap_or(0)
                    ) == true;
                if !live_active && !db_active && !newer_activity {
                    return Ok(());
                }
            }
            // Cancel any unsubmitted gentle stop and drop superseded unknown stops
            // (already looked up at least once) before issuing a new force stop.
            exec!(
                self,
                "WITH stale AS (
                    UPDATE app.outbox o SET state='cancelled',claim_until=NULL
                    FROM app.cli_team_effects e
                    WHERE o.wid=app.current_wid() AND (e.wid,e.effect_key)=(o.wid,o.effect_key)
                      AND e.worker_id=$1 AND e.operation='stop' AND o.state='ready'
                    RETURNING o.effect_key
                 )
                 DELETE FROM app.cli_team_effects e USING stale s
                 WHERE e.wid=app.current_wid() AND e.effect_key=s.effect_key",
                worker
            );
            exec!(
                self,
                "DELETE FROM app.cli_team_effects e USING app.outbox o
                 WHERE e.wid=app.current_wid() AND (o.wid,o.effect_key)=(e.wid,e.effect_key)
                   AND e.worker_id=$1 AND e.operation='stop'
                   AND o.state='unknown' AND e.lookup_attempts>0",
                worker
            );
            let seq = state["next_seq"].as_u64().unwrap_or(1).max(1);
            let id = force_stop_id(worker, seq);
            let op = json!({
                "op": "stop",
                "id": id,
                "workerId": worker,
                "runId": w["run_id"],
                "sessionKey": key,
                "force": true,
                "forceStopSeq": seq,
                "withdrawTeamOutbox": true,
                "retireAt": now,
                "retireSession": state["session"],
            });
            return self.team_stage(cipher, op, now).await;
        }
        let id = stop_id(worker, 0);
        let effect = EffectKey::new(TOPIC, &id, "stop", 0)?;
        // The terminal outbox row outlives the encrypted envelope. Recreating
        // just that envelope would leave it permanently unclaimable.
        let saved = one!(self, "SELECT jsonb_build_object(
            'state',(SELECT state FROM app.outbox WHERE wid=app.current_wid() AND effect_key=$1),
            'session',(SELECT jsonb_build_array(first_seen_at,account_id) FROM app.cli_agent_sessions
                WHERE wid=app.current_wid() AND key=$2))",effect.as_str(),key);
        let mut op = json!({
            "op":"stop","id":id,"workerId":worker,"runId":w["run_id"],
            "sessionKey":key,"withdrawTeamOutbox":true,"retireAt":now,
            "retireSession":saved["session"]
        });
        if !saved["state"].is_null() {
            // Repeating stop may wake a delayed, unsubmitted attempt. A
            // sending/unknown attempt is exclusively owned by reconciliation.
            if exec!(
                self,
                "UPDATE app.cli_team_effects e SET due_ms=0,retry_device=NULL
                FROM app.outbox o WHERE e.wid=app.current_wid() AND e.worker_id=$1
                AND e.operation='stop' AND (o.wid,o.effect_key)=(e.wid,e.effect_key)
                AND o.state='ready' AND e.due_ms>$2",
                worker,
                now
            ) > 0
            {
                self.notify_on_commit(TOPIC);
            }
            // An older Core could finish the original stop as failed without
            // staging a retry. Recover only a proven busy refusal, never an
            // ambiguous result or an exhausted retry sequence.
            if saved["state"] == "failed" {
                let first = EffectKey::new(TOPIC, &stop_id(worker, 1), "stop", 0)?;
                let at = one!(
                    self,
                    "SELECT to_jsonb(o.created_at) FROM app.cli_team_deliveries d
                    JOIN app.cli_agent_ops o ON (o.wid,o.id)=(d.wid,d.op_id)
                    WHERE d.wid=app.current_wid() AND d.operation='stop' AND d.source=$1
                    AND d.identity_json->>'key'=$2 AND o.session_key=$2 AND o.op='stop_session'
                    AND o.status='failed' AND o.error_code='busy'
                    AND NOT EXISTS(SELECT FROM app.outbox WHERE wid=d.wid AND effect_key=$3)",
                    &id,
                    key,
                    first.as_str()
                );
                if at.is_i64() {
                    op["retireAt"] = at;
                    let _ = self.team_retry_worker_stop(cipher, &op, now).await?;
                }
            }
            return Ok(());
        }
        self.team_stage(cipher, op, now).await
    }

    // A busy device receipt is final for *that* command ID. Keep its immutable
    // evidence and give the next attempt a distinct deterministic source.
    pub(super) async fn team_retry_worker_stop(
        &mut self,
        cipher: &WorkspaceCipher,
        op: &V,
        now: i64,
    ) -> Result<bool> {
        let retry = op["stopRetry"].as_u64().unwrap_or(0);
        if retry >= MAX_RETRIES {
            return Ok(false);
        }
        let id = if worker_stop(op) {
            let worker = s(op, "workerId");
            if one!(
                self,
                "SELECT to_jsonb(EXISTS(
                    SELECT FROM app.outbox o
                    WHERE o.wid=app.current_wid() AND o.kind='cli.team'
                      AND o.payload_ref='force-stop:'||split_part(o.payload_ref,':',2)||':'||$1
                ))",
                worker
            ) == true
            {
                return Ok(false);
            }
            stop_id(worker, retry + 1)
        } else if let Some(dispatch) = late_start(op) {
            format!("late-retry:{}:{dispatch}", retry + 1)
        } else {
            return Ok(false);
        };
        let mut next = op.clone();
        next["id"] = id.into();
        next["stopRetry"] = (retry + 1).into();
        // The public outbox and its device source are immutable. Only the
        // team envelope needs a delay so it can also be woken by a new stop.
        let key = EffectKey::new(TOPIC, s(&next, "id"), "stop", 0)?;
        self.team_stage(cipher, next, now).await?;
        exec!(
            self,
            "UPDATE app.cli_team_effects SET due_ms=$2 WHERE wid=app.current_wid() AND effect_key=$1",
            key.as_str(),
            now + (1000_i64 << retry)
        );
        Ok(true)
    }

    /// Surface unconfirmed / failed worker stops in `stop_json` so the UI and
    /// `nex status` never show a clean "已停止" when the device did not confirm exit.
    pub(super) async fn team_worker_stop_settled(
        &mut self,
        op: &V,
        reply: &V,
        ok: bool,
        uncertain: bool,
        retried: bool,
        now: i64,
    ) -> Result<()> {
        if !(worker_stop(op) || force_worker_stop(op)) {
            return Ok(());
        }
        let worker = s(op, "workerId");
        if worker.is_empty() {
            return Ok(());
        }
        let seq = op["forceStopSeq"].as_i64().unwrap_or(0);
        if one!(
            self,
            "SELECT to_jsonb(EXISTS(
                SELECT FROM app.outbox o
                WHERE o.wid=app.current_wid() AND o.kind='cli.team'
                  AND o.payload_ref='force-stop:'||split_part(o.payload_ref,':',2)||':'||$1
                  AND split_part(o.payload_ref,':',2) ~ '^[0-9]+$'
                  AND split_part(o.payload_ref,':',2)::bigint > $2
            ))",
            worker,
            seq
        ) == true
        {
            return Ok(());
        }
        if ok && !uncertain {
            exec!(
                self,
                "UPDATE app.cli_team_workers SET stop_json=NULL,updated_at=$2
                 WHERE wid=app.current_wid() AND id=$1
                   AND stop_json IS NOT NULL AND stop_json->>'text' LIKE '停止未确认%'",
                worker,
                now
            );
            return Ok(());
        }
        if retried {
            return Ok(());
        }
        let msg = if uncertain {
            "停止未确认：等待设备确认退出".to_owned()
        } else {
            match s(reply, "code") {
                "device_offline" => "停止未确认：设备离线，进程可能仍在运行".to_owned(),
                "busy" => "停止未确认：会话正忙，请重试停止".to_owned(),
                _ => match reply["error"].as_str().map(str::trim).filter(|v| !v.is_empty()) {
                    Some(err) => format!("停止未确认：{}", summary::clip(err, 90)),
                    None => "停止未确认：设备未确认退出，进程可能仍在运行".to_owned(),
                },
            }
        };
        let stop_json = json!({
            "kind": "crashed",
            "text": summary::clip(&msg, 120),
        });
        exec!(
            self,
            "UPDATE app.cli_team_workers SET stop_json=$2,updated_at=$3
             WHERE wid=app.current_wid() AND id=$1
               AND status IN ('stopped','failed') AND review_replaced_by IS NULL",
            worker,
            &stop_json,
            now
        );
        Ok(())
    }

    /// Clear "停止未确认" hints once the live snapshot confirms the worker's
    /// session has stopped.
    pub(super) async fn team_clear_confirmed_stops(
        &mut self,
        facts: &Snapshot,
        run: &str,
        now: i64,
    ) -> Result<bool> {
        if !facts.synced {
            return Ok(false);
        }
        let rows = rows!(
            self,
            "SELECT jsonb_build_object('id',w.id,'device_id',w.device_id,'session_key',w.session_key)
             FROM app.cli_team_workers w
             WHERE w.wid=app.current_wid() AND w.run_id=$1
               AND w.status IN ('stopped','failed')
               AND w.session_key IS NOT NULL
               AND w.stop_json IS NOT NULL
               AND w.stop_json->>'text' LIKE '停止未确认%'
             LIMIT 20",
            run
        );
        let mut changed = false;
        for w in rows {
            let key = s(&w, "session_key");
            let device_ready = facts.devices.iter().any(|d| {
                d["id"] == w["device_id"]
                    && d["online"] == true
                    && d["syncing"] != true
                    && d["sessionsSynced"] != false
            });
            if !device_ready {
                continue;
            }
            let stopped = facts.sessions.get(key).is_some_and(|session| {
                session["online"] == true
                    && session["synced"] == true
                    && session["state"] == "stopped"
            });
            if stopped {
                changed |= exec!(
                    self,
                    "UPDATE app.cli_team_workers SET stop_json=NULL,updated_at=$2
                     WHERE wid=app.current_wid() AND id=$1
                       AND stop_json IS NOT NULL AND stop_json->>'text' LIKE '停止未确认%'",
                    s(&w, "id"),
                    now
                ) > 0;
            }
        }
        Ok(changed)
    }

    /// No device operation has been reserved at this point. Sleep on the
    /// existing envelope, keeping both its identity and the command budget.
    pub(super) async fn team_wait_for_idle(
        &mut self,
        attempt: &Attempt,
        op: &V,
        facts: &Snapshot,
    ) -> Result<bool> {
        let key = s(op, "sessionKey");
        let Some((device, _)) = key.split_once(':') else {
            return Ok(false);
        };
        let offline = !facts
            .devices
            .iter()
            .any(|d| d["id"] == device && d["online"] == true && d["syncing"] == false);
        let busy = facts
            .sessions
            .get(key)
            .is_some_and(|v| matches!(s(v, "state"), "running" | "waiting") || v["busy"] == true);
        if !offline && !busy {
            return Ok(false);
        }
        let now = self.team_time().await?;
        let delay: i64 = sqlx::query_scalar(
            "UPDATE app.outbox SET state='ready',
            claim_until=NULL,claim_epoch=NULL,attempt_id=NULL
            WHERE wid=app.current_wid() AND effect_key=$1 AND attempt_id=$2
            AND state='sending' AND claim_epoch=$3
            RETURNING 1000::bigint << least(attempts-1,6)",
        )
        .bind(attempt.key.as_str())
        .bind(attempt.attempt_id)
        .bind(i64::try_from(self.fence().epoch()).map_err(|_| CoreError::Invalid)?)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        exec!(
            self,
            "UPDATE app.cli_team_effects SET due_ms=$2,retry_device=$3
            WHERE wid=app.current_wid() AND effect_key=$1",
            attempt.key.as_str(),
            if offline { i64::MAX } else { now + delay },
            offline.then_some(device)
        );
        Ok(true)
    }
}

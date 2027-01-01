//! The socket reader has already advanced D25's durable dedup watermark.
//! Persist the ten-second grace period here. Only the normal sweep may emit
//! a nudge, once the same worker is idle on a reconciled device.
use super::*;
use core_domain::domains::teams::stop;

const NUDGE: &str = "[NexAgent] Your turn ended without a report. If the task is done, run nex report; if you need the lead, run nex ask; if you are blocked, run nex escalate.";

impl PgWrite {
    async fn team_fail_with_stop(
        &mut self,
        cipher: &WorkspaceCipher,
        w: &V,
        assignment: &str,
        reason_json: &V,
        now: i64,
    ) -> Result<()> {
        let run = s(w, "run_id");
        let worker = s(w, "id");
        let name = s(w, "name");
        let gate = self.team_gate(worker).await?;
        let display = stop::display(reason_json);
        let lead_line = format!("{name} 停下：{display}。未提交的改动还在。");
        exec!(
            self,
            "UPDATE app.cli_team_workers SET stop_json=$2,status='failed',updated_at=$3 WHERE wid=app.current_wid() AND id=$1",
            worker,
            reason_json,
            now
        );
        exec!(
            self,
            "UPDATE app.cli_team_dispatches SET status='failed',nudge_due=NULL,settled_at=$2,updated_at=$2 WHERE wid=app.current_wid() AND id=$1 AND status IN ('starting','running','unknown')",
            assignment,
            now
        );
        if !gate.is_null() && !matches!(s(&gate, "phase"), "accepted" | "cancelled" | "failed") {
            // Keep review gate open in needs_decision so lead/user can hand off
            // without losing the round or retiring the peer.
            self.team_review_error(cipher, &gate, &lead_line, now)
                .await?;
        } else {
            exec!(
                self,
                "UPDATE app.cli_team_tasks SET status='failed',updated_at=$2 WHERE wid=app.current_wid() AND worker_id=$1 AND status IN ('waiting','ready','running')",
                worker,
                now
            );
            self.team_close_scope(closure::Scope::Worker(run, worker), now)
                .await?;
            self.team_release_run(cipher, run, Some(worker), now)
                .await?;
            exec!(
                self,
                "UPDATE app.cli_team_mail SET status='read',read_at=coalesce(read_at,$3),hold_reason='cancelled' WHERE wid=app.current_wid() AND run_id=$1 AND recipient=$2 AND status IN ('pending','queued','held')",
                run,
                format!("worker:{worker}"),
                now
            );
            self.team_notice(cipher, run, &lead_line, now).await?;
        }
        Ok(())
    }

    pub async fn team_turn(
        &mut self,
        cipher: &WorkspaceCipher,
        key: &str,
        event: &V,
    ) -> Result<()> {
        let turn = event["turn"].as_i64().ok_or(CoreError::Invalid)?;
        let end = event["endedAt"].as_i64().ok_or(CoreError::Invalid)?;
        // End timestamps are from the device. Use server reception time
        // for dispatch age and grace periods, and the device tuple for dedup.
        let now = self.team_time().await?;
        if !self.team_session_available(key).await? {
            return Ok(());
        }
        // Device time, turn numbers and the connection can all survive a
        // rebind. A turn for a resumed seat must prove its own launch.
        let binding = event.get("teamBindingId");
        if binding.is_none() {
            self.team_queue_bot_result(key, turn, end, now).await?;
        } else if !binding.is_some_and(V::is_string) {
            return Ok(());
        }
        let candidates=rows!(self,"SELECT to_jsonb(w)||jsonb_build_object('run_status',r.status,'assignment',d.id)
            FROM app.cli_team_workers w JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
            JOIN app.cli_turn_end e ON (e.wid,e.session_key)=(w.wid,w.session_key)
            JOIN LATERAL (SELECT * FROM app.cli_team_dispatches x WHERE (x.wid,x.worker_id)=(w.wid,w.id)
                ORDER BY x.created_at DESC,x.legacy_seq DESC LIMIT 1) d ON true
            WHERE w.wid=app.current_wid() AND w.session_key=$1 AND e.turn=$2 AND e.ended_at=$3
              AND r.status IN ('active','paused') AND w.status='active' AND NOT w.parked AND w.review_replaced_by IS NULL AND d.status='running'
              AND w.binding_id IS NOT DISTINCT FROM $5::text
              AND (w.binding_id IS NULL OR EXISTS(SELECT FROM app.cli_team_worker_pool p
                WHERE (p.wid,p.reserved_worker_id)=(w.wid,w.id) AND p.checkpoint_at<e.ended_at))
              AND (d.last_action_turn IS NULL OR d.last_action_turn<$2)
              AND d.created_at <= coalesce((SELECT a.turn_ended_at FROM app.cli_session_attention a
                WHERE (a.wid,a.session_key)=(e.wid,e.session_key) AND a.turn_device_ended_at=e.ended_at),$4)
              LIMIT 2",key,turn,end,now,binding.and_then(V::as_str));
        let [w] = candidates.as_slice() else {
            return Ok(());
        };
        let run = s(w, "run_id");
        let worker = s(w, "id");
        let assignment = s(w, "assignment");
        if !self.team_seat_owns_key(run, worker, key).await? {
            return Ok(());
        }

        // Inspect error on the event itself (including mid-turn quota errors even if reason=="end"),
        // plus any matching attention turn_error recorded for this turn end.
        let mut error = s(event, "error").to_owned();
        if error.is_empty() {
            let attn = one!(
                self,
                "SELECT to_jsonb(turn_error) FROM app.cli_session_attention
                 WHERE wid=app.current_wid() AND session_key=$1 AND turn_device_ended_at=$2 AND turn_error IS NOT NULL",
                key,
                end
            );
            if let Some(msg) = attn.as_str() {
                error = msg.to_owned();
            }
        }
        let is_error_reason = event["reason"] == "error";
        let classified = stop::classify(&error, now, is_error_reason, false);

        if let Some(reason_json) = &classified {
            match s(reason_json, "kind") {
                "quota" | "auth" => {
                    // Quota and auth never nudge: immediately fail worker, put open gate
                    // into needs_decision, and notify lead with reason as first sentence.
                    self.team_fail_with_stop(cipher, w, assignment, reason_json, now)
                        .await?;
                    return self.team_changed(now).await;
                }
                "network" | "crashed" => {
                    // Preserve network/crashed stop_json while letting existing backoff /
                    // single-nudge recovery run; if recovery fails, this reason is retained
                    // and never overwritten by no_report.
                    exec!(
                        self,
                        "UPDATE app.cli_team_workers SET stop_json=$2,updated_at=$3 WHERE wid=app.current_wid() AND id=$1",
                        worker,
                        reason_json,
                        now
                    );
                }
                _ => {}
            }
        } else if w["stop_json"].is_object()
            && matches!(s(&w["stop_json"], "kind"), "quota" | "auth")
        {
            // Mid-turn quota/auth previously observed in this assignment followed by normal end:
            // preserve that quota/auth classification rather than treating as no_report.
            let saved = w["stop_json"].clone();
            self.team_fail_with_stop(cipher, w, assignment, &saved, now)
                .await?;
            return self.team_changed(now).await;
        }

        if w["run_status"] == "active" {
            exec!(self,"UPDATE app.cli_team_dispatches d SET pending_end_turn=$2,pending_end_at=$3,nudge_due=$4
                WHERE wid=app.current_wid() AND id=$1 AND NOT EXISTS(SELECT FROM app.cli_agent_requests q
                    WHERE q.wid=d.wid AND q.session_key=$5 AND q.status='pending')",
                    assignment,turn,end,now+10_000,key);
            exec!(
                self,
                "UPDATE app.cli_team_runs SET next_check=least(next_check,$2) WHERE wid=app.current_wid() AND id=$1",
                run,
                now + 10_000
            );
        }
        Ok(())
    }

    pub(super) async fn team_resume_turn(
        &mut self,
        cipher: &WorkspaceCipher,
        w: &V,
        session: &V,
        now: i64,
    ) -> Result<bool> {
        let key = s(w, "session_key");
        let run = s(w, "run_id");
        let worker = s(w, "id");
        if session["state"] != "idle"
            || session["online"] != true
            || session["synced"] != true
            || session["teamBindingId"] != w["binding_id"]
            || session["hidden"] == true
            || session["archived"] == true
            || !session["pendingRequest"].is_null()
            || !self.team_session_available(key).await?
        {
            return Ok(false);
        }
        let Some(turn) = session["turn"].as_i64() else {
            return Ok(false);
        };
        let d=one!(self,"SELECT to_jsonb(d) FROM app.cli_team_dispatches d
            JOIN app.cli_turn_end e ON e.wid=d.wid AND e.session_key=$2
            WHERE d.wid=app.current_wid() AND d.worker_id=$1 AND d.status='running'
              AND d.nudge_due<=$3 AND d.pending_end_turn=$4 AND (e.turn,e.ended_at)=(d.pending_end_turn,d.pending_end_at)
              AND (d.last_action_turn IS NULL OR d.last_action_turn<$4)
              AND NOT EXISTS(SELECT FROM app.cli_agent_requests q WHERE q.wid=d.wid AND q.session_key=$2 AND q.status='pending')
              AND NOT EXISTS(SELECT FROM app.cli_team_dispatches x WHERE (x.wid,x.worker_id)=(d.wid,d.worker_id)
                 AND (x.created_at,x.legacy_seq)>(d.created_at,d.legacy_seq))
              FOR UPDATE OF d",worker,key,now,turn);
        if d.is_null()
            || !self.team_seat_owns_key(run, worker, key).await?
            || (w["binding_id"].is_string()
                && !self
                    .cli_current_team_launch(key, s(w, "binding_id"), d["pending_end_at"].as_i64())
                    .await?)
        {
            return Ok(false);
        }
        let gate = self.team_gate(worker).await?;
        if !gate.is_null() && (!gate["action"].is_null() || one!(self,"SELECT to_jsonb(true) FROM app.cli_team_mail
            WHERE wid=app.current_wid() AND run_id=$1 AND recipient=$2 AND status IN ('queued','pending','held') LIMIT 1",run,format!("worker:{worker}"))==true){
            return Ok(false)
        }
        let assignment = s(&d, "id");
        exec!(
            self,
            "UPDATE app.cli_team_dispatches SET nudge_due=NULL WHERE wid=app.current_wid() AND id=$1",
            assignment
        );
        if let Some(nudged) = d["nudged_turn"].as_i64() {
            if nudged < 0 || nudged >= turn {
                return Ok(false);
            }
            exec!(
                self,
                "UPDATE app.cli_team_dispatches SET nudged_turn=-1,updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
                assignment,
                now
            );
            // Retain previously captured network/crashed stop_json rather than overwriting with no_report.
            let stop_json = if w["stop_json"].is_object()
                && !matches!(s(&w["stop_json"], "kind"), "" | "no_report")
            {
                w["stop_json"].clone()
            } else {
                stop::classify("", now, false, true).unwrap_or_else(|| json!({"kind":"no_report","text":"停下后没有汇报"}))
            };
            let display = stop::display(&stop_json);
            if !gate.is_null() {
                exec!(
                    self,
                    "UPDATE app.cli_team_workers SET stop_json=$2,status='failed',updated_at=$3 WHERE wid=app.current_wid() AND id=$1",
                    worker,
                    &stop_json,
                    now
                );
                let reason = if s(&stop_json, "kind") == "no_report" {
                    "催促后仍未收到有效汇报".to_owned()
                } else {
                    format!("{} 停下：{display}。未提交的改动还在。", s(w, "name"))
                };
                self.team_review_error(cipher, &gate, &reason, now).await?;
            } else {
                let name = s(w, "name");
                exec!(
                    self,
                    "UPDATE app.cli_team_workers SET stop_json=$2,status='failed',updated_at=$3 WHERE wid=app.current_wid() AND id=$1",
                    worker,
                    &stop_json,
                    now
                );
                exec!(
                    self,
                    "UPDATE app.cli_team_dispatches SET status='failed',settled_at=$2,updated_at=$2 WHERE wid=app.current_wid() AND id=$1",
                    assignment,
                    now
                );
                let body = if s(&stop_json, "kind") == "no_report" {
                    format!("工人 {name} 经过催促后仍未汇报。请运行 nex read {name} 查看详情。")
                } else {
                    format!("{name} 停下：{display}。未提交的改动还在。")
                };
                self.team_mail(
                    cipher,
                    run,
                    json!({
                        "sender": "nex",
                        "recipient": "lead",
                        "type": "escalation",
                        "subject": format!("{name} 停下：{display}"),
                        "body": body,
                        "payload": {"cardKind": "escalation", "workerName": name, "sourceSessionKey": key}
                    }),
                    now,
                )
                .await?;
            }
        } else {
            exec!(
                self,
                "UPDATE app.cli_team_dispatches SET nudged_turn=$2,updated_at=$3 WHERE wid=app.current_wid() AND id=$1",
                assignment,
                turn,
                now
            );
            let body = if gate.is_null() {
                NUDGE.to_owned()
            } else {
                format!("{NUDGE} Include --assignment {assignment} in your review report.")
            };
            self.team_mail(
                cipher,
                run,
                json!({
                    "sender": "nex",
                    "recipient": format!("worker:{worker}"),
                    "type": "notice",
                    "subject": "请汇报任务结果",
                    "body": body,
                    "payload": {"cardKind": "nudge", "workerName": w["name"], "assignmentId": assignment}
                }),
                now,
            )
            .await?;
        }
        Ok(true)
    }
}

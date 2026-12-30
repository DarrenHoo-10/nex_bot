//! The socket reader has already advanced D25's durable dedup watermark.
//! Persist the ten-second grace period here. Only the normal sweep may emit
//! a nudge, once the same worker is idle on a reconciled device.
use super::*;
use core_domain::domains::cli_sessions::supervision;

const NUDGE: &str = "[NexAgent] Your turn ended without a report. If the task is done, run nex report; if you need the lead, run nex ask; if you are blocked, run nex escalate.";

fn stop_reason(error: &str, no_report: bool, now: i64) -> V {
    let lower = error.to_lowercase();
    if no_report { return json!({"kind":"no_report","text":"停下后没有汇报"}); }
    if supervision::usage_limit(error) || lower.contains("quota") || lower.contains("credit") || error.contains("额度") {
        let reset = regex::Regex::new(r"(?i)(\d+)\s*([hms])").ok().and_then(|re| {
            let delta = re.captures_iter(error).fold(0_i64, |total, capture| {
                let value = capture.get(1).and_then(|v| v.as_str().parse::<i64>().ok()).unwrap_or(0);
                total + match capture.get(2).map(|v| v.as_str().to_ascii_lowercase()).as_deref() {
                    Some("h") => value * 3600,
                    Some("m") => value * 60,
                    Some("s") => value,
                    _ => 0,
                }
            }) * 1000;
            (delta > 0 && delta <= 7 * 86400000).then_some(now + delta)
        });
        return compact(json!({"kind":"quota","text":"额度用完","resetsAt":reset}));
    }
    if lower.contains("401") || lower.contains("403") || lower.contains("auth") || lower.contains("api key") || error.contains("密钥") || error.contains("权限") {
        return json!({"kind":"auth","text":"登录失效"});
    }
    if lower.contains("timeout") || lower.contains("connection") || lower.contains("network") || lower.contains("econn") {
        return json!({"kind":"network","text":"网络连接中断"});
    }
    json!({"kind":"crashed","text":"会话异常退出"})
}

fn stop_display(reason: &V) -> String {
    let text = s(reason, "text");
    if let Some(at) = reason["resetsAt"].as_i64() {
        let minutes = (at.div_euclid(60000)).rem_euclid(1440);
        return format!("{text}，约 {:02}:{:02} 恢复", minutes / 60, minutes % 60);
    }
    text.to_owned()
}

impl PgWrite {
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
        self.team_queue_bot_result(key, turn, end, now).await?;
        let candidates=rows!(self,"SELECT to_jsonb(w)||jsonb_build_object('run_status',r.status,'assignment',d.id)
            FROM app.cli_team_workers w JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
            JOIN app.cli_turn_end e ON (e.wid,e.session_key)=(w.wid,w.session_key)
            JOIN LATERAL (SELECT * FROM app.cli_team_dispatches x WHERE (x.wid,x.worker_id)=(w.wid,w.id)
                ORDER BY x.created_at DESC,x.legacy_seq DESC LIMIT 1) d ON true
            WHERE w.wid=app.current_wid() AND w.session_key=$1 AND e.turn=$2 AND e.ended_at=$3
              AND r.status IN ('active','paused') AND w.status='active' AND d.status='running'
              AND (d.last_action_turn IS NULL OR d.last_action_turn<$2)
              AND d.created_at <= coalesce((SELECT a.turn_ended_at FROM app.cli_session_attention a
                WHERE (a.wid,a.session_key)=(e.wid,e.session_key) AND a.turn_device_ended_at=e.ended_at),$4)
              LIMIT 2",key,turn,end,now);
        let [w] = candidates.as_slice() else {
            return Ok(());
        };
        let run = s(w, "run_id");

        let error = s(event, "error");
        if event["reason"] == "error" && supervision::backoff(error, 1).is_none() {
            let gate = self.team_gate(s(w, "id")).await?;
            let reason_json = stop_reason(error, false, now);
            let reason = format!("{}。未提交的改动还在。", stop_display(&reason_json));
            exec!(self,"UPDATE app.cli_team_workers SET stop_json=$2,status='failed',updated_at=$3 WHERE wid=app.current_wid() AND id=$1",s(w,"id"),reason_json,now);
            exec!(self,"UPDATE app.cli_team_dispatches SET status='failed',settled_at=$2,updated_at=$2 WHERE wid=app.current_wid() AND id=$1 AND status IN ('starting','running','unknown')",s(w,"assignment"),now);
            exec!(self,"UPDATE app.cli_team_tasks SET status='failed',updated_at=$2 WHERE wid=app.current_wid() AND worker_id=$1 AND status IN ('waiting','ready','running')",s(w,"id"),now);
            if !gate.is_null() && !matches!(s(&gate, "phase"), "accepted" | "cancelled" | "failed")
            {
                self.team_review_error(cipher, &gate, &reason, now).await?;
            } else {
                self.team_retire_as(cipher, w, now, true).await?;
                self.team_notice(cipher, run, &format!("{} 停下：{reason}", s(w, "name")), now)
                    .await?;
            }
            return self.team_changed(now).await;
        }
        if w["run_status"] == "active" {
            exec!(self,"UPDATE app.cli_team_dispatches d SET pending_end_turn=$2,pending_end_at=$3,nudge_due=$4
                WHERE wid=app.current_wid() AND id=$1 AND NOT EXISTS(SELECT FROM app.cli_agent_requests q
                    WHERE q.wid=d.wid AND q.session_key=$5 AND q.status='pending')",
                    s(w,"assignment"),turn,end,now+10_000,key);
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
        if d.is_null() {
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
            if !gate.is_null() {
                exec!(self,"UPDATE app.cli_team_workers SET stop_json=$2,status='failed' WHERE wid=app.current_wid() AND id=$1",worker,stop_reason("",true,now));
                self.team_review_error(cipher, &gate, "催促后仍未收到有效汇报", now)
                    .await?;
            } else {
                let name = s(w, "name");
                exec!(self,"UPDATE app.cli_team_workers SET stop_json=$2,status='failed',updated_at=$3 WHERE wid=app.current_wid() AND id=$1",worker,stop_reason("",true,now),now);
                exec!(self,"UPDATE app.cli_team_dispatches SET status='failed',settled_at=$2,updated_at=$2 WHERE wid=app.current_wid() AND id=$1",assignment,now);
                self.team_mail(cipher,run,json!({"sender":"nex","recipient":"lead","type":"escalation",
                    "subject":format!("{name} 停下了但没有汇报"),"body":format!("工人 {name} 经过催促后仍未汇报。请运行 nex read {name} 查看详情。"),
                    "payload":{"cardKind":"escalation","workerName":name,"sourceSessionKey":key}}),now).await?;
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
            self.team_mail(cipher,run,json!({"sender":"nex","recipient":format!("worker:{worker}"),"type":"notice",
                "subject":"请汇报任务结果","body":body,"payload":{"cardKind":"nudge","workerName":w["name"],"assignmentId":assignment}}),now).await?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_stop_reason_keeps_a_bounded_recovery_time() {
        let now = 1_800_000_000_000;
        let reason = stop_reason("quota exceeded, resets in 3h55m19s", false, now);
        assert_eq!(reason["kind"], "quota");
        assert_eq!(reason["resetsAt"], now + (3 * 3600 + 55 * 60 + 19) * 1000);
        assert!(stop_display(&reason).contains("恢复"));
    }

    #[test]
    fn quota_stop_reason_drops_unparseable_or_too_far_reset() {
        let now = 1_800_000_000_000;
        assert!(stop_reason("quota exceeded, resets in 8d", false, now)["resetsAt"].is_null());
        assert_eq!(stop_reason("quota exceeded", false, now)["text"], "额度用完");
    }
}

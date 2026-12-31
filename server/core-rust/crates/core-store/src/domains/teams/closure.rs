//! Business cancellation is not evidence that an external action did not
//! happen. Close the receipt and release capacity, but keep enough information
//! for a late start to be stopped using its actual session key.
use super::*;

pub(super) enum Scope<'a> {
    Run(&'a str),
    Worker(&'a str, &'a str),
    Dispatch(&'a str),
}
impl PgWrite {
    pub(super) async fn team_close_scope(&mut self, scope: Scope<'_>, now: i64) -> Result<()> {
        let actor = match self.context().principal() {
            Principal::User(id) => format!("user:{id}"),
            Principal::Job(id) => format!("job:{id}"),
            Principal::Device(id) => format!("device:{id}"),
            _ => return Err(CoreError::Forbidden),
        };
        let (run, worker, dispatch) = match scope {
            Scope::Run(run) => (Some(run), None, None),
            Scope::Worker(run, worker) => (Some(run), Some(worker), None),
            Scope::Dispatch(id) => (None, None, Some(id)),
        };
        // Legacy imports may have no operation number or encrypted effect yet.
        if let Some(run) = run {
            if worker.is_none() {
                // Parked workers are already stopped and aren't visited by
                // the normal retirement loop when their run is cancelled.
                exec!(self,"UPDATE app.cli_team_worker_pool p SET state='disabled',removed=true,updated_at=$2
                    FROM app.cli_team_workers w WHERE (w.wid,w.id)=(p.wid,p.source_worker_id)
                      AND p.wid=app.current_wid() AND w.run_id=$1 AND w.parked AND p.state='available'",
                    run,now);
            }
            exec!(self,"INSERT INTO app.cli_team_closures(wid,kind,object_id,actor,prior_state,reason,closed_at)
 SELECT d.wid,'assignment',d.id,$3,d.status,'结果不明，已关闭',$4 FROM app.cli_team_dispatches d JOIN app.cli_team_workers w ON (d.wid,d.worker_id)=(w.wid,w.id)
 WHERE w.wid=app.current_wid() AND w.run_id=$1 AND ($2::text IS NULL OR w.id=$2) AND d.status='unknown' ON CONFLICT DO NOTHING",run,worker,&actor,now);
            exec!(self,"INSERT INTO app.cli_team_closures(wid,kind,object_id,actor,prior_state,reason,closed_at)
 SELECT wid,'mail',id,$3,status,'结果不明，已关闭',$4 FROM app.cli_team_mail
 WHERE wid=app.current_wid() AND run_id=$1 AND ($2::text IS NULL OR recipient='worker:'||$2) AND (status='queued' OR hold_reason='uncertain') ON CONFLICT DO NOTHING",run,worker,&actor,now);
        }
        let effects=rows!(self,"SELECT (to_jsonb(e)-'payload')||jsonb_build_object('state',o.state)
 FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key)
 WHERE e.wid=app.current_wid() AND e.operation IN ('start','wake-start','send','approve','bot-send') AND o.state IN ('ready','claimed','sending','unknown')
 AND ((e.run_id=$1 AND ($2::text IS NULL OR e.worker_id=$2)) OR e.bot_dispatch_id=$3)
 AND NOT EXISTS (SELECT FROM app.cli_team_closures x WHERE x.wid=e.wid AND x.kind='effect' AND x.object_id=e.effect_key)
 ORDER BY e.effect_key FOR UPDATE OF e,o",run,worker,dispatch);
        for e in effects {
            let key = s(&e, "effect_key");
            let prior = s(&e, "state");
            // A ready lookup describes an older, possibly completed action.
            let pending = matches!(prior, "ready" | "claimed") && e["lookup_only"] == false;
            let reason = if pending {
                "操作发出前已取消"
            } else {
                "结果不明，已关闭"
            };
            exec!(
                self,
                "INSERT INTO app.cli_team_closures(wid,kind,object_id,actor,prior_state,reason,closed_at) VALUES(app.current_wid(),'effect',$1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
                key,
                &actor,
                prior,
                reason,
                now
            );
            if pending {
                // Only an unissued envelope proves there is no launch to
                // reconcile. Explicit cancellation revokes its reservation.
                if matches!(s(&e, "operation"), "start" | "wake-start") {
                    exec!(
                        self,
                        "UPDATE app.cli_team_worker_pool SET state='disabled',
                        removed=true,reserved_worker_id=NULL,updated_at=$2
                        WHERE wid=app.current_wid() AND reserved_worker_id=$1 AND state='reserved'",
                        e["worker_id"].as_str(),
                        now
                    );
                }
                exec!(
                    self,
                    "UPDATE app.outbox SET state='cancelled',claim_until=NULL WHERE wid=app.current_wid() AND effect_key=$1 AND state IN ('ready','claimed')",
                    key
                );
                exec!(
                    self,
                    "DELETE FROM app.cli_team_effects WHERE wid=app.current_wid() AND effect_key=$1",
                    key
                );
            } else {
                exec!(
                    self,
                    "UPDATE app.cli_team_effects SET due_ms=9223372036854775807,lookup_attempts=8 WHERE wid=app.current_wid() AND effect_key=$1",
                    key
                );
            }
            if e["request_id"].is_string() {
                exec!(
                    self,
                    "UPDATE app.cli_team_call_receipts SET status='done',result_json=$4,updated_at=$5 WHERE wid=app.current_wid() AND caller_key=$1 AND command=$2 AND request_id=$3 AND status IN ('unknown','in_progress')",
                    s(&e, "caller_key"),
                    s(&e, "command"),
                    s(&e, "request_id"),
                    json!({"ok":false,"status":"closed","error":reason}).to_string(),
                    now
                );
            }
        }
        Ok(())
    }
}
impl PgWrite {
    /// The outbox guard does not permit claimed -> failed. A local envelope
    /// that never reached sending can be cancelled. A damaged lookup record
    /// cannot tell us anything about an earlier external attempt.
    pub(super) async fn team_corrupt_effect(
        &mut self,
        cipher: &WorkspaceCipher,
        key: &EffectKey,
        attempt: Option<&Attempt>,
        now: i64,
    ) -> Result<()> {
        let key = key.as_str();
        let e = one!(
            self,
            "SELECT (to_jsonb(e)-'payload')||jsonb_build_object('source',o.payload_ref) FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key) WHERE e.wid=app.current_wid() AND e.effect_key=$1",
            key
        );
        if let Some(a) = attempt {
            exec!(
                self,
                "UPDATE app.outbox SET state='cancelled',claim_until=NULL WHERE wid=app.current_wid() AND effect_key=$1 AND attempt_id=$2 AND state='claimed'",
                key,
                a.attempt_id
            );
        }
        exec!(
            self,
            "UPDATE app.cli_team_effects SET due_ms=9223372036854775807,lookup_attempts=8 WHERE wid=app.current_wid() AND effect_key=$1",
            key
        );
        let known = attempt.is_some() && e["lookup_only"] == false;
        let reason = if known {
            "操作记录无法读取，未发出，已取消"
        } else {
            "操作记录无法读取，结果不明，请核对"
        };
        exec!(
            self,
            "INSERT INTO app.cli_team_closures(wid,kind,object_id,actor,prior_state,reason,closed_at) VALUES(app.current_wid(),'damaged',$1,'cli.team',$2,$3,$4) ON CONFLICT DO NOTHING",
            key,
            if known { "claimed" } else { "unknown" },
            reason,
            now
        );
        if known {
            let result = json!({"ok":false,"error":reason,"notExecuted":true});
            match s(&e, "operation") {
                "start" | "wake-start" => {
                    let op = one!(
                        self,
                        "SELECT jsonb_build_object('id',d.start_op_id,'workerId',w.id,'workerName',w.name,'runId',w.run_id,'taskId',d.task_id,'assignmentId',d.id) FROM app.cli_team_dispatches d JOIN app.cli_team_workers w ON (d.wid,d.worker_id)=(w.wid,w.id) WHERE d.wid=app.current_wid() AND d.start_op_id=$1 AND w.id=$2 AND w.run_id=$3 AND d.status='starting'",
                        s(&e, "source"),
                        s(&e, "worker_id"),
                        s(&e, "run_id")
                    );
                    if !op.is_null() {
                        self.team_settle_start(cipher, &op, &result, false, now)
                            .await?;
                    }
                }
                "send" => {
                    let row = one!(
                        self,
                        "SELECT jsonb_build_object('workerId',$2::text,'runId',run_id,'mailId',id,'payload',jsonb_build_object('cardKind',type)) FROM app.cli_team_mail WHERE wid=app.current_wid() AND id=$1 AND status='pending'",
                        s(&e, "mail_id"),
                        e["worker_id"].as_str()
                    );
                    if !row.is_null() {
                        self.team_settle_mail(cipher, &row, &result, false, now)
                            .await?
                    }
                }
                "bot-send" => {
                    exec!(
                        self,
                        "UPDATE app.bot_cli_dispatches SET status='cancelled',updated_at=$2 WHERE wid=app.current_wid() AND id=$1 AND status='running' AND NOT send_uncertain",
                        s(&e, "bot_dispatch_id"),
                        now
                    );
                }
                _ => {}
            }
            exec!(
                self,
                "UPDATE app.cli_team_call_receipts SET status='done',result_json=$4,updated_at=$5 WHERE wid=app.current_wid() AND caller_key=$1 AND command=$2 AND request_id=$3 AND status IN ('unknown','in_progress')",
                s(&e, "caller_key"),
                s(&e, "command"),
                s(&e, "request_id"),
                result.to_string(),
                now
            );
        }
        self.team_changed(now).await
    }
}

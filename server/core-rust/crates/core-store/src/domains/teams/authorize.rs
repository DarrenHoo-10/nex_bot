//! Last check before D25 reserves a device operation. The caller already
//! has verified the encrypted, leased intent.
//! No new transaction, snapshot refresh or side effect is allowed here.
use super::*;
use core_domain::domains::{
    cli_sessions::{TeamResume, session_key, session_ref, team_resume},
    routines::trusted,
};

#[cfg(all(test, feature = "test-support"))]
#[path = "binding_tests.rs"]
mod tests;

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(CoreError::Forbidden)
}
fn device<'a>(live: &'a V, id: &str) -> Result<(&'a V, Uuid)> {
    let d = live["devices"]
        .as_array()
        .and_then(|ds| ds.iter().find(|d| d["id"] == id))
        .filter(|d| d["online"] == true && d["syncing"] == false)
        .ok_or(CoreError::Forbidden)?;
    Ok((
        d,
        Uuid::parse_str(s(d, "generation")).map_err(|_| CoreError::Forbidden)?,
    ))
}

impl PgWrite {
    /// Revalidate a reservation at the last point before D25 can dispatch.
    /// The destination worker normally has no session_key until settlement.
    async fn team_authorize_resume(
        &mut self,
        op: &V,
        launch: &V,
        proof: &TeamResume<'_>,
    ) -> Result<()> {
        let args = &op["args"];
        let dev = s(op, "deviceId");
        let key = format!("{dev}:{}", proof.reference);
        let settings = self.team_settings().await?;
        let selector = s(launch, "reuse");
        require(
            settings["dispatchMode"] != "off"
                && reuse::policy(&settings, selector) == Some(selector)
                && settings["enabledEngines"]
                    .as_array()
                    .is_some_and(|engines| engines.contains(&args["engine"]))
                && launch["inTarget"] == "here"
                && launch["teamResumeV1"] == true
                && launch["deviceId"] == dev
                && launch["role"] == args["team"]["role"]
                && ["engine", "model", "effort", "permissions", "cwd"]
                    .iter()
                    .all(|k| launch[*k] == args[*k]),
        )?;
        // The source view also fences revoked group/board access, private
        // history changes, unconfirmed operations and unresolved approvals.
        let now = self.team_time().await?;
        require(one!(self,"SELECT to_jsonb(true)
            FROM app.cli_team_workers w
            JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
            JOIN app.cli_team_worker_pool p ON (p.wid,p.id,p.reserved_worker_id,p.lead_key)=
              (w.wid,w.pool_worker_id,w.id,r.lead_key)
            JOIN app.cli_team_pool_sources v ON (v.wid,v.worker_id,v.session_key,v.lead_key,v.checkpoint_at,v.privacy_epoch)=
              (p.wid,p.source_worker_id,p.session_key,p.lead_key,p.checkpoint_at,p.privacy_epoch)
            JOIN app.cli_team_workers src ON (src.wid,src.id,src.device_id,src.engine,src.permissions,src.cwd,src.role)=
              (w.wid,w.source_worker_id,w.device_id,w.engine,w.permissions,w.cwd,w.role)
            WHERE w.wid=app.current_wid() AND w.id=$1 AND r.id=$2 AND w.binding_id=$3 AND src.id=p.source_worker_id
              AND p.state='reserved' AND NOT p.removed AND p.session_key=$4 AND p.checkpoint_at=$5 AND p.expires_at>$6
              AND v.run_id=$7 AND v.run_id<>r.id AND v.run_status='finished' AND w.session_key IS NULL
              AND NOT EXISTS(SELECT FROM app.cli_team_workers other
                WHERE (other.wid,other.run_id,other.session_key)=(w.wid,w.run_id,p.session_key))
              AND v.account_id IS NOT DISTINCT FROM $8::text AND (v.launch_json::jsonb->>'accountId') IS NOT DISTINCT FROM $8
              AND w.cwd=$9 AND w.permissions=$10 AND w.name=$11 AND w.role=$12 AND $13::text IN ('auto',p.id)
              AND (CASE WHEN r.device_id=w.device_id THEN substr(r.lead_key,length(r.device_id)+2) END)
                    IS NOT DISTINCT FROM $14::text
              AND src.model IS NOT DISTINCT FROM w.model AND src.effort IS NOT DISTINCT FROM w.effort
            FOR SHARE OF p,w,src",s(op,"workerId"),s(op,"runId"),proof.binding_id,&key,
            proof.checkpoint_at,now,proof.source_run_id,args["accountId"].as_str(),s(args,"cwd"),
            s(args,"permissions"),s(&args["team"],"workerName"),s(launch,"role"),selector,args["team"]["leadRef"].as_str())==true)
    }

    /// A stop can withdraw all pending team mail on the key. An old receipt
    /// proves that a launch happened, not that it still owns that key.
    async fn team_authorize_stop(&mut self, op: &V) -> Result<()> {
        let key = s(op, "sessionKey");
        let id = s(op, "id");
        require(one!(self,"SELECT to_jsonb(
            NOT EXISTS(SELECT FROM app.cli_team_runs WHERE wid=app.current_wid()
              AND lead_key=$1 AND status IN ('active','paused'))
            AND NOT EXISTS(SELECT FROM app.bot_cli_dispatches WHERE wid=app.current_wid()
              AND session_key=$1 AND status IN ('running','needs_user'))
            AND NOT EXISTS(SELECT FROM app.cli_team_workers w JOIN app.cli_team_runs r
              ON (r.wid,r.id)=(w.wid,w.run_id) WHERE w.wid=app.current_wid() AND w.session_key=$1
              AND r.status IN ('active','paused') AND w.status IN ('starting','active') AND NOT w.parked))",
            key)==true)?;
        if id.starts_with("bot-stop:") {
            return require(one!(self,"SELECT to_jsonb(true) FROM app.bot_cli_dispatches b
                WHERE b.wid=app.current_wid() AND b.session_key=$1 AND 'bot-stop:'||b.id=$2 AND b.status='cancelled'
                  AND NOT EXISTS(SELECT FROM app.cli_team_workers w WHERE (w.wid,w.session_key)=(b.wid,b.session_key))
                  AND NOT EXISTS(SELECT FROM app.cli_team_worker_pool p WHERE (p.wid,p.session_key)=(b.wid,b.session_key))",
                key,id)==true);
        }
        // A finished run may still have a deferred retirement. Match the
        // exact attempt and session, including retries after a busy refusal,
        // explicit force stops, and handoff stops.
        let worker = (retirement::worker_stop(op) || retirement::force_worker_stop(op))
            .then(|| s(op, "workerId"));
        let late = retirement::late_start(op);
        let handoff = op["handoffId"].is_string().then_some(id);
        require(worker.is_some() || late.is_some() || handoff.is_some())?;
        require(one!(self,"SELECT to_jsonb(true) FROM app.cli_team_workers w
            JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
            LEFT JOIN app.cli_team_worker_pool p ON (p.wid,p.session_key)=(w.wid,$1)
            WHERE w.wid=app.current_wid() AND w.run_id=$2 AND w.status IN ('stopped','failed')
              AND NOT w.parked AND r.lead_key<>$1 AND (r.status<>'finished' OR $5::bigint IS NOT NULL)
              AND NOT EXISTS(SELECT FROM app.cli_agent_ops o WHERE o.wid=w.wid AND o.session_key=$1
                AND o.created_at>=$5 AND o.op IN ('start','continue','send','steer')
                AND o.status IN ('sent','succeeded','unknown'))
              AND NOT EXISTS(SELECT FROM app.cli_agent_outbox q WHERE q.wid=w.wid AND q.session_key=$1
                AND q.created_at>=$5 AND q.status IN ('pending','claimed'))
              AND ((w.id=$3 AND w.session_key=$1
                AND EXISTS(SELECT FROM app.cli_agent_sessions x WHERE x.wid=w.wid AND x.key=$1
                  AND x.device_id=w.device_id AND x.engine=w.engine
                  AND ($6::jsonb IS NULL OR jsonb_build_array(x.first_seen_at,x.account_id)=$6)))
                OR ($7::text IS NOT NULL AND w.id=$8 AND w.session_key=$1
                  AND EXISTS(SELECT FROM app.cli_team_handoffs h
                    WHERE (h.wid,h.run_id,h.old_worker_id)=(w.wid,w.run_id,w.id)
                      AND h.status IN ('requested','stopping')
                      AND 'handoff-stop:'||h.request_id||':'||h.stop_attempts=$7))
                OR EXISTS(SELECT FROM app.cli_team_dispatches d
                  JOIN app.cli_op_receipts proof ON proof.wid=d.wid AND proof.source_key='team:start:'||d.start_op_id
                  JOIN app.cli_agent_ops o ON (o.wid,o.id)=(proof.wid,proof.op_id)
                  WHERE (d.wid,d.worker_id)=(w.wid,w.id) AND d.id=$4 AND d.status IN ('stopped','failed')
                    AND w.reuse_mode IS DISTINCT FROM 'resume' AND p.id IS NULL
                    AND o.session_key=$1 AND o.status='succeeded' AND o.op='start'
                    AND (w.session_key IS NULL OR w.session_key=$1)
                    AND NOT EXISTS(SELECT FROM app.cli_agent_ops later
                      WHERE (later.wid,later.session_key)=(o.wid,o.session_key)
                        AND later.op IN ('start','continue') AND later.status<>'failed' AND later.legacy_seq>o.legacy_seq)))
              AND NOT EXISTS(SELECT FROM app.cli_team_workers newer
                WHERE (newer.wid,newer.session_key)=(w.wid,$1) AND newer.id<>w.id
                  AND (newer.run_id=w.run_id OR newer.legacy_seq>w.legacy_seq))
              AND ((p.id IS NULL AND w.reuse_mode IS DISTINCT FROM 'resume')
                OR (p.id=w.pool_worker_id AND p.lead_key=r.lead_key
                  AND (p.state='disabled' OR p.state='bound' AND p.reserved_worker_id=w.id
                    AND p.pending_assignment_id IS NULL AND r.status<>'finished')))",
            key,s(op,"runId"),worker,late,op["retireAt"].as_i64(),op.get("retireSession"),
            handoff,s(op,"workerId"))==true)
    }

    async fn team_live(&mut self, live: &V, key: &str, allow_stopped: bool) -> Result<()> {
        let (dev, r) = session_key(key).ok_or(CoreError::Forbidden)?;
        let (engine, native) = session_ref(r).ok_or(CoreError::Forbidden)?;
        let (d, socket) = device(live, dev)?;
        let l = &live["sessions"][key];
        require(
            l["key"] == key
                && l["deviceId"] == dev
                && l["engine"] == engine
                && l["nativeId"] == native
                && l["generation"] == d["generation"]
                && l["synced"] == true
                && l["online"] == true
                && l["hidden"] != true
                && l["archived"] != true
                && (matches!(s(l, "state"), "idle" | "running" | "waiting")
                    || allow_stopped && s(l, "state") == "stopped")
                && (l["managed"] != true || Uuid::parse_str(s(l, "sessionGeneration")).is_ok()),
        )?;
        self.cli_connected(dev, socket).await?;
        let row=one!(self,"SELECT jsonb_build_object('account',x.account_id,'turn',e.turn,
          'pooled',EXISTS(SELECT FROM app.cli_team_worker_pool p WHERE (p.wid,p.session_key)=(x.wid,x.key)))
          FROM app.cli_agent_sessions x LEFT JOIN app.cli_turn_end e ON (e.wid,e.session_key)=(x.wid,x.key)
          WHERE x.wid=app.current_wid() AND x.key=$1 AND x.device_id=$2 AND x.engine=$3 AND x.native_id=$4
            AND x.hidden=0 AND ($5 OR x.state<>'stopped') AND NOT EXISTS(
             SELECT FROM app.cli_agent_workbench b WHERE b.wid=x.wid
              AND (b.session_key=x.key OR EXISTS(SELECT FROM app.cli_agent_workbench_segments g
                  WHERE (g.wid,g.workbench_id,g.session_key)=(b.wid,b.id,x.key)))
              AND (b.deleted_at IS NOT NULL OR b.archived<>0 OR b.session_key IS DISTINCT FROM x.key
                OR b.active_account_id IS NOT NULL AND b.active_account_id IS DISTINCT FROM x.account_id
                OR EXISTS(SELECT FROM app.cli_board_changes c WHERE (c.wid,c.workbench_id)=(b.wid,b.id))))
          FOR SHARE OF x",key,dev,engine,native,allow_stopped);
        require(
            !row.is_null()
                && row["account"] == l["accountId"]
                && (row["pooled"] != true
                    || l["managed"] == true
                    || (allow_stopped && l["state"] == "stopped"))
                && l["turn"]
                    .as_i64()
                    .is_some_and(|t| t == row["turn"].as_i64().unwrap_or(0)),
        )
    }

    pub async fn team_authorize(&mut self, op: &V, a: &V, live: &V) -> Result<()> {
        let kind = s(op, "op");
        let id = s(op, "id");
        let key = s(op, "sessionKey");
        let run = s(op, "runId");
        let worker = s(op, "workerId");
        let mut expected = action::request(op);
        if kind == "send" {
            expected["body"]["text"] = action::delivery(op, &live["sessions"][key]).into()
        }
        require(!id.is_empty() && op["lookupOnly"] != true && expected == *a)?;
        if let Principal::Device(dev) = self.context().principal() {
            let caller = s(&op["receipt"], "caller");
            require(
                session_key(caller).is_some_and(|(d, _)| d == dev)
                    && live["sessions"][caller]["managed"] == true,
            )?;
            self.team_live(live, caller, false).await?;
            let receipt = &op["receipt"];
            let cached = self
                .team_cache(caller, s(receipt, "command"), s(receipt, "request"))
                .await?;
            require(matches!(s(&cached, "status"), "in_progress" | "unknown"))?;
        } else {
            trusted(self.context())?;
        }
        if matches!(kind, "wake" | "wake-start" | "start") {
            let dev = s(op, "deviceId");
            require(
                !dev.is_empty()
                    && one!(
                        self,
                        "SELECT to_jsonb(true) FROM app.devices WHERE wid=app.current_wid() AND id=$1 AND status='bound' FOR SHARE",
                        dev
                    ) == true,
            )?;
            if kind == "wake" {
                return require(op["receipt"]["command"] == "wake");
            }
            self.team_can_assign(run).await?;
            let args = &op["args"];
            let resume = team_resume(args).map_err(|_| CoreError::Forbidden)?;
            let launch=one!(self,"SELECT t.launch_json::jsonb FROM app.cli_team_dispatches d
              JOIN app.cli_team_workers w ON (w.wid,w.id)=(d.wid,d.worker_id)
              JOIN app.cli_team_tasks t ON (t.wid,t.id,t.worker_id,t.run_id)=(d.wid,d.task_id,w.id,w.run_id)
              JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
              WHERE d.wid=app.current_wid() AND d.id=$1 AND d.start_op_id=$2 AND t.id=$3 AND w.id=$4
                AND r.id=$5 AND w.device_id=$6 AND w.engine=$7 AND w.status='starting' AND d.status='starting'
                AND r.status='active' AND t.status='running' AND NOT w.parked
                AND CASE WHEN $8 THEN w.reuse_mode='resume'
                  ELSE w.reuse_mode IS DISTINCT FROM 'resume' AND w.binding_id IS NULL
                    AND NOT EXISTS(SELECT FROM app.cli_team_worker_pool p
                      WHERE p.wid=w.wid AND p.reserved_worker_id=w.id AND p.state IN ('reserved','bound'))
                END",s(op,"assignmentId"),id,s(op,"taskId"),worker,run,dev,s(args,"engine"),resume.is_some());
            require(
                !launch.is_null()
                    && launch["accountId"] == args["accountId"]
                    && args["team"]["runId"] == run
                    && args["team"]["taskId"] == op["taskId"],
            )?;
            if let Some(proof) = &resume {
                self.team_authorize_resume(op, &launch, proof).await?;
            }
            if kind == "wake-start" {
                return Ok(());
            }
            let (d, socket) = device(live, dev)?;
            self.cli_connected(dev, socket).await?;
            require(resume.is_none() || d["teamResumeV1"] == true)?;
            require(
                d["engines"]
                    .as_array()
                    .is_some_and(|e| e.contains(&args["engine"])),
            )?;
            if let Some(account) = args["accountId"].as_str() {
                require(d["accountApi"]==true && one!(self,"SELECT to_jsonb(true) FROM app.cli_agent_accounts
                    WHERE wid=app.current_wid() AND device_id=$1 AND account_id=$2 AND engine=$3 AND status='ok'
                    AND (is_default OR team) FOR SHARE",dev,account,s(args,"engine"))==true)?;
            }
            return Ok(());
        }
        // A local queue edit or handoff does not require a connected target.
        // The caller, encrypted intent and durable recipient still have to match.
        if matches!(kind, "withdraw" | "settle-steer") {
            let settle = kind == "settle-steer";
            let req = s(op, "requestId");
            require(
                !req.is_empty()
                    && !key.is_empty()
                    && (!settle
                        || (req.starts_with("team-steer:")
                            && matches!(
                                s(op, "outcome"),
                                "confirmed" | "undelivered" | "unverified"
                            ))),
            )?;
            return require(one!(self,"SELECT to_jsonb(true) FROM app.cli_team_mail m
                JOIN app.cli_team_runs r ON (r.wid,r.id)=(m.wid,m.run_id)
                JOIN app.cli_agent_outbox q ON q.wid=m.wid AND q.id=$2 AND q.session_key=$4 AND q.request_id=$3
                WHERE m.wid=app.current_wid() AND $5::text||':'||m.id=$1
                  AND (m.outbox_id IS NULL OR m.outbox_id=q.id)
                  AND coalesce(m.delivery_request_id,'team-mail:'||m.id)=q.request_id
                  AND (($5='withdraw' AND m.read_at IS NOT NULL AND q.delivery<>'steer') OR
                       ($5='settle-steer' AND q.delivery='steer' AND
                         (q.version=$6 AND q.status='uncertain' OR EXISTS(SELECT FROM app.cli_team_deliveries b
                          WHERE b.wid=m.wid AND b.operation=$5 AND b.source=$1 AND b.outbox_id=q.id AND b.done))))
                  AND ((m.recipient='lead' AND r.lead_key=$4) OR EXISTS(SELECT FROM app.cli_team_workers w
                     WHERE (w.wid,w.run_id,w.session_key)=(r.wid,r.id,$4) AND m.recipient='worker:'||w.id
                       AND NOT EXISTS(SELECT FROM app.cli_team_workers newer
                          WHERE (newer.wid,newer.session_key)=(w.wid,w.session_key) AND newer.id<>w.id
                            AND (newer.run_id=w.run_id OR newer.legacy_seq>w.legacy_seq))
                       AND NOT EXISTS(SELECT FROM app.cli_team_worker_pool p
                          WHERE (p.wid,p.session_key)=(w.wid,w.session_key) AND p.state IN ('reserved','bound')
                            AND p.reserved_worker_id IS DISTINCT FROM w.id))) FOR SHARE OF m,q",
                     id,s(op,"outboxId"),req,key,kind,op["expectedVersion"].as_i64())==true);
        }
        if kind != "publish-requests" {
            let allow_stopped = kind == "stop"
                && (op["handoffId"].is_string() || retirement::force_worker_stop(op));
            self.team_live(live, key, allow_stopped).await?;
        }
        let session = &live["sessions"][key];
        if matches!(kind, "send" | "approve" | "bot-send") && worker.is_empty() {
            require(
                one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.cli_team_worker_pool
                WHERE wid=app.current_wid() AND session_key=$1",
                    key
                ) != true,
            )?;
        } else if matches!(kind, "send" | "approve") {
            require(self.team_seat_owns_key(run, worker, key).await?)?;
        }
        if kind == "bot-send" || kind == "approve" && op["botId"].is_string() {
            self.team_authorize_bot(op, session).await?;
            if kind == "bot-send" {
                return Ok(());
            }
        }
        match kind {
            "send" => {
                if !worker.is_empty() {
                    let active = self.team_task(worker).await?;
                    require(
                        op["assignmentId"].is_string()
                            && op["assignmentId"] == active["assignment_id"]
                            && active["run_id"] == run
                            && (op["taskId"].is_null() || active["id"] == op["taskId"]),
                    )?;
                }
                let revive = self.team_live_steer(op).await?;
                let recipient = if worker.is_empty() {
                    "lead".into()
                } else {
                    format!("worker:{worker}")
                };
                require(one!(self,"SELECT to_jsonb(true) FROM app.cli_team_mail m
                    JOIN app.cli_team_runs r ON (r.wid,r.id)=(m.wid,m.run_id)
                    WHERE m.wid=app.current_wid() AND m.id=$1 AND m.run_id=$2 AND m.recipient=$3
                      AND m.status='pending' AND m.read_at IS NULL AND coalesce(m.hold_reason,'')<>'pull'
                      AND coalesce(m.delivery_request_id,'team-mail:'||m.id)=$4 AND r.status='active'
                      AND (($5='' AND r.lead_key=$6) OR EXISTS(
                        SELECT FROM app.cli_team_workers w WHERE (w.wid,w.run_id,w.id,w.session_key)=(r.wid,r.id,$5,$6)
                         AND (w.status='active' OR ($9 AND w.status='failed')) AND w.device_id=$7 AND w.engine=$8))",
                         s(op,"mailId"),run,&recipient,id,worker,key,s(session,"deviceId"),s(session,"engine"),revive)==true)
            }
            "approve" | "publish-requests" => {
                let req = s(op, "requestId");
                let row = one!(
                    self,
                    "SELECT to_jsonb(q) FROM app.cli_agent_requests q WHERE wid=app.current_wid()
                  AND id=$1 AND session_key=$2 AND status='pending' AND kind='permission'
                  AND expires_at>$3 FOR SHARE",
                    req,
                    key,
                    self.team_time().await?
                );
                require(!row.is_null() && !s(&row, "tool").starts_with("nexbot:"))?;
                if kind == "publish-requests" {
                    return require(one!(self,"SELECT to_jsonb(EXISTS(SELECT FROM app.cli_team_approvals a
                      JOIN app.cli_team_workers w ON (w.wid,w.id,w.run_id,w.session_key)=(a.wid,a.worker_id,a.run_id,a.session_key)
                      WHERE a.wid=app.current_wid() AND a.session_key=$1 AND a.request_id=$2 AND a.state='visible'
                        AND 'release:'||w.id||':'||a.request_id=$3
                        AND NOT EXISTS(SELECT FROM app.cli_team_workers newer
                          WHERE (newer.wid,newer.session_key)=(w.wid,w.session_key) AND newer.id<>w.id
                            AND (newer.run_id=w.run_id OR newer.legacy_seq>w.legacy_seq))
                        AND NOT EXISTS(SELECT FROM app.cli_team_worker_pool p
                          WHERE (p.wid,p.session_key)=(w.wid,w.session_key) AND p.state='reserved'))
                      OR EXISTS(SELECT FROM app.bot_cli_approvals b WHERE b.wid=app.current_wid() AND b.session_key=$1
                        AND b.request_id=$2 AND b.state='visible' AND $3 LIKE 'bot-release:%'
                        AND NOT EXISTS(SELECT FROM app.cli_team_worker_pool p
                          WHERE (p.wid,p.session_key)=(b.wid,b.session_key))))",key,req,id)==true);
                }
                require(
                    row["tool"] == op["tool"]
                        && matches!(s(op, "decision"), "allow" | "deny")
                        && self.team_approval_held(key, req).await?,
                )?;
                if op["botId"].is_string() {
                    return require(
                        one!(
                            self,
                            "SELECT to_jsonb(true) FROM app.bot_cli_approvals WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2 AND bot_id=$3 AND state='deciding' AND (NOT $4 OR allow_always) AND dispatch_id IS NOT DISTINCT FROM $5",
                            key,
                            req,
                            s(op, "botId"),
                            op["always"] == true,
                            op["dispatchId"].as_str()
                        ) == true,
                    );
                }
                require(one!(self,"SELECT to_jsonb(true) FROM app.cli_team_approvals x
                    JOIN app.cli_team_workers w ON (w.wid,w.id,w.run_id,w.session_key)=(x.wid,x.worker_id,x.run_id,x.session_key)
                    JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
                    WHERE x.wid=app.current_wid() AND x.session_key=$1 AND x.request_id=$2 AND x.run_id=$3 AND x.worker_id=$4
                    AND x.state='deciding' AND r.status='active' AND w.status='active'",key,req,run,worker)==true)
            }
            "stop" => {
                if !id.starts_with("bot-stop:") {
                    let force_or_handoff =
                        op["handoffId"].is_string() || retirement::force_worker_stop(op);
                    if !(force_or_handoff && session["state"] == "stopped") {
                        require(session["managed"] == true)?;
                    }
                }
                self.team_authorize_stop(op).await
            }
            _ => Err(CoreError::Forbidden),
        }
    }
}

impl PgWrite {
    async fn team_authorize_bot(&mut self, op: &V, session: &V) -> Result<()> {
        let row=one!(self,"SELECT jsonb_build_object('bot',x.bot_id,'time',x.sent_at,'tool',x.tool_name,
                'dispatch',x.dispatch_id,'turn',d.after_turn,'sent',d.sent_at,'decision',x.action)
            FROM app.bot_cli_tool_records x
            JOIN app.tool_calls c ON (c.wid,c.id,c.task_id,c.bot_id,c.tool_name)=(x.wid,x.tool_call_id,x.task_id,x.bot_id,x.tool_name)
            JOIN app.task_runs r ON (r.wid,r.id,r.task_id,r.bot_id,r.conversation_id,r.runtime_session_id)=
               (c.wid,c.run_id,c.task_id,c.bot_id,c.conversation_id,c.runtime_session_id)
            JOIN app.tasks t ON (t.wid,t.id,t.bot_id,t.conversation_id)=(r.wid,r.task_id,r.bot_id,r.conversation_id)
            JOIN app.bots b ON (b.wid,b.id)=(c.wid,c.bot_id)
            JOIN app.conversations v ON (v.wid,v.id,v.bot_id)=(t.wid,t.conversation_id,t.bot_id)
            LEFT JOIN app.bot_cli_dispatches d ON (d.wid,d.id,d.bot_id,d.session_key)=(x.wid,x.dispatch_id,x.bot_id,x.session_key)
            WHERE x.wid=app.current_wid() AND x.tool_call_id=$1 AND x.session_key=$2 AND c.target_id=$3 AND c.target_kind='device'
              AND b.status='active' AND b.owner_user_id='local-owner' AND t.owner_user_id=b.owner_user_id
              AND NOT EXISTS(SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(b.wid,b.id))
              AND c.owner_user_id=b.owner_user_id AND r.owner_user_id=b.owner_user_id AND v.status='open'
              AND t.status='running' AND c.status='executing' AND r.status='active' AND r.run_no=t.run_generation
              AND NOT EXISTS(SELECT FROM app.task_runs n WHERE n.wid=r.wid AND n.task_id=r.task_id AND n.run_no>r.run_no)
              AND (x.dispatch_id IS NULL OR d.status='running') FOR SHARE OF x,c,r,t,b,v",
              s(op,"toolCallId"),s(op,"sessionKey"),s(session,"deviceId"));
        require(
            !row.is_null()
                && op["actor"] == format!("bot:{}", s(&row, "bot"))
                && row["dispatch"].as_str() == op["dispatchId"].as_str().filter(|x| !x.is_empty()),
        )?;
        if op["op"] == "bot-send" {
            require(
                matches!(s(&row, "tool"), "cli.send" | "cli.review")
                    && row["time"] == op["sentAt"]
                    && (row["dispatch"].is_null()
                        || (row["sent"] == row["time"] && row["turn"] == session["turn"])),
            )
        } else {
            require(
                row["tool"] == "cli.approve"
                    && row["bot"] == op["botId"]
                    && row["decision"] == op["decision"],
            )
        }
    }
}

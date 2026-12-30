//! Last check before D25 reserves a device operation. The caller already
//! has verified the encrypted, leased intent.
//! No new transaction, snapshot refresh or side effect is allowed here.
use super::*;
use core_domain::domains::{
    cli_sessions::{session_key, session_ref},
    routines::trusted,
};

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
        let row=one!(self,"SELECT jsonb_build_object('account',x.account_id,'turn',e.turn)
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
            let launch=one!(self,"SELECT t.launch_json::jsonb FROM app.cli_team_dispatches d
              JOIN app.cli_team_workers w ON (w.wid,w.id)=(d.wid,d.worker_id)
              JOIN app.cli_team_tasks t ON (t.wid,t.id,t.worker_id,t.run_id)=(d.wid,d.task_id,w.id,w.run_id)
              JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
              WHERE d.wid=app.current_wid() AND d.id=$1 AND d.start_op_id=$2 AND t.id=$3 AND w.id=$4
                AND r.id=$5 AND w.device_id=$6 AND w.engine=$7 AND w.status='starting' AND d.status='starting'
                AND r.status='active' AND t.status='running'",s(op,"assignmentId"),id,s(op,"taskId"),worker,run,dev,s(args,"engine"));
            require(
                !launch.is_null()
                    && launch["accountId"] == args["accountId"]
                    && args["team"]["runId"] == run
                    && args["team"]["taskId"] == op["taskId"],
            )?;
            if kind == "wake-start" {
                return Ok(());
            }
            let (d, socket) = device(live, dev)?;
            self.cli_connected(dev, socket).await?;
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
                     WHERE (w.wid,w.run_id,w.session_key)=(r.wid,r.id,$4) AND m.recipient='worker:'||w.id)) FOR SHARE OF m,q",
                     id,s(op,"outboxId"),req,key,kind,op["expectedVersion"].as_i64())==true);
        }
        if kind != "publish-requests" {
            let allow_stopped = kind == "stop"
                && (op["handoffId"].is_string() || retirement::force_worker_stop(op));
            self.team_live(live, key, allow_stopped).await?;
        }
        let session = &live["sessions"][key];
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
                    return require(one!(self,"SELECT to_jsonb(EXISTS(SELECT FROM app.cli_team_approvals WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2 AND state='visible')
                      OR EXISTS(SELECT FROM app.bot_cli_approvals WHERE wid=app.current_wid() AND session_key=$1 AND request_id=$2 AND state='visible'))",key,req)==true);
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
                let late = retirement::late_start(op);
                let worker_stop = retirement::worker_stop(op);
                let force_stop = retirement::force_worker_stop(op);
                if late.is_some()
                    || worker_stop
                    || (force_stop && session["state"] != "stopped")
                {
                    require(session["managed"] == true)?;
                }
                require(one!(self,"SELECT to_jsonb(
               NOT EXISTS(SELECT FROM app.cli_team_workers WHERE wid=app.current_wid() AND session_key=$1 AND status IN ('starting','active'))
               AND NOT EXISTS(SELECT FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND session_key=$1 AND status IN ('running','reviewing','needs_user'))
               AND (NOT ($5::boolean OR $8::text IS NOT NULL OR $9::boolean) OR
                   NOT EXISTS(SELECT FROM app.cli_team_runs WHERE wid=app.current_wid() AND lead_key=$1 AND status IN ('active','paused')))
               AND (NOT ($5::boolean OR $8::text IS NOT NULL) OR (
                   NOT EXISTS(SELECT FROM app.cli_agent_ops o WHERE o.wid=app.current_wid() AND o.session_key=$1
                        AND o.created_at>=$6::bigint AND o.op IN ('start','continue','send','steer')
                        AND o.status IN ('sent','succeeded','unknown'))
                   AND NOT EXISTS(SELECT FROM app.cli_agent_outbox q WHERE q.wid=app.current_wid() AND q.session_key=$1
                        AND q.created_at>=$6::bigint AND q.status IN ('pending','claimed'))))
               AND (EXISTS(SELECT FROM app.cli_team_workers w JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
                   WHERE w.wid=app.current_wid() AND w.session_key=$1 AND w.id=$2 AND w.run_id=$3
                   AND w.status IN ('stopped','failed') AND ($5::boolean OR $9::boolean) AND r.lead_key<>$1
                   AND EXISTS(SELECT FROM app.cli_agent_sessions x WHERE x.wid=w.wid AND x.key=$1
                        AND x.device_id=w.device_id AND x.engine=w.engine
                        AND ($7::jsonb IS NULL OR jsonb_build_array(x.first_seen_at,x.account_id)=$7)))
               OR EXISTS(SELECT FROM app.cli_team_handoffs h JOIN app.cli_team_workers w ON (w.wid,w.id,w.run_id)=(h.wid,h.old_worker_id,h.run_id)
                  WHERE h.wid=app.current_wid() AND w.session_key=$1 AND h.old_worker_id=$2 AND h.run_id=$3 AND h.status IN ('requested','stopping') AND 'handoff-stop:'||h.request_id||':'||h.stop_attempts=$4)
               OR EXISTS(SELECT FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND session_key=$1 AND 'bot-stop:'||id=$4 AND status='cancelled')
               OR EXISTS(SELECT FROM app.cli_team_dispatches d JOIN app.cli_team_workers w ON (w.wid,w.id)=(d.wid,d.worker_id)
                  JOIN app.cli_agent_ops o ON o.wid=w.wid AND o.session_key=$1 AND o.status='succeeded' AND o.op='start'
                  JOIN app.cli_op_receipts p ON (p.wid,p.op_id)=(o.wid,o.id) WHERE d.wid=app.current_wid() AND d.id=$8 AND w.run_id=$3 AND p.source_key='team:start:'||d.start_op_id)))",
                  key,worker,run,id,worker_stop,op["retireAt"].as_i64(),
                  op.get("retireSession"),late,force_stop)==true)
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

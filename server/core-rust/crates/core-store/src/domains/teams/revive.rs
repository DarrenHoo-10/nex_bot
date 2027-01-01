//! Delivery failure is not proof of a stopped session. Only a verified self
//! command, the current hub directory or a settled steer may reopen a seat.
use super::*;

pub(super) fn alive(facts: &Snapshot, key: &str, passive: bool) -> bool {
    let Some((device, _)) = key.split_once(':') else {
        return false;
    };
    let Some(session) = facts.sessions.get(key) else {
        return false;
    };
    session["online"] == true
        && session["synced"] == true
        && session["hidden"] != true
        && session["archived"] != true
        && (matches!(s(session, "state"), "running" | "waiting")
            || !passive && session["state"] == "idle")
        && Uuid::parse_str(s(session, "generation")).is_ok()
        && facts.devices.iter().any(|d| {
            d["id"] == device
                && d["online"] == true
                && d["syncing"] == false
                && d["generation"] == session["generation"]
        })
}

pub(super) fn mine(g: &V, worker: &str) -> bool {
    if g.is_null() {
        return true;
    }
    let phase = match s(g, "phase") {
        "needs_decision" => s(g, "pending_phase"),
        other => other,
    };
    (g["implementer"] == worker && matches!(phase, "implementing" | "fixing"))
        || (g["reviewer"] == worker && phase == "reviewing")
}

impl<M: Send> PgTx<M> {
    /// Ordinary queries retain their read-only path, including when another
    /// operation is writing to the same team. Only a failed seat needs a write.
    pub async fn team_revival_needed(&mut self, call: &TeamCall, facts: &Snapshot) -> Result<bool> {
        if call.native
            || !call.valid()
            || !facts.current_link
            || !matches!(self.context().principal(),Principal::Device(d) if d==&facts.device)
            || !call
                .r#ref
                .as_ref()
                .is_some_and(|r| facts.key == format!("{}:{r}", facts.device))
        {
            return Ok(false);
        }
        let failed = one!(
            self,
            "SELECT to_jsonb(true) FROM app.cli_team_workers w
            JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
            WHERE w.wid=app.current_wid() AND w.session_key=$1 AND w.status='failed'
             AND NOT w.parked AND w.pool_worker_id IS NULL AND w.binding_id IS NULL AND w.reuse_mode IS DISTINCT FROM 'resume'
             AND w.review_replaced_by IS NULL AND r.status IN ('active','paused')
             AND NOT EXISTS(SELECT FROM app.cli_team_workers other
                WHERE (other.wid,other.run_id,other.session_key)=(w.wid,w.run_id,w.session_key) AND other.id<>w.id)
             AND NOT EXISTS(SELECT FROM app.cli_team_worker_pool p
                WHERE (p.wid,p.session_key)=(w.wid,w.session_key)) LIMIT 1",
            &facts.key
        ) == true;
        // Read-only commands reach this path before team_read. Verify the
        // caller here and again in the write transaction in team_revive_self.
        Ok(failed && self.team_binding_allows(call, &facts.key).await?)
    }
}

impl PgWrite {
    /// Called after idempotency lookup but before role and command checks.
    /// Self identity comes from D25, not taskId or any other command field.
    pub async fn team_revive_self(&mut self, call: &TeamCall, facts: &Snapshot) -> Result<()> {
        if !self.team_revival_needed(call, facts).await? {
            return Ok(());
        }
        let seats = rows!(
            self,
            "SELECT to_jsonb(w) FROM app.cli_team_workers w
              JOIN app.cli_team_runs r ON (w.wid,w.run_id)=(r.wid,r.id)
              WHERE w.wid=app.current_wid() AND w.session_key=$1 AND w.device_id=$2
                AND NOT w.parked AND r.status IN ('active','paused') LIMIT 2",
            &facts.key,
            &facts.device
        );
        let [seat] = seats.as_slice() else {
            return Ok(());
        };
        if call
            .args
            .get("runId")
            .is_some_and(|run| *run != seat["run_id"])
            || call
                .args
                .get("workerId")
                .is_some_and(|id| *id != seat["id"])
        {
            return Ok(());
        }
        if call.args.get("taskId").is_some() || call.args.get("assignmentId").is_some() {
            let task = self.team_task(s(seat, "id")).await?;
            if call.args.get("taskId").is_some_and(|id| *id != task["id"])
                || call
                    .args
                    .get("assignmentId")
                    .is_some_and(|id| *id != task["assignment_id"])
            {
                return Ok(());
            }
        }
        let now = self.team_time().await?;
        if self.team_revive(seat, now, false).await? {
            self.team_changed(now).await?;
        }
        Ok(())
    }

    pub(super) async fn team_revivable(&mut self, w: &V) -> Result<bool> {
        Ok(self.team_revival_version(w).await?.is_some())
    }
    async fn team_revival_version(&mut self, w: &V) -> Result<Option<String>> {
        // A running process on a reused key is not proof that a previously
        // failed dispatch is alive. Apply the same fence to self, sweep and steer.
        if w["status"] != "failed"
            || w["parked"] == true
            || w["reuse_mode"] == "resume"
            || !w["binding_id"].is_null()
            || !w["review_replaced_by"].is_null()
        {
            return Ok(None);
        }
        let run = s(w, "run_id");
        let worker = s(w, "id");
        let row = one!(self, "SELECT jsonb_build_object('version',xmin::text,'limits_json',limits_json)
            FROM app.cli_team_runs WHERE wid=app.current_wid() AND id=$1 AND status IN ('active','paused')",run);
        if row.is_null()
            || !mine(&self.team_gate(worker).await?, worker)
            || !self
                .team_seat_owns_key(run, worker, s(w, "session_key"))
                .await?
        {
            return Ok(None);
        }
        let terminal = one!(
            self,
            "SELECT to_jsonb(
                (SELECT status='cancelled' FROM app.cli_team_tasks
                 WHERE wid=app.current_wid() AND worker_id=$1
                 ORDER BY legacy_seq DESC LIMIT 1) IS TRUE
                OR
                (SELECT status='stopped' FROM app.cli_team_dispatches
                 WHERE wid=app.current_wid() AND worker_id=$1
                 ORDER BY created_at DESC, legacy_seq DESC LIMIT 1) IS TRUE
            )",
            worker
        );
        if terminal == true {
            return Ok(None);
        }
        let max = parse(&row, "limits_json")["maxWorkers"]
            .as_i64()
            .unwrap_or(5);
        let (others, _) = self.team_occupancy(run, Some(worker)).await?;
        Ok(limit_error(max, others, false)
            .is_none()
            .then(|| s(&row, "version").to_owned()))
    }

    /// Follow-up dispatches preserve the old failure as history. An existing
    /// assignment instead resumes the newest dispatch, never an earlier one.
    pub(super) async fn team_revive(&mut self, w: &V, now: i64, follow: bool) -> Result<bool> {
        let Some(version) = self.team_revival_version(w).await? else {
            return Ok(false);
        };
        let worker = s(w, "id");
        self.team_can_assign(s(w, "run_id")).await?;
        self.team_can_use_key(s(w, "session_key")).await?;
        if exec!(self,"UPDATE app.cli_team_runs SET updated_at=greatest(updated_at,$2)
            WHERE wid=app.current_wid() AND id=$1 AND xmin::text=$3 AND status IN ('active','paused')",
            s(w,"run_id"), now, version) != 1 {
            return Err(CoreError::Busy);
        }
        if exec!(self,"UPDATE app.cli_team_workers SET status='active',updated_at=$2 WHERE wid=app.current_wid()
            AND id=$1 AND status='failed' AND NOT parked AND binding_id IS NULL
            AND review_replaced_by IS NULL AND updated_at=$3 AND session_key=$4",
            worker,now,w["updated_at"].as_i64(),s(w,"session_key"))!=1{return Ok(false)}
        exec!(
            self,
            "UPDATE app.cli_team_tasks SET status='running',updated_at=$2
            WHERE wid=app.current_wid() AND worker_id=$1 AND status='failed'",
            worker,
            now
        );
        if !follow {
            exec!(self,"UPDATE app.cli_team_dispatches SET status='running',settled_at=NULL,updated_at=$2
              WHERE wid=app.current_wid() AND status='failed' AND id=(SELECT id FROM app.cli_team_dispatches
                WHERE wid=app.current_wid() AND worker_id=$1 ORDER BY created_at DESC,legacy_seq DESC LIMIT 1)",worker,now);
        }
        Ok(true)
    }

    pub(super) async fn team_revive_page(
        &mut self,
        facts: &Snapshot,
        r: &V,
        now: i64,
    ) -> Result<bool> {
        const PAGE: i64 = 16;
        let run = s(r, "id");
        let cursor = r["revive_cursor"].as_i64().unwrap_or(0);
        let page=rows!(self,"SELECT to_jsonb(w) FROM app.cli_team_workers w WHERE wid=app.current_wid()
            AND run_id=$1 AND status='failed' AND review_replaced_by IS NULL AND session_key IS NOT NULL
            AND NOT parked AND pool_worker_id IS NULL AND binding_id IS NULL AND reuse_mode IS DISTINCT FROM 'resume'
            AND legacy_seq>$2 ORDER BY legacy_seq LIMIT $3",run,cursor,PAGE);
        let mut next = 0;
        let mut changed = false;
        for w in &page {
            if self.batch_full() {
                break;
            }
            next = w["legacy_seq"].as_i64().ok_or(CoreError::Invalid)?;
            if w["updated_at"]
                .as_i64()
                .is_some_and(|at| now.saturating_sub(at) >= 5000)
                && alive(facts, s(w, "session_key"), true)
            {
                changed |= self.team_revive(w, now, false).await?;
            }
        }
        if page.len() < PAGE as usize && !self.batch_full() {
            next = 0
        }
        if cursor != next {
            exec!(
                self,
                "UPDATE app.cli_team_runs SET revive_cursor=$2 WHERE wid=app.current_wid() AND id=$1",
                run,
                next
            );
        }
        Ok(changed)
    }
    pub(super) async fn team_live_steer(&mut self, op: &V) -> Result<bool> {
        if op["mode"] != "steer" || !op["reviveAt"].is_i64() {
            return Ok(false);
        }
        let w = self.team_member(s(op, "workerId")).await?;
        Ok(w["updated_at"] == op["reviveAt"]
            && w["run_id"] == op["runId"]
            && w["session_key"] == op["sessionKey"]
            && self.team_revivable(&w).await?)
    }

    pub(super) async fn team_settle_revival(
        &mut self,
        cipher: &WorkspaceCipher,
        op: &V,
        now: i64,
    ) -> Result<()> {
        if !self.team_live_steer(op).await? {
            return Ok(());
        }
        let worker = s(op, "workerId");
        let task = self.team_task(worker).await?;
        if task["assignment_id"] != op["previous"] || task["id"] != op["taskId"] {
            return Ok(());
        }
        let w = self.team_member(worker).await?;
        let follow = op["follow"] == true;
        if self.team_revive(&w, now, follow).await? && follow {
            self.team_follow_up(cipher, &task, worker, s(op, "text"), now)
                .await?;
        }
        Ok(())
    }
}

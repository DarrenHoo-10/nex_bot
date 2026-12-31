//! D25 holds the workflow lock from planning through acquiring the board
//! guards. They persist across the device round trip, including a lost reply.
use super::*;

impl PgWrite {
    /// A finished run may retain an active worker as delivery history. Only
    /// the seat in an open run can act, and a reservation fences the key even
    /// before the new worker has a session_key. Removing a bound candidate
    /// disables future reuse without revoking the current assignment.
    pub(super) async fn team_seat_owns_key(
        &mut self,
        run: &str,
        worker: &str,
        key: &str,
    ) -> Result<bool> {
        Ok(one!(self,"SELECT to_jsonb(true) FROM app.cli_team_workers w
            JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
            LEFT JOIN app.cli_team_worker_pool p ON (p.wid,p.session_key)=(w.wid,w.session_key)
            WHERE w.wid=app.current_wid() AND (w.run_id,w.id,w.session_key)=($1,$2,$3)
              AND r.status IN ('active','paused') AND w.status IN ('active','failed')
              AND NOT w.parked AND w.review_replaced_by IS NULL
              AND ((p.id IS NULL AND w.pool_worker_id IS NULL AND w.binding_id IS NULL AND w.reuse_mode IS DISTINCT FROM 'resume')
                OR (w.reuse_mode='resume' AND w.status='active' AND nullif(w.binding_id,'') IS NOT NULL
                  AND (p.id,p.lead_key,p.source_worker_id)=(w.pool_worker_id,r.lead_key,w.source_worker_id)
                  AND p.state='bound' AND p.reserved_worker_id=w.id))
              AND NOT EXISTS(SELECT FROM app.cli_team_workers other
                JOIN app.cli_team_runs ro ON (ro.wid,ro.id)=(other.wid,other.run_id)
                WHERE (other.wid,other.session_key)=(w.wid,w.session_key) AND other.id<>w.id
                  AND (other.run_id=w.run_id OR other.legacy_seq>w.legacy_seq OR (ro.status IN ('active','paused')
                    AND NOT other.parked AND other.status IN ('starting','active'))))
              AND NOT EXISTS(SELECT FROM app.cli_team_runs lead
                WHERE (lead.wid,lead.lead_key)=(w.wid,w.session_key) AND lead.status IN ('active','paused'))",
            run,worker,key)==true)
    }

    pub(super) async fn team_can_assign(&mut self, run: &str) -> Result<()> {
        if one!(self, "SELECT to_jsonb(true) FROM app.cli_team_runs r
            JOIN app.cli_agent_workbench b ON b.wid=r.wid AND (b.session_key=r.lead_key OR EXISTS(
              SELECT FROM app.cli_agent_workbench_segments s WHERE (s.wid,s.workbench_id,s.session_key)=(b.wid,b.id,r.lead_key)))
            WHERE r.wid=app.current_wid() AND r.id=$1 AND (b.deleted_at IS NOT NULL OR EXISTS(
              SELECT FROM app.cli_board_changes c WHERE (c.wid,c.workbench_id)=(b.wid,b.id))) LIMIT 1",run)==true {
            return Err(CoreError::Busy)
        }
        Ok(())
    }

    pub(super) async fn team_can_use_key(&mut self, key: &str) -> Result<()> {
        if one!(self,"SELECT to_jsonb(true) FROM app.cli_agent_workbench b
            WHERE b.wid=app.current_wid() AND (b.session_key=$1 OR EXISTS(
              SELECT FROM app.cli_agent_workbench_segments s WHERE (s.wid,s.workbench_id,s.session_key)=(b.wid,b.id,$1)))
            AND (b.deleted_at IS NOT NULL OR EXISTS(SELECT FROM app.cli_board_changes c
                WHERE (c.wid,c.workbench_id)=(b.wid,b.id))) LIMIT 1",key)==true {
            return Err(CoreError::Busy)
        }
        Ok(())
    }
    pub(super) async fn team_session_available(&mut self, key: &str) -> Result<bool> {
        Ok(one!(self,"SELECT to_jsonb(true) FROM app.cli_agent_sessions x
          WHERE x.wid=app.current_wid() AND x.key=$1 AND x.hidden=0 AND x.state<>'stopped'
            AND NOT EXISTS(SELECT FROM app.cli_agent_workbench b WHERE b.wid=x.wid
              AND (b.session_key=x.key OR EXISTS (SELECT FROM app.cli_agent_workbench_segments g
                  WHERE (g.wid,g.workbench_id,g.session_key)=(b.wid,b.id,x.key)))
              AND (b.deleted_at IS NOT NULL OR b.archived<>0 OR b.session_key IS DISTINCT FROM x.key
                OR b.active_account_id IS NOT NULL AND b.active_account_id IS DISTINCT FROM x.account_id
                OR EXISTS(SELECT FROM app.cli_board_changes c WHERE (c.wid,c.workbench_id)=(b.wid,b.id))))",key)==true)
    }
    /// Include prior assignments and explicit child boards, even if the team
    /// has finished. Being in the same directory never establishes ownership.
    pub async fn team_workers(&mut self, leads: &[String], delete: bool) -> Result<Vec<String>> {
        const LIMIT: usize = 1000;
        if leads.is_empty() || leads.iter().any(String::is_empty) {
            return Err(CoreError::Invalid);
        }
        if leads.len() > LIMIT {
            return Err(CoreError::TooLarge);
        }
        self.lock_workflow().await?;
        let (keys, conflict, busy): (Vec<String>, bool, bool) =
            sqlx::query_as(include_str!("workers.sql"))
                .bind(leads)
                .bind(leads.last())
                .bind(delete)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
        if keys.len() > LIMIT {
            return Err(CoreError::TooLarge);
        }
        if conflict {
            return Err(CoreError::Conflict);
        }
        if busy {
            return Err(CoreError::Busy);
        }
        // A direct child deletion can miss a starting worker whose session
        // has only been reserved. Recheck the same keys on both sides of D25.
        if delete
            && one!(
                self,
                "SELECT to_jsonb(true) FROM app.cli_team_worker_pool
            WHERE wid=app.current_wid() AND state='reserved'
              AND (session_key=ANY($1) OR session_key=ANY($2) OR lead_key=ANY($1)) LIMIT 1",
                leads,
                &keys
            ) == true
        {
            return Err(CoreError::Busy);
        }
        Ok(keys)
    }

    /// Called after D25 removed the native sessions but before commit. Archive
    /// and restore are reversible and must never cancel a run.
    pub async fn team_lifecycle(
        &mut self,
        cipher: &WorkspaceCipher,
        action: &str,
        result: &V,
    ) -> Result<()> {
        if action != "sessions/delete" {
            return Ok(());
        }
        let keys: Vec<String> = serde_json::from_value(result["deletedKeys"].clone())
            .map_err(|_| CoreError::Invalid)?;
        if result["deleted"] != true || keys.is_empty() {
            return Err(CoreError::Invalid);
        }
        let now = self.team_time().await?;
        let runs=rows!(self,"SELECT to_jsonb(id) FROM app.cli_team_runs WHERE wid=app.current_wid() AND lead_key=ANY($1)
           AND status IN ('active','paused') ORDER BY id FOR UPDATE",&keys);
        for run in &runs {
            self.team_cancel(cipher, run.as_str().ok_or(CoreError::Invalid)?, now)
                .await?;
        }
        // A direct child deletion has no lead in deletedKeys. Release its
        // holds before retiring it, and leave the lead and its other seats live.
        let holds=rows!(self,"SELECT jsonb_build_array(session_key,request_id) FROM (
            SELECT session_key,request_id FROM app.cli_team_approvals WHERE wid=app.current_wid() AND session_key=ANY($1) AND state<>'closed'
            UNION SELECT session_key,request_id FROM app.bot_cli_approvals WHERE wid=app.current_wid() AND session_key=ANY($1) AND state<>'closed'
            ) a",&keys);
        for h in holds {
            self.team_request_closed(
                h[0].as_str().ok_or(CoreError::Invalid)?,
                h[1].as_str().ok_or(CoreError::Invalid)?,
            )
            .await?;
        }
        let workers=rows!(self,"SELECT to_jsonb(w) FROM app.cli_team_workers w JOIN app.cli_team_runs r ON (w.wid,w.run_id)=(r.wid,r.id)
            WHERE w.wid=app.current_wid() AND w.session_key=ANY($1) AND w.status<>'stopped' AND r.status IN ('active','paused')
            ORDER BY w.id FOR UPDATE OF w",&keys);
        for w in &workers {
            self.team_retire(cipher, w, now).await?;
            self.team_notice(
                cipher,
                s(w, "run_id"),
                &format!("工人 {} 的会话已删除，已停止派工。", s(w, "name")),
                now,
            )
            .await?;
        }
        let cancelled=rows!(self,"UPDATE app.bot_cli_dispatches SET status='cancelled',send_uncertain=false,
            answer_ref=NULL,answer_text=NULL,answer_at=NULL,answered_id=NULL,shots_off=1,shots_json=NULL,updated_at=$2
            WHERE wid=app.current_wid() AND session_key=ANY($1) AND status IN ('running','needs_user','reviewing')
            RETURNING to_jsonb(id)",&keys,now);
        for id in &cancelled {
            let id = id.as_str().ok_or(CoreError::Invalid)?;
            self.team_close_scope(closure::Scope::Dispatch(id), now)
                .await?;
            self.team_release_dispatch(cipher, id, now).await?;
        }
        let removed = exec!(
            self,
            "DELETE FROM app.cli_team_worker_pool
            WHERE wid=app.current_wid() AND (lead_key=ANY($1) OR session_key=ANY($1))",
            &keys
        );
        if removed > 0 || !runs.is_empty() || !workers.is_empty() || !cancelled.is_empty() {
            self.team_changed(now).await?
        }
        Ok(())
    }
}

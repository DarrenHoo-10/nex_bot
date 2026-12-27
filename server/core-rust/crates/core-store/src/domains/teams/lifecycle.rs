//! D25 holds the workflow lock from planning through acquiring the board
//! guards. They persist across the device round trip, including a lost reply.
use super::*;
use std::collections::BTreeSet;

impl PgWrite {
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

    /// Include prior assignments and explicit child boards, even if the team
    /// has finished. Being in the same directory never establishes ownership.
    pub async fn team_workers(&mut self, leads: &[String], delete: bool) -> Result<Vec<String>> {
        if leads.is_empty() || leads.iter().any(String::is_empty) {
            return Err(CoreError::Invalid);
        }
        if delete && one!(self,"SELECT to_jsonb(true) FROM app.cli_team_runs r
            JOIN app.cli_team_workers w ON (w.wid,w.run_id)=(r.wid,r.id)
            JOIN app.cli_team_dispatches d ON (d.wid,d.worker_id)=(w.wid,w.id)
            WHERE r.wid=app.current_wid() AND r.lead_key=ANY($1) AND d.status IN ('starting','unknown') LIMIT 1",leads)==true {
            return Err(CoreError::Busy)
        }
        let mut targets:BTreeSet<String>=sqlx::query_scalar::<_,String>(
            "SELECT DISTINCT w.session_key FROM app.cli_team_workers w
             JOIN app.cli_team_runs r ON (w.wid,w.run_id)=(r.wid,r.id)
             WHERE r.wid=app.current_wid() AND r.lead_key=ANY($1) AND w.session_key IS NOT NULL
             AND NOT EXISTS(SELECT FROM app.cli_agent_workbench b WHERE b.wid=w.wid AND b.deleted_at IS NOT NULL
                AND (b.session_key=w.session_key OR EXISTS (SELECT FROM app.cli_agent_workbench_segments s
                  WHERE (s.wid,s.workbench_id,s.session_key)=(b.wid,b.id,w.session_key)))
                AND NOT EXISTS(SELECT FROM app.cli_agent_sessions x WHERE (x.wid,x.key)=(w.wid,w.session_key)))")
            .bind(leads).fetch_all(self.connection()).await.map_err(db_error)?.into_iter().collect();
        let parent = self
            .cli_resolve_board(leads.last().ok_or(CoreError::Invalid)?)
            .await?;
        if let Some(b) = &parent {
            let mut actual = self.cli_board_keys(b).await?;
            actual.sort();
            let mut given = leads.to_vec();
            given.sort();
            if given != actual {
                return Err(CoreError::Conflict);
            }
            for child in rows!(
                self,
                "SELECT to_jsonb(b) FROM app.cli_agent_workbench b WHERE wid=app.current_wid()
                AND parent_id=$1 AND kind='worker' AND deleted_at IS NULL",
                s(b, "id")
            ) {
                targets.extend(self.cli_board_keys(&child).await?);
            }
        }
        let mut all = BTreeSet::new();
        for k in &targets {
            if let Some(b) = self.cli_resolve_board(k).await? {
                if matches!(s(&b, "kind"), "fork" | "side")
                    || b["parent_id"].is_string()
                        && parent.as_ref().is_none_or(|p| p["id"] != b["parent_id"])
                {
                    return Err(CoreError::Conflict);
                }
                all.extend(self.cli_board_keys(&b).await?);
            }
            all.insert(k.clone());
        }
        let keys = all.into_iter().collect::<Vec<_>>();
        if keys.iter().any(|k|leads.contains(k)) || one!(self,
            "SELECT to_jsonb(EXISTS(SELECT FROM app.cli_team_runs r WHERE r.wid=app.current_wid() AND r.lead_key=ANY($1))
              OR EXISTS(SELECT FROM app.cli_team_workers w JOIN app.cli_team_runs r ON (w.wid,w.run_id)=(r.wid,r.id)
                WHERE w.wid=app.current_wid() AND w.session_key=ANY($1) AND NOT r.lead_key=ANY($2)))", &keys,leads)==true {
            return Err(CoreError::Conflict)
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
        if !runs.is_empty() {
            self.team_changed(now).await?
        }
        Ok(())
    }
}

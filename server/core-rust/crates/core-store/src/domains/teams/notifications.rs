use super::*;
impl PgRead {
    pub async fn team_device_config(&mut self, device: &str) -> Result<V> {
        if !matches!(self.context().principal(), Principal::Job(_))
            && !matches!(self.context().principal(),Principal::Device(id)if id==device)
        {
            return Err(CoreError::Forbidden);
        }
        let cfg = self.team_settings().await?;
        let leads = rows!(
            self,
            "SELECT jsonb_build_object('id',r.id,'lead',CASE WHEN r.device_id=$1 THEN r.lead_key END) FROM app.cli_team_runs r WHERE r.wid=app.current_wid() AND r.status IN ('active','paused') AND (r.device_id=$1 OR EXISTS(SELECT FROM app.cli_team_workers w WHERE (w.wid,w.run_id)=(r.wid,r.id) AND w.device_id=$1)) ORDER BY r.created_at DESC,r.legacy_seq DESC LIMIT 200",
            device
        );
        let workers = rows!(
            self,
            "SELECT DISTINCT to_jsonb(w.session_key) FROM app.cli_team_workers w JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id) WHERE w.wid=app.current_wid() AND w.device_id=$1 AND w.status='active' AND w.session_key IS NOT NULL AND r.status IN ('active','paused') ORDER BY 1 LIMIT 4000",
            device
        );
        let strip = |v: &V| {
            v.as_str()
                .and_then(|key| key.split_once(':'))
                .filter(|(d, _)| *d == device)
                .map(|(_, reference)| reference.to_owned())
        };
        let active_leads = leads
            .iter()
            .filter_map(|r| strip(&r["lead"]))
            .collect::<Vec<_>>();
        let active_workers = workers.iter().filter_map(strip).collect::<Vec<_>>();
        let runs = leads.iter().map(|r| &r["id"]).collect::<Vec<_>>();
        Ok(
            json!({"type":"cli.team.config","config":{"dispatchMode":cfg["dispatchMode"],"allowNexInAsk":cfg["allowNexInAsk"],"networkProxy":cfg["networkProxy"],"crossDevice":true,"activeLeadRefs":active_leads,"activeWorkerRefs":active_workers,"activeTeamRuns":runs}}),
        )
    }
    pub async fn team_updates(
        &mut self,
        cipher: &WorkspaceCipher,
        facts: &Snapshot,
    ) -> Result<Option<V>> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        let changes = rows!(
            self,
            "SELECT to_jsonb(n) FROM app.cli_team_notifications n WHERE n.wid=app.current_wid() ORDER BY due_ms,run_id LIMIT 10"
        );
        if changes.is_empty() {
            return Ok(None);
        }
        let mut frames = vec![];
        let mut devices = vec![];
        for notice in &changes {
            let id = s(notice, "run_id");
            if id.is_empty() {
                continue;
            }
            let r = one!(
                self,
                "SELECT to_jsonb(r) FROM app.cli_team_runs r WHERE wid=app.current_wid() AND id=$1",
                id
            );
            if !r.is_null() {
                let view = self.team_view(&r, cipher, facts, false).await?;
                frames.push(json!({"type":"cli.team","run":view}));
            }
        }
        for d in &facts.devices {
            if d["online"] == true && d["team"] != false {
                let key = s(d, "id");
                let config = self.team_device_config(key).await?;
                devices.push(json!({"deviceId":key,"frame":config}));
            }
        }
        Ok(Some(
            json!({"versions":changes,"owner":frames,"devices":devices,"attention":true,"board":true}),
        ))
    }
}
impl PgWrite {
    pub async fn team_ack_updates(&mut self, versions: &V) -> Result<()> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        self.lock_workflow().await?;
        exec!(
            self,
            "DELETE FROM app.cli_team_notifications n USING jsonb_to_recordset($1) AS sent(run_id text,revision uuid) WHERE n.wid=app.current_wid() AND (n.run_id,n.revision)=(sent.run_id,sent.revision)",
            versions
        );
        Ok(())
    }
}

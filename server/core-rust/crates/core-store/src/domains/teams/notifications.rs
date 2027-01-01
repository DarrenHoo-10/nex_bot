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
        exec!(
            self,
            "DELETE FROM app.cli_team_notifications n USING jsonb_to_recordset($1) AS sent(run_id text,revision uuid) WHERE n.wid=app.current_wid() AND (n.run_id,n.revision)=(sent.run_id,sent.revision)",
            versions
        );
        Ok(())
    }
}
// Mobile completion candidates are already scoped to the D25 attention frame.
// A worker remains internal after its run, regardless of the visible team tree.
// An ended bot dispatch still owns a turn that ended during that dispatch.
pub(super) const MOBILE_ROOTS: &str = "
    SELECT NOT EXISTS (
        SELECT FROM app.cli_team_workers w
        WHERE w.wid=app.current_wid() AND w.session_key=c.session_key
    ) AND NOT EXISTS (
        SELECT FROM app.cli_team_worker_pool tp
        WHERE tp.wid=app.current_wid() AND tp.session_key=c.session_key
    ) AND NOT EXISTS (
        SELECT FROM app.bot_cli_dispatches d
        WHERE d.wid=app.current_wid() AND d.session_key=c.session_key
          AND (d.status IN ('running','needs_user')
               OR (d.created_at<=c.ended_at AND d.updated_at>=c.ended_at))
    )
    FROM unnest($1::text[],$2::bigint[]) WITH ORDINALITY c(session_key,ended_at,pos)
    ORDER BY c.pos";

impl<M: Send> PgTx<M> {
    /// D25 calls this in its existing job transaction after cli_mobile_batch
    /// and before cli_finish. A delayed push job can repeat it in PgRead.
    /// Remove the original batch first so any error leaves no unfiltered data.
    pub async fn team_filter_mobile_completions(&mut self, frame: &mut V) -> Result<()> {
        let frame = frame.as_object_mut().ok_or(CoreError::Invalid)?;
        let Some(batch) = frame.remove("mobileCompletions") else {
            return Ok(());
        };
        if !matches!(self.context().principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        let V::Array(mut items) = batch else {
            return Err(CoreError::Invalid);
        };
        items.retain(|item| {
            panel::valid_key(s(item, "key"))
                && matches!(s(item, "phase"), "done" | "error" | "asked")
                && item["since"].as_i64().is_some_and(|at| at >= 0)
        });
        if items.is_empty() {
            return Ok(());
        }
        let (keys, times): (Vec<_>, Vec<_>) = items
            .iter()
            .map(|item| (s(item, "key"), item["since"].as_i64().unwrap_or_default()))
            .unzip();
        let allowed: Vec<bool> = sqlx::query_scalar(MOBILE_ROOTS)
            .bind(keys)
            .bind(times)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        if allowed.len() != items.len() {
            return Err(CoreError::Internal);
        }
        let mut allowed = allowed.into_iter();
        items.retain(|_| allowed.next() == Some(true));
        if !items.is_empty() {
            frame.insert("mobileCompletions".into(), V::Array(items));
        }
        Ok(())
    }
}

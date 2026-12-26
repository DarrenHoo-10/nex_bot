use super::*;
impl PgRead {
    pub async fn team_capture_plan(&mut self, key: &str, at: i64, body: &str) -> Result<Option<V>> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        let d = one!(
            self,
            "SELECT jsonb_build_object('dir',shots_dir,'known',shots_json) FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND session_key=$1 AND sent_at=$2 AND status='running' AND shots_dir IS NOT NULL AND shots_off=0",
            key,
            at
        );
        if d.is_null() {
            return Ok(None);
        }
        let (_, entries) = shots::split(body, s(&d, "dir"));
        Ok((!entries.is_empty()).then(||json!({"key":key,"at":at,"dir":d["dir"],"entries":entries,"known":parse(&d,"known")})))
    }
}
impl PgWrite {
    pub async fn team_forget_task(&mut self, task: &str) -> Result<()> {
        core_domain::domains::routines::trusted(self.context())?;
        self.lock_workflow().await?;
        exec!(
            self,
            "UPDATE app.bot_cli_dispatches SET shots_json=NULL,shots_off=1 WHERE wid=app.current_wid() AND shots_off=0 AND shots_tasks_json::jsonb ? $1",
            task
        );
        exec!(
            self,
            "DELETE FROM app.bot_cli_tool_records WHERE wid=app.current_wid() AND task_id=$1",
            task
        );
        Ok(())
    }
    pub(super) async fn team_save_pictures(
        &mut self,
        port: &dyn BotInputs<PgWrite>,
        d: &V,
        batch: shots::Batch,
    ) -> Result<Option<String>> {
        if d["session_key"] != batch.session
            || d["sent_at"] != batch.at
            || d["shots_off"] != 0
            || d["shots_dir"] != batch.dir
        {
            return Ok(None);
        }
        let prior = parse(d, "shots_json");
        let old = prior.as_array().map(Vec::as_slice).unwrap_or_default();
        let mut taken = vec![];
        for pair in batch.images.into_iter().take(3) {
            let mut item = json!({"name":pair.name,"at":batch.at});
            for (kind, shot) in [("after", pair.after), ("before", pair.before)] {
                if kind == "before"
                    && old
                        .iter()
                        .any(|prev| prev["name"] == pair.name && prev["before"].is_object())
                {
                    continue;
                }
                if let Some(img) = shot {
                    let id = port.save_shot(self, &batch.session, &img).await?;
                    item[kind] = json!({"id":id,"width":img.width,"height":img.height});
                }
            }
            if item["after"].is_object() || item["before"].is_object() {
                taken.push(item)
            }
        }
        Ok((!taken.is_empty()).then(|| json!(shots::merge(old, &taken)).to_string()))
    }
}

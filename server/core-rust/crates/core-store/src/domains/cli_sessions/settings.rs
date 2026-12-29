use super::*;
pub fn scope(cwd: &str) -> String {
    let s = cwd.replace('\\', "/");
    let path = s.trim_end_matches('/');
    if path.is_empty() {
        "/".into()
    } else if s.as_bytes().get(1) == Some(&b':') || s.starts_with("//") {
        path.to_lowercase()
    } else {
        path.into()
    }
}
fn defaults() -> Value {
    json!({"transientRetry":true,"usageLimit":false,"wakeup":false,"triage":false,"decide":false,"wake":false})
}
impl<M> PgTx<M> {
    pub async fn cli_settings(&mut self, path: &str) -> Result<Value> {
        match path {
            "pause" => Ok(json!({"paused":self.cli_paused().await?})),
            "next-step/settings" => Ok(
                json!({"enabled":sqlx::query_scalar::<_,bool>("SELECT enabled=1 FROM app.cli_next_step_settings WHERE wid=app.current_wid() AND id=1").fetch_optional(self.connection()).await.map_err(db_error)?.unwrap_or(false)}),
            ),
            "supervision" => {
                let rows:Vec<(String,Value)>=sqlx::query_as("SELECT scope,settings_json::jsonb FROM app.cli_agent_supervision WHERE wid=app.current_wid() AND scope<>'__pause__' ORDER BY scope LIMIT 1000").fetch_all(self.connection()).await.map_err(db_error)?;
                let mut global = json!({});
                let mut workspaces = vec![];
                for (k, v) in rows {
                    if k == "*" {
                        global = v["settings"].clone()
                    } else {
                        workspaces.push(v)
                    }
                }
                let actions:Vec<Value>=sqlx::query_scalar("SELECT jsonb_strip_nulls(jsonb_build_object('id',id,'key',session_key,'turn',turn,'endedAt',ended_at,'kind',kind,'attempt',attempt,'dueAt',due_at,'status',status,'reason',reason,'createdAt',created_at,'finishedAt',finished_at)) FROM app.cli_agent_supervision_actions WHERE wid=app.current_wid() ORDER BY created_at DESC,legacy_seq DESC LIMIT 20").fetch_all(self.connection()).await.map_err(db_error)?;
                Ok(
                    json!({"defaults":defaults(),"global":global,"workspaces":workspaces,"actions":actions}),
                )
            }
            "translation-settings" | "summary-settings" => {
                let row:Option<(Option<String>,Option<String>,i64)>=sqlx::query_as(if path=="summary-settings"{"SELECT connection_id,model,version FROM app.cli_summary_settings WHERE wid=app.current_wid() AND id=1"}else{"SELECT connection_id,model,version FROM app.cli_translation_settings WHERE wid=app.current_wid() AND id=1"}).fetch_optional(self.connection()).await.map_err(db_error)?;
                let (id, model, version) = row.unwrap_or_default();
                Ok(
                    json!({"selection":id.zip(model).map(|(id,m)|json!({"connectionId":id,"model":m})),"version":version}),
                )
            }
            _ => Err(CoreError::Invalid),
        }
    }
    pub async fn cli_summary(&mut self, key: &str, c: &WorkspaceCipher) -> Result<Value> {
        let row:Option<(String,i64)>=sqlx::query_as("SELECT summary_json,generated_at FROM app.cli_agent_summaries WHERE wid=app.current_wid() AND session_key=$1 AND summary_json IS NOT NULL AND generated_at IS NOT NULL").bind(key).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some((data, ts)) = row {
            let mut v: Value = c.decrypt_json(&data)?;
            if !v.is_object() {
                return Err(CoreError::Invalid);
            }
            v["generatedAt"] = json!(ts);
            return Ok(json!({"summary":v}));
        }
        Ok(json!({}))
    }
    pub async fn cli_source(
        &mut self,
        key: &str,
        item: &str,
        c: &WorkspaceCipher,
    ) -> Result<Value> {
        let s:String=sqlx::query_scalar("SELECT body FROM app.cli_current_conversation WHERE wid=app.current_wid() AND session_key=$1 AND item_id=$2 UNION ALL SELECT body FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 AND item_id=$2 LIMIT 1")
 .bind(key).bind(item).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        c.decrypt_json(&s)
    }
}
impl PgWrite {
    async fn cancel_disabled(&mut self, changed: &str, now: i64) -> Result<()> {
        // Inspect only pending actions. Project settings override the global
        // defaults even when the changed scope is global.
        let mut after = 0_i64;
        loop {
            let rows:Vec<(i64,String,String,String,Option<String>,String)>=sqlx::query_as(
                "SELECT a.legacy_seq,a.id,a.session_key,a.kind,a.reason,s.cwd
                 FROM app.cli_agent_supervision_actions a JOIN app.cli_agent_sessions s ON s.wid=a.wid AND s.key=a.session_key
                 WHERE a.wid=app.current_wid() AND a.status='pending' AND a.legacy_seq>$1 ORDER BY a.legacy_seq LIMIT 64")
                .bind(after).fetch_all(self.connection()).await.map_err(db_error)?;
            let mut cancel = Vec::new();
            for (seq, id, key, kind, reason, cwd) in &rows {
                after = *seq;
                if changed != "*" && changed != scope(cwd) {
                    continue;
                }
                let p = self.cli_policy(key).await?;
                let allowed = match kind.as_str() {
                    "retry" => p["transientRetry"] == true,
                    "usage_limit" => p["usageLimit"] == true,
                    "wakeup" if reason.as_deref().is_some_and(|s| s.starts_with("triage:")) => {
                        p["triage"] == true && p["wake"] == true
                    }
                    "wakeup" => {
                        p["wakeup"] == true
                            || p["triage"] == true && (p["wake"] == true || p["decide"] == true)
                    }
                    _ => false,
                };
                if !allowed {
                    cancel.push(id.clone())
                }
            }
            if !cancel.is_empty() {
                sqlx::query("UPDATE app.cli_agent_supervision_actions SET status='cancelled',reason='disabled',finished_at=$2 WHERE wid=app.current_wid() AND id=ANY($1) AND status='pending'")
                    .bind(&cancel).bind(now).execute(self.connection()).await.map_err(db_error)?;
                sqlx::query("UPDATE app.cli_tasks SET state='failed',updated_at=$2 WHERE wid=app.current_wid() AND kind='supervision' AND source_key=ANY($1) AND state='pending'")
                    .bind(&cancel).bind(now).execute(self.connection()).await.map_err(db_error)?;
            }
            if rows.len() < 64 {
                return Ok(());
            }
        }
    }
    pub async fn cli_set(&mut self, path: &str, b: &Value) -> Result<()> {
        let now = now_ms();
        match path {
            "pause" | "supervision" => {
                let (scope, value) = if path == "pause" {
                    (
                        "__pause__".to_string(),
                        json!({"paused":b["paused"].as_bool().ok_or(CoreError::Invalid)?}),
                    )
                } else {
                    let cwd = b
                        .get("cwd")
                        .map(|s| s.as_str().ok_or(CoreError::Invalid))
                        .transpose()?;
                    if cwd.is_some_and(|s| {
                        s.len() > 4096
                            || !(s.starts_with('/')
                                || s.starts_with(r"\\")
                                || s.as_bytes().get(1) == Some(&b':'))
                    }) {
                        return Err(CoreError::Invalid);
                    }
                    let key = cwd.map(scope).unwrap_or_else(|| "*".into());
                    if b.get("settings") == Some(&Value::Null) && cwd.is_some() {
                        sqlx::query("DELETE FROM app.cli_agent_supervision WHERE wid=app.current_wid() AND scope=$1").bind(&key).execute(self.connection()).await.map_err(db_error)?;
                        return self.cancel_disabled(&key, now).await;
                    }
                    let settings = b["settings"].as_object().ok_or(CoreError::Invalid)?;
                    if settings
                        .iter()
                        .any(|(k, v)| defaults().get(k).is_none() || !v.is_boolean())
                    {
                        return Err(CoreError::Invalid);
                    }
                    let mut v = json!({"settings":settings});
                    if let Some(s) = cwd {
                        v["cwd"] = json!(s)
                    }
                    (key, v)
                };
                sqlx::query("INSERT INTO app.cli_agent_supervision AS old(wid,scope,settings_json,updated_at) VALUES(app.current_wid(),$1,$2,$3)
 ON CONFLICT(wid,scope) DO UPDATE SET settings_json=CASE WHEN excluded.scope='__pause__' THEN excluded.settings_json ELSE jsonb_set(excluded.settings_json::jsonb,'{settings}',coalesce(old.settings_json::jsonb->'settings','{}'::jsonb)||(excluded.settings_json::jsonb->'settings'))::text END,updated_at=$3")
 .bind(&scope).bind(value.to_string()).bind(now).execute(self.connection()).await.map_err(db_error)?;
                if path == "pause" && value["paused"] == true {
                    sqlx::query(
                        "UPDATE app.approval_reviews SET deadline=0 WHERE wid=app.current_wid()",
                    )
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                    self.notify_on_commit(core_domain::domains::approvals::REVIEW);
                }
                if path == "supervision" {
                    self.cancel_disabled(&scope, now).await?;
                }
            }
            "next-step/settings" => {
                let enabled = b["enabled"].as_bool().ok_or(CoreError::Invalid)?;
                sqlx::query("INSERT INTO app.cli_next_step_settings(wid,id,enabled,updated_at) VALUES(app.current_wid(),1,$1,$2) ON CONFLICT(wid,id) DO UPDATE SET enabled=$1,updated_at=$2")
 .bind(i64::from(enabled)).bind(now).execute(self.connection()).await.map_err(db_error)?;
                if !enabled {
                    sqlx::query("DELETE FROM app.cli_tasks WHERE wid=app.current_wid() AND kind='next_step' AND state='pending'").execute(self.connection()).await.map_err(db_error)?;
                }
            }
            "summary-settings" | "translation-settings" => {
                let ver = counter(&b["version"])?;
                if self.cli_settings(path).await?["version"] != ver {
                    return Err(CoreError::Conflict);
                }
                let selection = b.get("selection").ok_or(CoreError::Invalid)?;
                let (id, model) = if selection.is_null() {
                    (None, None)
                } else {
                    (
                        Some(field(selection, "connectionId")?),
                        Some(field(selection, "model")?),
                    )
                };
                let sql = if path == "summary-settings" {
                    "INSERT INTO app.cli_summary_settings AS old(wid,id,connection_id,model,version) VALUES(app.current_wid(),1,$1,$2,$3) ON CONFLICT(wid,id) DO UPDATE SET connection_id=$1,model=$2,version=$3 WHERE old.version=$4"
                } else {
                    "INSERT INTO app.cli_translation_settings AS old(wid,id,connection_id,model,version) VALUES(app.current_wid(),1,$1,$2,$3) ON CONFLICT(wid,id) DO UPDATE SET connection_id=$1,model=$2,version=$3 WHERE old.version=$4"
                };
                if sqlx::query(sql)
                    .bind(id)
                    .bind(model)
                    .bind(ver + 1)
                    .bind(ver)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?
                    .rows_affected()
                    != 1
                {
                    return Err(CoreError::Conflict);
                }
                if path == "translation-settings" {
                    sqlx::query(
                        "DELETE FROM app.cli_agent_translations WHERE wid=app.current_wid()",
                    )
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                }
            }
            _ => return Err(CoreError::Invalid),
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scopes() {
        assert_eq!(scope("C:\\ABC\\"), "c:/abc");
        assert_eq!(scope("/ABC///"), "/ABC");
        assert_eq!(scope("/"), "/")
    }
}

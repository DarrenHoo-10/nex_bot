use super::*;
impl<M> PgTx<M> {
    pub async fn cli_next_context(
        &mut self,
        key: &str,
        c: &WorkspaceCipher,
    ) -> Result<(Value, Vec<Value>)> {
        let mut session = self
            .cli_list(Some(key))
            .await?
            .pop()
            .ok_or(CoreError::NotFound)?;
        let mut rows:Vec<String>=sqlx::query_scalar("SELECT body FROM app.cli_current_conversation WHERE wid=app.current_wid() AND session_key=$1 ORDER BY seq DESC,ts DESC,legacy_seq DESC LIMIT 24")
            .bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        if rows.is_empty() {
            rows=sqlx::query_scalar("SELECT body FROM app.cli_agent_items WHERE wid=app.current_wid() AND session_key=$1 ORDER BY seq DESC,ts DESC,legacy_seq DESC LIMIT 24")
            .bind(key).fetch_all(self.connection()).await.map_err(db_error)?;
        }
        let items = rows
            .into_iter()
            .rev()
            .map(|body| c.decrypt_json::<Value>(&body))
            .collect::<Result<Vec<_>>>()?;
        let ledger:Option<(String,String,i64)>=sqlx::query_as("SELECT turn_id,outcome,started_at FROM app.cli_agent_turns WHERE wid=app.current_wid() AND session_key=$1 ORDER BY started_at DESC,legacy_seq DESC LIMIT 1")
            .bind(key).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some((turn, outcome, at)) = ledger {
            session["ledger"] = json!({"id":turn,"outcome":outcome,"at":at})
        }
        Ok((session, items))
    }
    pub async fn cli_native(&mut self, key: &str, turn: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_native_suggestions WHERE wid=app.current_wid() AND session_key=$1 AND turn_id=$2)")
            .bind(key).bind(turn).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn cli_step_cooling(&mut self, key: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_tasks WHERE wid=app.current_wid() AND session_key=$1 AND kind='next_step' AND state='done' AND updated_at>$2 AND result IS NOT NULL)")
            .bind(key).bind(now_ms()-18000).fetch_one(self.connection()).await.map_err(db_error)
    }
}
impl PgWrite {
    pub async fn cli_pin_suggestion(
        &mut self,
        t: &Task,
        turn: &str,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let mut input = t.input.clone();
        input["sourceTurnId"] = json!(turn);
        let changed=sqlx::query("UPDATE app.cli_tasks SET input=$3 WHERE wid=app.current_wid() AND kind='next_step' AND source_key=$1 AND session_key=$2 AND state='running' AND attempts=$4")
            .bind(&t.source).bind(&t.key).bind(c.encrypt_json(&input)?).bind(t.attempt).execute(self.connection()).await.map_err(db_error)?;
        if changed.rows_affected() != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    pub async fn cli_accept_native(
        &mut self,
        key: &str,
        turn: &str,
        text: &str,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        sqlx::query("INSERT INTO app.cli_native_suggestions(wid,session_key,turn_id,body,received_at) VALUES(app.current_wid(),$1,$2,$3,$4)
            ON CONFLICT(wid,session_key) DO UPDATE SET turn_id=excluded.turn_id,body=excluded.body,received_at=excluded.received_at")
            .bind(key).bind(turn).bind(c.encrypt(text)?).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}

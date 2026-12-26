use super::*;

impl PgWrite {
    /// Return false for a duplicate or stale end from a previous sync.
    pub async fn cli_accept_end(&mut self, key: &str, v: &Value) -> Result<bool> {
        let at = counter(&v["endedAt"])?;
        let turn = counter(&v["turn"])?;
        let n=sqlx::query("INSERT INTO app.cli_turn_end AS old(wid,session_key,turn,ended_at)
        VALUES(app.current_wid(),$1,$2,$3) ON CONFLICT(wid,session_key) DO UPDATE SET turn=$2,ended_at=$3
        WHERE (old.ended_at,old.turn)<($3,$2)")
        .bind(key).bind(turn).bind(at).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() == 0 {
            return Ok(false);
        }
        sqlx::query("DELETE FROM app.cli_turn_wait WHERE wid=app.current_wid() AND session_key=$1 AND (turn IS NULL OR turn=$2)").bind(key).bind(turn).execute(self.connection()).await.map_err(db_error)?;
        if v["reason"] == "error"
            && matches!(
                session_key(key).and_then(|(_, r)| r.split(':').next()),
                Some("agy" | "zcode" | "pi")
            )
        {
            sqlx::query("UPDATE app.cli_agent_queue_state q SET paused=1,pause_reason='failed',updated_at=$2
            WHERE wid=app.current_wid() AND session_key=$1 AND paused=0 AND EXISTS(SELECT FROM app.cli_agent_outbox o WHERE o.wid=q.wid AND o.workbench_id=q.workbench_id AND o.status='pending')")
            .bind(key).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(true)
    }
}

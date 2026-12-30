use super::*;

impl<M> PgTx<M> {
    /// Same four fields as Section::Overview.cliAgents. Device availability
    /// comes from synchronized links, never a stale persisted online flag.
    pub async fn cli_overview(&mut self, online: &[String], archived: &[String]) -> Result<Value> {
        let now = now_ms();
        let mut v:Value=sqlx::query_scalar("WITH asked AS (
            SELECT session_key FROM app.cli_agent_requests
            WHERE wid=app.current_wid() AND status='pending' AND NOT team_held AND expires_at>$3
            UNION
            SELECT substr(requester, 5) AS session_key FROM app.vault_requests
            WHERE wid=app.current_wid() AND status='pending' AND expires_at>$3
              AND cli_request_id IS NOT NULL AND cli_request_id<>''
              AND requester LIKE 'cli:%'
        ), active AS (
            SELECT key,state FROM app.cli_agent_sessions
            WHERE wid=app.current_wid() AND device_id=ANY($1) AND hidden=0 AND state IN ('running','waiting')
            UNION
            SELECT s.key,s.state FROM app.cli_agent_sessions s JOIN asked a ON a.session_key=s.key
            WHERE s.wid=app.current_wid() AND s.device_id=ANY($1) AND s.hidden=0
        ), visible AS (
            SELECT (state='waiting' OR a.session_key IS NOT NULL) AS waiting
            FROM active s LEFT JOIN asked a ON s.key=a.session_key
            WHERE NOT s.key=ANY($2)
            AND NOT EXISTS(SELECT FROM app.cli_agent_workbench w WHERE w.wid=app.current_wid() AND w.session_key=s.key AND (w.archived=1 OR w.deleted_at IS NOT NULL))
            AND NOT EXISTS(SELECT FROM app.cli_agent_workbench_segments g JOIN app.cli_agent_workbench w
                ON w.wid=g.wid AND w.id=g.workbench_id WHERE g.wid=app.current_wid() AND g.session_key=s.key AND w.session_key IS DISTINCT FROM s.key)
        ), attention AS (
            SELECT phase,turn_ended_at,seen_at,turn_reason FROM app.cli_session_attention WHERE wid=app.current_wid()
            AND phase IS NOT NULL ORDER BY phase_since DESC,session_key LIMIT 5000
        )
        SELECT jsonb_build_object('running',count(*) FILTER(WHERE NOT waiting),'waiting',count(*) FILTER(WHERE waiting),
          'needsYou',(SELECT count(*) FROM attention WHERE phase IN ('needs_you','decide') OR
             (phase='error' AND turn_ended_at>seen_at AND turn_ended_at<=$3::bigint-20000 AND turn_reason IS DISTINCT FROM 'interrupted')))
        FROM visible").bind(online).bind(archived).bind(now).fetch_one(self.connection()).await.map_err(db_error)?;
        v["paused"] = json!(self.cli_paused().await?);
        Ok(v)
    }
}

impl PgWrite {
    pub async fn cli_update_overview(
        &mut self,
        online: &[String],
        archived: &[String],
    ) -> Result<Option<Value>> {
        let value = self.cli_overview(online, archived).await?;
        sqlx::query_scalar("INSERT INTO app.cli_overview AS prev(wid,payload) VALUES(app.current_wid(),$1)
            ON CONFLICT(wid) DO UPDATE SET payload=excluded.payload WHERE prev.payload IS DISTINCT FROM excluded.payload RETURNING payload")
            .bind(value).fetch_optional(self.connection()).await.map_err(db_error)
    }
}

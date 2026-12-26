use super::*;
impl<M> PgTx<M> {
    pub async fn cli_window(
        &mut self,
        from: i64,
        to: i64,
        now: i64,
        hours: bool,
    ) -> Result<Vec<Value>> {
        sqlx::query_scalar("WITH events AS (
 SELECT session_key,started_at,ended_at,turn_id AS id,outcome,'turn' AS kind,CASE WHEN $4 THEN digest_json ELSE NULL END AS body
 FROM app.cli_agent_turns WHERE wid=app.current_wid() AND started_at<$2 AND coalesce(ended_at,$3)>$1
 UNION ALL SELECT session_key,started_at,ended_at,'span-'||id,CASE WHEN ended_at IS NULL THEN 'open' ELSE 'end' END,state,NULL
 FROM app.cli_agent_spans WHERE wid=app.current_wid() AND started_at<$2 AND coalesce(ended_at,$3)>$1),
 keys AS (SELECT session_key,max(started_at) AS latest FROM events GROUP BY session_key ORDER BY latest DESC,session_key LIMIT 200)
 SELECT to_jsonb(e)||jsonb_build_object('request',CASE WHEN $4 AND e.kind='waiting' THEN
 (SELECT summary_json FROM app.cli_agent_requests WHERE wid=app.current_wid() AND session_key=e.session_key AND created_at BETWEEN e.started_at AND coalesce(e.ended_at,$3) ORDER BY created_at DESC,id DESC LIMIT 1) END)
 FROM events e JOIN keys k USING(session_key) ORDER BY k.latest DESC,k.session_key,e.started_at,e.id LIMIT 50000")
 .bind(from).bind(to).bind(now).bind(hours).fetch_all(self.connection()).await.map_err(db_error)
    }
}

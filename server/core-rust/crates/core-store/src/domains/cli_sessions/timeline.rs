use super::*;

// Filter time windows before fetching encrypted digests. Keeping the list
// of keys independent of session listing also includes older hidden sessions.
const WINDOW:&str="
 WITH keys AS MATERIALIZED (
  SELECT session_key, max(started_at) AS latest FROM (
   SELECT session_key,started_at FROM app.cli_agent_turns
    WHERE wid=app.current_wid() AND started_at<$2 AND (ended_at>$1 OR ended_at IS NULL AND $3::bigint>$1)
   UNION ALL
   SELECT session_key,started_at FROM app.cli_agent_spans
    WHERE wid=app.current_wid() AND started_at<$2 AND (ended_at>$1 OR ended_at IS NULL AND $3::bigint>$1)
  ) x GROUP BY session_key ORDER BY latest DESC,session_key LIMIT 200
 )
 SELECT to_jsonb(e)||jsonb_build_object('session_key',k.session_key,'request',
   CASE WHEN $4 AND e.kind='waiting' THEN
    (SELECT summary_json FROM app.cli_agent_requests WHERE wid=app.current_wid() AND session_key=k.session_key
     AND created_at BETWEEN e.started_at AND coalesce(e.ended_at,$3) ORDER BY created_at DESC,id DESC LIMIT 1) END)
 FROM keys k CROSS JOIN LATERAL(
  SELECT started_at,ended_at,turn_id AS id,outcome,'turn' AS kind,CASE WHEN $4 THEN digest_json END AS body,NULL::bigint AS span_id
  FROM app.cli_agent_turns WHERE wid=app.current_wid() AND session_key=k.session_key AND started_at<$2 AND coalesce(ended_at,$3)>$1
  UNION ALL
  SELECT started_at,ended_at,'span-'||id,CASE WHEN ended_at IS NULL THEN 'open' ELSE 'end' END,state,NULL,id
  FROM app.cli_agent_spans WHERE wid=app.current_wid() AND session_key=k.session_key AND started_at<$2 AND coalesce(ended_at,$3)>$1
  OFFSET 0) e
 ORDER BY k.latest DESC,k.session_key,e.started_at,e.span_id NULLS FIRST,e.id";

const META:&str="
 SELECT jsonb_strip_nulls(jsonb_build_object('key',s.key,'state',s.state,'deviceId',s.device_id,'nativeId',s.native_id,
  'title',s.title,'lastActivityAt',s.last_activity_at,'waitingFor',s.waiting_for,
  'hasLedger',$2 AND EXISTS(SELECT 1 FROM app.cli_agent_turns WHERE wid=app.current_wid() AND session_key=s.key LIMIT 1),
  'saved',CASE WHEN $3 THEN (SELECT jsonb_build_object('data',summary_json,'generatedAt',generated_at)
   FROM app.cli_agent_summaries WHERE wid=app.current_wid() AND session_key=s.key AND summary_json IS NOT NULL AND generated_at IS NOT NULL) END))
 FROM app.cli_agent_sessions s WHERE s.wid=app.current_wid() AND s.key=ANY($1)";

impl<M> PgTx<M> {
    pub async fn cli_window(
        &mut self,
        from: i64,
        to: i64,
        now: i64,
        hours: bool,
    ) -> Result<Vec<Value>> {
        sqlx::query_scalar(WINDOW)
            .bind(from)
            .bind(to)
            .bind(now)
            .bind(hours)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }
    pub async fn cli_timeline_sessions(
        &mut self,
        keys: &[&str],
        hours: bool,
        summary: bool,
    ) -> Result<Vec<Value>> {
        if keys.len() > 200 {
            return Err(CoreError::Invalid);
        }
        sqlx::query_scalar(META)
            .bind(keys)
            .bind(hours)
            .bind(summary)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }
}
#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::*;
    use crate::{
        Store,
        postgres::fixture::{Database, call, isolated},
        test_support::workspace,
    };

    async fn scenario(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        for start in (1..=10000).step_by(250) {
            store.renew(&ctx, &f).await.unwrap();
            let end = start + 249;
            db.seed(&store,&ctx,&f,&format!("
             INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,state,last_activity_at,first_seen_at,updated_at)
             SELECT app.current_wid(),'d:pi:'||i,'d','pi',i::text,'','/demo','idle',i,1,1 FROM generate_series({start},{end}) i;
             INSERT INTO app.cli_agent_turns(wid,session_key,turn_id,started_at,ended_at,outcome,digest_json,updated_at)
             SELECT app.current_wid(),'d:pi:'||i,'turn',i,i+1,'end','synthetic',1 FROM generate_series({start},{end}) i;
             INSERT INTO app.cli_agent_spans(wid,session_key,state,started_at,ended_at)
             SELECT app.current_wid(),'d:pi:'||i,'running',i,i+1 FROM generate_series({start},{end}) i;
             INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,status,created_at,expires_at)
             SELECT app.current_wid(),i::text,'d:pi:'||i,'permission','test','synthetic','pending',i,i+10 FROM generate_series({start},{end}) i;
            ")).await;
        }
        for table in [
            "cli_agent_sessions",
            "cli_agent_turns",
            "cli_agent_spans",
            "cli_agent_requests",
        ] {
            sqlx::query(&format!("ANALYZE app.{table}"))
                .execute(&db.admin)
                .await
                .unwrap();
        }
        let mut tx = store.read(&ctx).await.unwrap();
        let sql = format!("EXPLAIN (ANALYZE,BUFFERS) {WINDOW}");
        let plan: Vec<String> = sqlx::query_scalar(&sql)
            .bind(9990_i64)
            .bind(10001_i64)
            .bind(10001_i64)
            .bind(true)
            .fetch_all(tx.connection())
            .await
            .unwrap();
        for line in plan {
            assert!(!line.contains("Seq Scan"), "{line}");
            if line.contains("Index") {
                println!("D25 timeline {line}")
            }
        }
        let rows = tx.cli_window(9990, 10001, 10001, true).await.unwrap();
        assert_eq!(rows.len(), 22);
        assert_eq!(rows[0]["session_key"], "d:pi:10000");
        assert_eq!(rows[0]["id"], "turn");
    }
    #[tokio::test]
    async fn indexed_window() {
        isolated(scenario).await
    }
}

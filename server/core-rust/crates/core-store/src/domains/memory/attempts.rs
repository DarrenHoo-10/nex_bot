//! Source rows own progress. Only a matching attempt may turn a received
//! answer into an edit. Never put prompts or raw replies in the job index.
use super::*;
use crate::domains::models::Receipt;

pub struct Claim<'a> {
    pub id: &'a str,
    pub lane: &'a str,
    pub source: &'a str,
    pub version: i64,
    pub bot: &'a str,
    pub config: i64,
    pub fingerprint: &'a str,
    pub executor: &'a str,
    pub profile: Option<i64>,
    pub worker_key: Option<&'a str>,
    pub estimate: i64,
    pub due: i64,
}

impl<M: Send> PgTx<M> {
    pub async fn next_knowledge_attempt(&mut self) -> Result<Option<Value>> {
        self.check_manager("local-owner")?;
        Ok(opt!(self, concat!("WITH active AS (
            SELECT a.*, NOT coalesce(",attempt_grant!(),",false) AS revoked
            FROM app.knowledge_attempts a LEFT JOIN app.workspace_memory_settings s ON s.wid=a.wid AND s.id=1
            WHERE a.wid=app.current_wid() AND a.status IN ('running','received'))
            SELECT to_jsonb(t)-'wid' FROM active t
            WHERE revoked OR due_at<=$1 OR (status='running' AND executor='muse')
            ORDER BY revoked DESC,(status='received') DESC,due_at,id LIMIT 1"),now()))
    }

    pub async fn muse_callback_state(&mut self, id: &str, worker: &str) -> Result<Option<Value>> {
        self.check_manager("local-owner")?;
        Ok(opt!(self,concat!("SELECT to_jsonb(a)-'wid'-'envelope' FROM app.knowledge_attempts a
         JOIN app.workspace_memory_settings s ON s.wid=a.wid AND s.id=1 AND ",attempt_grant!(),"
         JOIN app.sync_head h ON h.wid=a.wid AND h.privacy_epoch=a.privacy_epoch
         WHERE a.wid=app.current_wid() AND a.id=$1 AND a.worker_key=$2 AND a.executor='muse'
           AND s.allow_platform_muse AND s.memory_model_source='platform'
           AND (a.status='running' AND a.due_at>$3 OR a.status IN ('received','completed','failed','correcting') AND reply_digest IS NOT NULL)"),id,worker,now()))
    }
    pub async fn current_knowledge_attempt(&mut self, id: &str) -> Result<Option<Value>> {
        self.check_manager("local-owner")?;
        Ok(opt!(self,concat!("SELECT to_jsonb(a)-'wid' FROM app.knowledge_attempts a
          JOIN app.workspace_memory_settings s ON s.wid=a.wid AND s.id=1 AND ",attempt_grant!(),"
          JOIN app.sync_head h ON h.wid=a.wid AND h.privacy_epoch=a.privacy_epoch
          WHERE a.wid=app.current_wid() AND a.id=$1 AND a.status='running' AND a.due_at>$2
          AND EXISTS(SELECT FROM app.bots b WHERE b.wid=a.wid AND b.id=a.bot_id AND b.status='active')
          AND (a.lane='memory' AND EXISTS(SELECT FROM app.memory_work w WHERE w.wid=a.wid AND w.id=a.source_id AND w.bot_id=a.bot_id AND w.uncertain AND w.organizer IS NULL)
            OR a.lane='library' AND EXISTS(SELECT FROM app.memory_model_results q WHERE q.wid=a.wid AND q.request=a.source_id AND q.attempt=a.source_version AND q.author=a.bot_id AND q.status='sending'))
          "),id,now()))
    }
}

impl PgWrite {
    // The scheduler settles only the revoked attempt and its reservation.
    pub async fn settle_revoked_knowledge(&mut self, id: &str) -> Result<()> {
        self.check_manager("local-owner")?;
        if val!(
            self,
            concat!(
                "SELECT EXISTS(SELECT FROM app.knowledge_attempts a
            WHERE a.wid=app.current_wid() AND a.id=$1 AND a.status IN ('running','received')
            AND NOT EXISTS(SELECT FROM app.workspace_memory_settings s WHERE s.wid=a.wid
              AND s.id=1 AND ",
                attempt_grant!(),
                "))"
            ),
            id
        ) {
            self.cancel_forgotten_knowledge(id).await?;
        }
        Ok(())
    }

    // Also used by a device performing an authorized forget page. No need
    // to open ciphertext or re-read the forgotten material.
    pub(super) async fn cancel_forgotten_knowledge(&mut self, id: &str) -> Result<()> {
        let released: Option<(String, i64)> = sqlx::query_as(
            "WITH stopped AS (
          UPDATE app.knowledge_attempts SET status='cancelled',envelope=NULL,finished_at=$2
          WHERE wid=app.current_wid() AND id=$1 AND status IN ('running','received')
          RETURNING id,lane,source_id,source_version
        ), clear_memory AS (
          DELETE FROM app.memory_work m USING stopped a WHERE m.wid=app.current_wid()
             AND a.lane='memory' AND m.id=a.source_id AND m.organizer IS NULL
        ), settle AS (
          UPDATE app.assistant_usage u SET status='unknown',finished_at=$2 FROM stopped a
             WHERE u.wid=app.current_wid() AND u.id=a.id AND u.status='running'
        ) UPDATE app.memory_model_results q SET status='dropped',reply=NULL FROM stopped a
          WHERE q.wid=app.current_wid() AND a.lane='library' AND q.request=a.source_id
            AND q.attempt=a.source_version AND q.status='sending'
          RETURNING q.request,q.attempt",
        )
        .bind(id)
        .bind(now())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let Some((key, at)) = released {
            self.library_reconciled_attempt(&key, at).await?;
        }
        self.notify_on_commit("knowledge.model");
        self.notify_on_commit("memory.due");
        Ok(())
    }
    pub async fn claim_knowledge(&mut self, c: Claim<'_>) -> Result<()> {
        self.check_manager("local-owner")?;
        let at = now();
        let n=exec!(self,"INSERT INTO app.knowledge_attempts(wid,id,lane,source_id,source_version,bot_id,
            settings_version,privacy_epoch,fingerprint,executor,profile_version,status,estimated,created_at,started_at,due_at,worker_key)
          SELECT s.wid,$1,$2,$3,$4,$5,$6,h.privacy_epoch,$7,$8,$9,'running',$10,
            CASE WHEN $2='memory' THEN coalesce((SELECT created_at FROM app.memory_work m WHERE m.wid=s.wid AND m.id=$3),$11)
                 ELSE $4 END,$11,$12,$13
          FROM app.workspace_memory_settings s JOIN app.sync_head h ON h.wid=s.wid
          WHERE s.wid=app.current_wid() AND s.id=1 AND s.enabled=1 AND s.version=$6
            AND ($8<>'muse' OR s.allow_platform_muse AND s.memory_model_source='platform')
          ON CONFLICT DO NOTHING",c.id,c.lane,c.source,c.version,c.bot,c.config,c.fingerprint,c.executor,c.profile,c.estimate,at,c.due,c.worker_key);
        if n != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }

    /// Persist the encrypted callback and account for the request together.
    /// A duplicate must never charge again or replace the accepted result.
    pub async fn receive_knowledge(
        &mut self,
        id: &str,
        usage: Receipt<'_>,
        sealed: &str,
        digest: &str,
    ) -> Result<bool> {
        self.check_manager("local-owner")?;
        let at = now();
        let n=exec!(self,concat!("UPDATE app.knowledge_attempts a SET status='received',envelope=$2,received_at=$3,due_at=$3,reply_digest=$4
          WHERE wid=app.current_wid() AND id=$1 AND status='running' AND due_at>$3
            AND privacy_epoch=(SELECT privacy_epoch FROM app.sync_head WHERE wid=app.current_wid())
            AND EXISTS(SELECT FROM app.workspace_memory_settings s WHERE s.wid=a.wid AND s.id=1 AND ",attempt_grant!(),")"),id,sealed,at,digest);
        if n == 0 {
            if val!(self,"SELECT EXISTS(SELECT FROM app.knowledge_attempts WHERE wid=app.current_wid()
              AND id=$1 AND reply_digest=$2 AND status IN ('received','completed','failed','unknown','correcting'))",id,digest) {return Ok(false)}
            return Err(CoreError::Conflict);
        }
        // A live, freshly accepted Muse attempt can span two Core boots.
        // Reconcile only its own reservation, never change the general fence.
        let boot = self.fence().owner_boot();
        exec!(self,"UPDATE app.assistant_usage u SET status='unknown',finished_at=$2
          FROM app.knowledge_attempts a WHERE a.wid=app.current_wid() AND a.id=$1
            AND a.executor='muse' AND a.status='received' AND u.wid=a.wid AND u.id=a.id
            AND u.bot_id=a.bot_id AND u.platform_version=a.profile_version AND u.call_source='memory'
            AND u.status='running' AND u.owner_boot IS DISTINCT FROM $3",id,at,boot);
        if !self.finish_usage(id, usage, None).await? {
            return Err(CoreError::Conflict);
        }
        self.notify_on_commit("knowledge.model");
        Ok(true)
    }

    pub async fn expire_knowledge(&mut self, id: &str, cancel: bool) -> Result<()> {
        self.check_manager("local-owner")?;
        let at = now();
        let row:Option<(String,String,i64)>=sqlx::query_as(
            "UPDATE app.knowledge_attempts SET status=CASE WHEN $2 THEN 'cancelled' ELSE 'unknown' END,finished_at=$3,envelope=NULL
             WHERE wid=app.current_wid() AND id=$1 AND status='running' AND ($2 OR due_at<=$3)
             RETURNING lane,source_id,source_version")
            .bind(id).bind(cancel).bind(at).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some((lane, src, version)) = row {
            exec!(
                self,
                "UPDATE app.assistant_usage SET status='unknown',finished_at=$2
              WHERE wid=app.current_wid() AND id=$1 AND status='running'",
                id,
                at
            );
            if lane == "library" {
                self.set_library_model(
                    &src,
                    version,
                    if cancel { "dropped" } else { "unknown" },
                    None,
                )
                .await?;
            } else if cancel {
                exec!(
                    self,
                    "DELETE FROM app.memory_work WHERE wid=app.current_wid() AND id=$1 AND organizer IS NULL AND uncertain",
                    &src
                );
            }
            self.notify_on_commit("memory.due");
        }
        Ok(())
    }
}

// The dashboard and write path use the exact same eligibility predicates.
const RETRY_MEMORY:&str="WHERE w.wid=app.current_wid() AND w.uncertain AND w.organizer IS NULL
              AND EXISTS(SELECT FROM app.bots b WHERE b.wid=w.wid AND b.id=w.bot_id AND b.status='active')
              AND w.kind IN ('topic','topic-correction','retain','migrate','classes-v1','dedupe-v1')
              AND w.created_at<$1::bigint-1800000
              AND EXISTS(SELECT FROM app.workspace_memory_settings s WHERE s.wid=w.wid AND s.enabled=1)
              AND NOT EXISTS(SELECT FROM app.knowledge_attempts a WHERE a.wid=w.wid AND a.lane='memory' AND a.source_id=w.id
                  AND (a.status IN ('running','received') OR a.executor='muse'))
              AND NOT EXISTS(SELECT FROM app.organizer_requests r WHERE r.wid=w.wid AND r.domain='memory' AND r.source_id=w.id)
              AND NOT EXISTS(SELECT FROM app.assistant_usage u WHERE u.wid=w.wid AND u.bot_id=w.bot_id
                AND u.purpose=w.kind AND u.created_at>=w.created_at AND u.status IN ('running','succeeded'))
              AND EXISTS(SELECT FROM app.assistant_usage u WHERE u.wid=w.wid AND u.bot_id=w.bot_id
                AND u.purpose=w.kind AND u.created_at>=w.created_at AND u.status='unknown' AND u.finished_at<=$1)";
const RETRY_LIBRARY:&str="WHERE s.wid=app.current_wid() AND s.wid=q.wid AND q.request=s.inflight->>'key'
               AND q.attempt=(s.inflight->>'started')::bigint AND q.author=s.inflight->'binding'->>'author'
               AND q.status='unknown' AND q.reply IS NULL AND s.inflight->>'unknown'='true'
               AND coalesce(s.inflight->>'external','false')='false'
               AND coalesce(s.inflight->>'prepared','false')='false'
               AND EXISTS(SELECT FROM app.workspace_memory_settings e WHERE e.wid=s.wid AND e.enabled=1)
               AND EXISTS(SELECT FROM app.bots b WHERE b.wid=s.wid AND b.id=q.author AND b.status='active')
               AND q.attempt<$1::bigint-1800000 AND s.next_at=9223372036854775807
               AND NOT EXISTS(SELECT FROM app.library_actions a WHERE a.wid=q.wid AND a.request_key=q.request AND a.started=q.attempt)
               AND NOT EXISTS(SELECT FROM app.library_closed c WHERE c.wid=q.wid AND c.request_key=q.request AND c.kind<>'index')
               AND NOT EXISTS(SELECT FROM app.organizer_requests r WHERE r.wid=q.wid AND r.domain='library'
                   AND r.source_id=q.request AND r.version=q.attempt)
               AND NOT EXISTS(SELECT FROM app.knowledge_attempts a WHERE a.wid=q.wid AND a.lane='library' AND a.source_id=q.request
                   AND a.source_version=q.attempt AND (a.status IN ('running','received') OR a.executor='muse'))";
const RETRY_RECEIPT: &str = concat!(
    "WHERE a.wid=app.current_wid() AND a.status='received'
    AND a.due_at=9223372036854775807 AND a.received_at<=$1
    AND EXISTS(SELECT FROM app.workspace_memory_settings s JOIN app.sync_head h USING(wid)
        WHERE s.wid=a.wid AND s.id=1 AND ",
    attempt_grant!(),
    " AND a.privacy_epoch=h.privacy_epoch)"
);

impl PgRead {
    /// Aggregates only. Do not expose source identifiers, chat content or results.
    pub async fn knowledge_backlog(&mut self, start: Option<i64>, end: i64) -> Result<Value> {
        self.check_manager("local-owner")?;
        let mut row: Value = val!(
            self,
            r#"
          WITH active AS (
            SELECT inflight FROM app.matter_state WHERE wid=app.current_wid() AND inflight<>'{}'
            UNION ALL SELECT inflight FROM app.library_drafts WHERE wid=app.current_wid() AND inflight<>'{}'
            UNION ALL SELECT inflight FROM app.matter_sorting WHERE wid=app.current_wid() AND inflight<>'{}'
            UNION ALL SELECT inflight FROM app.library_sort_wait WHERE wid=app.current_wid()
          ), queue AS (
            SELECT m.created_at ts, m.input_estimate AS estimate,
              CASE WHEN a.status='received' AND a.due_at=9223372036854775807 THEN 'unknown'
                   WHEN a.status='received' THEN 'received' WHEN a.status='running' THEN 'running'
                   WHEN m.uncertain THEN 'unknown' ELSE 'pending' END AS state
            FROM app.memory_work m LEFT JOIN app.knowledge_attempts a
              ON a.wid=m.wid AND a.lane='memory' AND a.source_id=m.id AND a.status IN ('running','received')
            WHERE m.wid=app.current_wid() AND m.organizer IS NULL
            UNION ALL
            SELECT q.attempt,q.input_estimate,CASE WHEN a.status='received' AND a.due_at=9223372036854775807 THEN 'unknown'
              WHEN a.status='received' THEN 'received'
              WHEN q.status='queued' THEN 'pending' WHEN q.status='sending' THEN 'running' ELSE 'unknown' END
            FROM app.memory_model_results q LEFT JOIN app.knowledge_attempts a
              ON a.wid=q.wid AND a.lane='library' AND a.source_id=q.request AND a.source_version=q.attempt
                AND a.status IN ('running','received')
            WHERE q.wid=app.current_wid() AND q.status IN ('queued','sending','unknown')
              AND EXISTS(SELECT FROM active t WHERE t.inflight->>'key'=q.request AND (t.inflight->>'started')::bigint=q.attempt)
            UNION ALL
            SELECT coalesce(t.created_at,m.created_at,CASE WHEN r.domain='library' THEN r.version END), r.tokens,
                   CASE WHEN r.status='waiting' OR t.first_at IS NULL THEN 'pending' ELSE 'running' END
              FROM app.organizer_requests r LEFT JOIN app.organizer_tasks t ON t.wid=r.wid AND t.id=r.task_id
              LEFT JOIN app.memory_work m ON m.wid=r.wid AND m.id=r.source_id AND r.domain='memory'
              WHERE r.wid=app.current_wid() AND r.status IN ('waiting','open')
          )
          SELECT jsonb_build_object('pending',count(*) FILTER(WHERE state='pending'),
             'running',count(*) FILTER(WHERE state='running'),'received',count(*) FILTER(WHERE state='received'),
             'unknown',count(*) FILTER(WHERE state='unknown'),
             'estimatedTokens',coalesce(sum(estimate) FILTER(WHERE state='pending'),0),
             'unestimated',count(*) FILTER(WHERE state='pending' AND estimate IS NULL),
             'oldestMs',greatest(0,$1::bigint-min(ts) FILTER(WHERE state='pending')),
             'oldestUnknownMs',greatest(0,$1::bigint-min(ts) FILTER(WHERE state='unknown')),
             'lastFinished',greatest(
              (SELECT max(finished_at) FROM app.knowledge_attempts WHERE wid=app.current_wid() AND status='completed'),
              (SELECT max(last_at) FROM app.organizer_tasks WHERE wid=app.current_wid() AND outcome='done')))
          FROM queue"#,
            end
        );
        let Some(start) = start else { return Ok(row) };
        let ready: bool = val!(
            self,
            &format!(
                "SELECT EXISTS(SELECT FROM app.memory_work w {RETRY_MEMORY})
           OR EXISTS(SELECT FROM app.memory_model_results q,app.matter_state s {RETRY_LIBRARY})
           OR EXISTS(SELECT FROM app.knowledge_attempts a {RETRY_RECEIPT})"
            ),
            end
        );
        row["replanReady"] = json!(ready);
        row["executors"] = val!(
            self,
            r#"WITH all_runs AS (
             SELECT a.executor,a.status,a.started_at,a.finished_at,a.created_at,u.status AS call_status
               FROM app.knowledge_attempts a LEFT JOIN app.assistant_usage u ON u.wid=a.wid AND u.id=a.id
               WHERE a.wid=app.current_wid() AND a.started_at >= $1 AND a.started_at<$2
             UNION ALL
             SELECT 'personal', CASE WHEN t.outcome='done' THEN 'completed' ELSE 'failed' END,
                    coalesce(t.first_at,t.created_at),t.last_at,t.created_at,NULL::text
             FROM app.organizer_tasks t WHERE t.wid=app.current_wid() AND t.outcome IS NOT NULL
                AND t.created_at >= $1 AND t.created_at<$2
          ) SELECT coalesce(jsonb_agg(to_jsonb(r)),'[]'::jsonb) FROM (
             SELECT executor,count(*) AS total,count(*) FILTER(WHERE status='completed') AS completed,
               count(*) FILTER(WHERE status='failed') AS failed,count(*) FILTER(WHERE status='unknown') AS unknown,
               count(*) FILTER(WHERE status='correcting') AS correcting,
               count(*) FILTER(WHERE call_status='succeeded') AS "callSucceeded",
               count(*) FILTER(WHERE call_status IN ('failed','invalid','aborted','interrupted','cancelled')) AS "callFailed",
               round(avg(finished_at-started_at) FILTER(WHERE status='completed'))::bigint AS "meanMs",
               percentile_disc(.95) WITHIN GROUP(ORDER BY greatest(0,started_at-created_at)) AS "waitP95Ms"
             FROM all_runs GROUP BY executor) r"#,
            start,
            end
        );
        Ok(row)
    }
}

impl PgRead {
    pub async fn knowledge_trend(&mut self, end: i64) -> Result<Value> {
        self.check_manager("local-owner")?;
        Ok(val!(
            self,
            r#"WITH events AS (
            SELECT started_at ts,1 started,0 done FROM app.knowledge_attempts
               WHERE wid=app.current_wid() AND started_at>=$1 AND started_at<$2
            UNION ALL SELECT finished_at,0,1 FROM app.knowledge_attempts
               WHERE wid=app.current_wid() AND status='completed' AND finished_at>=$1 AND finished_at<$2
            UNION ALL SELECT created_at,1,0 FROM app.organizer_tasks
               WHERE wid=app.current_wid() AND created_at>=$1 AND created_at<$2
            UNION ALL SELECT last_at,0,1 FROM app.organizer_tasks
               WHERE wid=app.current_wid() AND outcome='done' AND last_at>=$1 AND last_at<$2
        ) SELECT coalesce(jsonb_agg(jsonb_build_array(hour,started,done) ORDER BY hour),'[]'::jsonb)
          FROM (SELECT (ts-$1::bigint)/3600000 AS hour,sum(started) started,sum(done) done FROM events GROUP BY 1) bins"#,
            end - 86_400_000,
            end
        ))
    }
}

impl PgWrite {
    /// A manual replan is limited to missed, local, side-effect-free work.
    /// Do not advance the source cursor or overwrite the original usage.
    pub async fn replan_knowledge(&mut self, before: i64) -> Result<u64> {
        self.check_manager("local-owner")?;
        let at = now();
        if before > at + 5_000 || before < at - 900_000 {
            return Err(CoreError::Conflict);
        }
        // A parked callback is retried locally. It never resends the prompt.
        let commits = exec!(
            self,
            &format!(
                "UPDATE app.knowledge_attempts a SET due_at=$2,commit_failures=0 {RETRY_RECEIPT}"
            ),
            before,
            at
        );
        let (closed, count): (i64, i64) = val!(
            self,
            &format!(
                "WITH closed AS (
            DELETE FROM app.memory_work w
            {RETRY_MEMORY}
            RETURNING w.wid,w.bot_id
        ), resumed AS (
          UPDATE app.assistant_memory_settings s SET next_attempt=$2,last_error=NULL
          FROM closed c WHERE s.wid=c.wid AND s.bot_id=c.bot_id RETURNING 1
        ) SELECT ROW((SELECT count(*) FROM closed),(SELECT count(*) FROM resumed))"
            ),
            before,
            at
        );
        if closed != count {
            return Err(CoreError::Conflict);
        }
        let (released,n):(i64,i64)=val!(self,&format!("WITH released AS (
             UPDATE app.memory_model_results q SET status='dropped'
             FROM app.matter_state s
             {RETRY_LIBRARY}
             RETURNING s.wid,s.project_key,s.inflight
         ), resumed AS (
           UPDATE app.matter_state m SET inflight='{{}}',next_at=$2,last_error=NULL
           FROM released r WHERE r.wid=m.wid AND r.project_key=m.project_key AND m.inflight=r.inflight RETURNING 1
         ) SELECT ROW((SELECT count(*) FROM released),(SELECT count(*) FROM resumed))"),before,at);
        if released != n || count + n == 0 && commits == 0 {
            return Err(CoreError::Conflict);
        }
        self.notify_on_commit("memory.due");
        self.notify_on_commit("knowledge.model");
        self.notify_on_commit("library.matters");
        Ok((count + n) as u64 + commits)
    }
}

impl PgRead {
    pub async fn knowledge_pending(&mut self) -> Result<bool> {
        self.check_manager("local-owner")?;
        Ok(val!(self,"SELECT EXISTS(SELECT FROM app.memory_work WHERE wid=app.current_wid() AND organizer IS NULL AND NOT uncertain)
            OR EXISTS(SELECT FROM app.memory_model_results WHERE wid=app.current_wid() AND status='queued')"))
    }
}
impl PgWrite {
    pub async fn defer_knowledge_commit(&mut self, id: &str) -> Result<()> {
        self.check_manager("local-owner")?;
        exec!(
            self,
            "UPDATE app.knowledge_attempts SET commit_failures=commit_failures+1,
           due_at=CASE WHEN commit_failures>=7 THEN 9223372036854775807 ELSE $2::bigint+(5000::bigint<<commit_failures) END
           WHERE wid=app.current_wid() AND id=$1 AND status='received'",
            id,
            now()
        );
        Ok(())
    }
}

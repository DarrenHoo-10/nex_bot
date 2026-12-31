use super::*;
use core_domain::legacy_digest::hash;

impl PgWrite {
    /// Pin the matching assignment through the event writes. Only a
    /// successful D25 start with a verified device reply can prove a launch.
    /// Same-run follow-ups retain the original start operation.
    pub(crate) async fn cli_current_team_launch(
        &mut self,
        key: &str,
        binding: &str,
        ended_at: Option<i64>,
    ) -> Result<bool> {
        if !team_binding_id(binding) {
            return Ok(false);
        }
        sqlx::query_scalar(
            "SELECT EXISTS(
              SELECT FROM app.cli_team_worker_pool p
              JOIN app.cli_team_workers w ON (w.wid,w.id,w.pool_worker_id,w.session_key,w.source_worker_id)
                =(p.wid,p.reserved_worker_id,p.id,p.session_key,p.source_worker_id)
              JOIN app.cli_team_runs r ON (r.wid,r.id,r.lead_key)=(w.wid,w.run_id,p.lead_key)
              JOIN app.cli_team_dispatches d ON (d.wid,d.worker_id)=(w.wid,w.id)
              JOIN app.cli_team_deliveries b ON (b.wid,b.source)=(d.wid,d.start_op_id) AND b.operation='start'
              JOIN app.cli_agent_ops o ON (o.wid,o.id,o.session_key,o.device_id)=(b.wid,b.op_id,w.session_key,w.device_id)
              JOIN app.cli_op_receipts a ON (a.wid,a.op_id)=(o.wid,o.id) AND a.source_key='team:start:'||d.start_op_id
              WHERE p.wid=app.current_wid() AND p.session_key=$1 AND p.state='bound'
                AND w.binding_id=$2 AND w.reuse_mode='resume' AND w.status='active' AND NOT w.parked
                AND w.review_replaced_by IS NULL AND r.status IN ('active','paused')
                AND d.status IN ('running','reported') AND o.op='start' AND o.status='succeeded'
                AND a.reply IS NOT NULL AND o.args_json::jsonb->>'teamBindingHash'=$3
                AND ($4::bigint IS NULL OR p.checkpoint_at<$4)
                AND NOT EXISTS(SELECT FROM app.cli_team_workers other
                  WHERE (other.wid,other.session_key)=(w.wid,w.session_key) AND other.id<>w.id
                    AND (other.run_id=w.run_id OR other.legacy_seq>w.legacy_seq))
                AND NOT EXISTS(SELECT FROM app.cli_agent_ops newer
                  WHERE (newer.wid,newer.session_key)=(o.wid,o.session_key) AND newer.legacy_seq>o.legacy_seq
                    AND newer.op IN ('start','continue') AND newer.status<>'failed')
              FOR NO KEY UPDATE OF p,w,r,d)",
        )
        .bind(key)
        .bind(binding)
        .bind(hash(binding))
        .bind(ended_at)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    /// A successful report may have closed the run before its final turn
    /// arrived. Record the end for this delivery only. Never run team hooks,
    /// supervision or notifications on a closed seat.
    pub async fn cli_confirm_pool_end(&mut self, key: &str, v: &Value) -> Result<bool> {
        if v["reason"] != "end" {
            return Ok(false);
        }
        let binding = v["teamBindingId"].as_str();
        if v.get("teamBindingId").is_some() && !binding.is_some_and(team_binding_id) {
            return Ok(false);
        }
        let at = counter(&v["endedAt"])?;
        let turn = counter(&v["turn"])?;
        let n = sqlx::query(
            "INSERT INTO app.cli_turn_end AS old(wid,session_key,turn,ended_at)
            SELECT p.wid,p.session_key,$2,$3 FROM app.cli_team_worker_pool p
            JOIN app.cli_team_pool_deliveries s
              ON (s.wid,s.worker_id,s.lead_key,s.session_key,s.privacy_epoch,s.assignment_id,s.pool_worker_id)
               =(p.wid,p.source_worker_id,p.lead_key,p.session_key,p.privacy_epoch,p.pending_assignment_id,p.id)
            WHERE p.wid=app.current_wid() AND p.session_key=$1 AND p.state='bound' AND NOT p.removed
              AND s.run_status='finished' AND NOT s.parked
              AND s.binding_id IS NOT DISTINCT FROM $4::text
              AND (s.reuse_mode IS NOT DISTINCT FROM 'resume')=($4::text IS NOT NULL)
              AND $5::bigint BETWEEN p.updated_at AND p.updated_at+600000
              AND $3::bigint BETWEEN greatest(s.success_at,p.checkpoint_at) AND p.updated_at+600000
              AND NOT EXISTS (SELECT FROM app.cli_turn_wait a WHERE (a.wid,a.session_key)=(p.wid,p.session_key)
                AND a.turn IS NOT NULL AND a.turn<>$2)
            FOR SHARE OF p
            ON CONFLICT(wid,session_key) DO UPDATE SET turn=$2,ended_at=$3
            WHERE (old.ended_at,old.turn)<($3,$2)",
        )
        .bind(key).bind(turn).bind(at).bind(binding).bind(now_ms())
        .execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() == 0 {
            return Ok(false);
        }
        sqlx::query("DELETE FROM app.cli_turn_wait WHERE wid=app.current_wid() AND session_key=$1 AND (turn IS NULL OR turn=$2)")
            .bind(key).bind(turn).execute(self.connection()).await.map_err(db_error)?;
        Ok(true)
    }

    /// Return false for a duplicate or stale end from a previous sync.
    pub async fn cli_accept_end(&mut self, key: &str, v: &Value) -> Result<bool> {
        let at = counter(&v["endedAt"])?;
        let turn = counter(&v["turn"])?;
        // Reject a stale proof before moving the dedup watermark, clearing
        // turn waits, recording attention or scheduling supervision.
        let binding = v.get("teamBindingId");
        if let Some(raw) = binding {
            let Some(id) = raw.as_str() else {
                return Ok(false);
            };
            if !self.cli_current_team_launch(key, id, Some(at)).await? {
                return Ok(false);
            }
        }
        let n=sqlx::query("INSERT INTO app.cli_turn_end AS old(wid,session_key,turn,ended_at)
        SELECT app.current_wid(),$1,$2,$3 WHERE $4 OR (
          NOT EXISTS(SELECT FROM app.cli_team_worker_pool p WHERE p.wid=app.current_wid()
            AND p.session_key=$1 AND p.state IN ('reserved','bound'))
          AND NOT EXISTS(SELECT FROM app.cli_team_workers w JOIN app.cli_team_runs r ON (r.wid,r.id)=(w.wid,w.run_id)
            WHERE w.wid=app.current_wid() AND w.session_key=$1 AND r.status IN ('active','paused')
              AND (w.binding_id IS NOT NULL OR w.reuse_mode='resume')))
        ON CONFLICT(wid,session_key) DO UPDATE SET turn=$2,ended_at=$3
        WHERE (old.ended_at,old.turn)<($3,$2)")
        .bind(key).bind(turn).bind(at).bind(binding.is_some()).execute(self.connection()).await.map_err(db_error)?;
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

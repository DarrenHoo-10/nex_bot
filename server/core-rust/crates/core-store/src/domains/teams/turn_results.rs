//! Register the end in the D25 transaction. Device reads happen after
//! commit. A dead process leaves a due row that another sweep can resume.
use super::*;

impl PgWrite {
    pub(super) async fn team_queue_bot_result(
        &mut self,
        key: &str,
        turn: i64,
        end: i64,
        now: i64,
    ) -> Result<()> {
        // A long-running turn may already be past the ordinary inactivity
        // deadline. Give the collector its normal grace period from this end.
        exec!(self,"UPDATE app.bot_cli_dispatches d SET pending_result_turn=$2,pending_result_end=$3,
            pending_result_sent=sent_at,pending_result_due=$4,next_check=greatest(next_check,$4::bigint+1800000)
            WHERE d.wid=app.current_wid() AND session_key=$1 AND status='running' AND after_turn<$2
              AND NOT EXISTS(SELECT FROM app.cli_team_worker_pool p WHERE (p.wid,p.session_key)=(d.wid,d.session_key))
              AND EXISTS(SELECT FROM app.cli_turn_end e WHERE e.wid=d.wid AND e.session_key=$1 AND e.turn=$2 AND e.ended_at=$3)
              AND (pending_result_sent,pending_result_turn,pending_result_end) IS DISTINCT FROM (sent_at,$2,$3)",key,turn,end,now);
        Ok(())
    }

    pub async fn team_due_result(&mut self) -> Result<Option<V>> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        let now = self.team_time().await?;
        let candidate=one!(self,"WITH due AS (
            SELECT d.wid,d.id,a.turn_reason FROM app.bot_cli_dispatches d
            JOIN app.cli_turn_end e ON (e.wid,e.session_key,e.turn,e.ended_at)=(d.wid,d.session_key,d.pending_result_turn,d.pending_result_end)
            JOIN app.cli_agent_sessions x ON (x.wid,x.key)=(d.wid,d.session_key)
            LEFT JOIN app.cli_session_attention a ON (a.wid,a.session_key,a.turn_device_ended_at)=(e.wid,e.session_key,e.ended_at)
            WHERE d.wid=app.current_wid() AND d.status='running' AND d.pending_result_due<=$1
              AND NOT EXISTS(SELECT FROM app.cli_team_worker_pool p WHERE (p.wid,p.session_key)=(d.wid,d.session_key))
              AND d.sent_at=d.pending_result_sent AND x.hidden=0 AND x.state<>'stopped'
              AND NOT EXISTS(SELECT FROM app.cli_team_runs r WHERE r.wid=d.wid AND r.lead_key=d.session_key AND r.status IN ('active','paused')
                 AND d.team_runs_json::jsonb @> jsonb_build_array(jsonb_build_object('id',r.id)))
              AND NOT EXISTS(SELECT FROM app.cli_team_handoffs h JOIN app.cli_team_runs r ON (r.wid,r.id)=(h.wid,h.run_id)
                 WHERE h.wid=d.wid AND r.lead_key=d.session_key AND h.status IN ('requested','stopping','launching')
                   AND d.team_runs_json::jsonb @> jsonb_build_array(jsonb_build_object('id',r.id)))
            ORDER BY d.pending_result_due,d.id LIMIT 1 FOR UPDATE OF d SKIP LOCKED)
            UPDATE app.bot_cli_dispatches d SET pending_result_due=$1+30000::bigint
            FROM due WHERE (d.wid,d.id)=(due.wid,due.id)
            RETURNING jsonb_build_object('id',d.id,'key',d.session_key,'turn',d.pending_result_turn,'end',d.pending_result_end,
              'sent',d.sent_at,'hash',d.prompt_hash,'bot',d.bot_id,'reason',due.turn_reason,'account',(SELECT x.account_id FROM app.cli_agent_sessions x
              WHERE (x.wid,x.key)=(d.wid,d.session_key)))",now);
        if candidate.is_null() || !self.team_session_available(s(&candidate, "key")).await? {
            return Ok(None);
        }
        Ok(Some(candidate))
    }

    /// Recheck every mutable binding after the read, including a group
    /// transfer, a replaced dispatch and a turn that ended during collection.
    pub async fn team_finish_result(
        &mut self,
        port: &dyn BotInputs<PgWrite>,
        plan: &V,
        body: &str,
        captures: Option<shots::Batch>,
    ) -> Result<bool> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        let key = s(plan, "key");
        if !self.team_session_available(key).await? {
            return Ok(false);
        }
        let turn = plan["turn"].as_i64().ok_or(CoreError::Invalid)?;
        let sent = plan["sent"].as_i64().ok_or(CoreError::Invalid)?;
        let mut result=one!(self,"SELECT jsonb_build_object('reason',a.turn_reason,'error',a.turn_error)
            FROM app.bot_cli_dispatches d
            JOIN app.cli_agent_sessions x ON (x.wid,x.key)=(d.wid,d.session_key)
            JOIN app.cli_turn_end e ON (e.wid,e.session_key,e.turn,e.ended_at)=(d.wid,d.session_key,d.pending_result_turn,d.pending_result_end)
            LEFT JOIN app.cli_session_attention a ON (a.wid,a.session_key,a.turn_device_ended_at)=(e.wid,e.session_key,e.ended_at)
            JOIN app.bots b ON (b.wid,b.id)=(d.wid,d.bot_id)
            WHERE d.wid=app.current_wid() AND d.id=$1 AND d.session_key=$2 AND d.sent_at=$3 AND d.pending_result_sent=$3
              AND NOT EXISTS(SELECT FROM app.cli_team_worker_pool p WHERE (p.wid,p.session_key)=(d.wid,d.session_key))
              AND d.status='running' AND e.turn=$4 AND e.ended_at=$5 AND d.bot_id=$6 AND b.status='active'
              AND x.account_id IS NOT DISTINCT FROM $7 AND d.prompt_hash IS NOT DISTINCT FROM $8
              AND NOT EXISTS(SELECT FROM app.external_bots ext WHERE (ext.wid,ext.bot_id)=(d.wid,d.bot_id))
            FOR UPDATE OF d",s(plan,"id"),key,sent,turn,plan["end"].as_i64(),s(plan,"bot"),plan["account"].as_str(),plan["hash"].as_str());
        if result.is_null()
            || body.is_empty()
                && (result["reason"] != plan["reason"]
                    || !matches!(result["reason"].as_str(), Some("error" | "interrupted")))
        {
            return Ok(false);
        }
        result["text"] = json!(body);
        self.team_bot_result(port, key, turn, sent, &result, captures)
            .await
    }
}

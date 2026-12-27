//! Register the end under D25's workflow lock. Device reads happen after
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
        // cli_turn_end and attention are per-session watermarks. Preserve
        // the first eligible turn and its outcome for this send across T2.
        exec!(self,"UPDATE app.bot_cli_dispatches d SET pending_result_turn=$2,pending_result_end=$3,
            pending_result_sent=d.sent_at,pending_result_due=$4,
            pending_result_reason=a.turn_reason,pending_result_error=a.turn_error
            FROM app.cli_agent_sessions x JOIN app.cli_turn_end e ON (e.wid,e.session_key)=(x.wid,x.key)
            LEFT JOIN app.cli_session_attention a ON (a.wid,a.session_key,a.turn_device_ended_at)=(e.wid,e.session_key,e.ended_at)
            WHERE d.wid=app.current_wid() AND d.session_key=$1 AND d.status='running' AND d.after_turn<$2
              AND (x.wid,x.key)=(d.wid,d.session_key) AND d.account_bound AND x.account_id IS NOT DISTINCT FROM d.account_id
              AND e.turn=$2 AND e.ended_at=$3 AND d.pending_result_sent IS DISTINCT FROM d.sent_at",key,turn,end,now);
        Ok(())
    }

    pub async fn team_due_result(&mut self) -> Result<Option<V>> {
        if !matches!(self.context().principal(), Principal::Job(_)) {
            return Err(CoreError::Forbidden);
        }
        self.lock_workflow().await?;
        let now = self.team_time().await?;
        let candidate=one!(self,"WITH due AS (
            SELECT d.wid,d.id,e.turn,e.ended_at FROM app.bot_cli_dispatches d
            JOIN app.cli_turn_end e ON (e.wid,e.session_key)=(d.wid,d.session_key)
              AND (e.ended_at,e.turn)>=(d.pending_result_end,d.pending_result_turn)
            JOIN app.cli_agent_sessions x ON (x.wid,x.key)=(d.wid,d.session_key)
            WHERE d.wid=app.current_wid() AND d.status='running' AND d.pending_result_due<=$1
              AND d.account_bound AND x.account_id IS NOT DISTINCT FROM d.account_id
              AND d.sent_at=d.pending_result_sent AND x.hidden=0 AND x.state<>'stopped'
              AND NOT EXISTS(SELECT FROM app.cli_team_runs r WHERE r.wid=d.wid AND r.lead_key=d.session_key AND r.status IN ('active','paused')
                 AND d.team_runs_json::jsonb @> jsonb_build_array(jsonb_build_object('id',r.id)))
            ORDER BY d.pending_result_due,d.id LIMIT 1 FOR UPDATE OF d SKIP LOCKED)
            UPDATE app.bot_cli_dispatches d SET pending_result_due=$1+30000::bigint
            FROM due WHERE (d.wid,d.id)=(due.wid,due.id)
            RETURNING jsonb_build_object('id',d.id,'key',d.session_key,'turn',d.pending_result_turn,'end',d.pending_result_end,
              'observedTurn',due.turn,'observedEnd',due.ended_at,'reason',d.pending_result_reason,
              'sent',d.sent_at,'hash',d.prompt_hash,'bot',d.bot_id,'account',d.account_id)",now);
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
        self.lock_workflow().await?;
        let key = s(plan, "key");
        if !self.team_session_available(key).await? {
            return Ok(false);
        }
        let turn = plan["turn"].as_i64().ok_or(CoreError::Invalid)?;
        let sent = plan["sent"].as_i64().ok_or(CoreError::Invalid)?;
        let mut result=one!(self,"SELECT jsonb_build_object('reason',d.pending_result_reason,'error',d.pending_result_error)
            FROM app.bot_cli_dispatches d
            JOIN app.cli_agent_sessions x ON (x.wid,x.key)=(d.wid,d.session_key)
            JOIN app.cli_turn_end e ON (e.wid,e.session_key)=(d.wid,d.session_key)
            JOIN app.bots b ON (b.wid,b.id)=(d.wid,d.bot_id)
            WHERE d.wid=app.current_wid() AND d.id=$1 AND d.session_key=$2 AND d.sent_at=$3 AND d.pending_result_sent=$3
              AND d.status='running' AND d.pending_result_turn=$4 AND d.pending_result_end=$5
              AND e.turn=$9 AND e.ended_at=$10 AND d.account_bound AND d.account_id IS NOT DISTINCT FROM x.account_id AND d.bot_id=$6 AND b.status='active'
              AND x.account_id IS NOT DISTINCT FROM $7 AND d.prompt_hash IS NOT DISTINCT FROM $8
              AND NOT EXISTS(SELECT FROM app.external_bots ext WHERE (ext.wid,ext.bot_id)=(d.wid,d.bot_id))
            FOR UPDATE OF d FOR SHARE OF x",s(plan,"id"),key,sent,turn,plan["end"].as_i64(),s(plan,"bot"),plan["account"].as_str(),plan["hash"].as_str(),
                plan["observedTurn"].as_i64(),plan["observedEnd"].as_i64());
        if result.is_null() || (body.trim().is_empty() && result["reason"] != "error") {
            return Ok(false);
        }
        result["text"] = json!(body);
        self.team_bot_result(port, key, turn, sent, &result, captures)
            .await
    }
}

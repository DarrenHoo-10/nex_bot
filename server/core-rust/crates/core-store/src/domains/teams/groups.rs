//! D13 invokes these callbacks on the transaction holding the workflow
//! and group locks. Never open a second connection from a callback.
use super::*;
use core_domain::domains::routines::trusted;

impl PgWrite {
    pub async fn team_group_dispatch(&mut self, group: &str, op: &str, a: &V) -> Result<bool> {
        trusted(self.context())?;
        self.lock_workflow().await?;
        let key = s(a, "key");
        let root = a["rootId"].as_str();
        let token = s(a, "id");
        let bot = s(a, "botId");
        let sent = a["sentAt"].as_i64();
        let now = self.team_time().await?;
        if op == "stop" {
            for dispatch in rows!(
                self,
                "SELECT to_jsonb(id) FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND group_id=$1 AND status IN ('running','needs_user','reviewing') AND ($2::text IS NULL OR group_root_id=$2) FOR UPDATE",
                group,
                root
            ) {
                self.team_close_scope(
                    closure::Scope::Dispatch(dispatch.as_str().ok_or(CoreError::Invalid)?),
                    now,
                )
                .await?;
            }
        }
        let changed = match op {
            "is-group-session" => {
                return Ok(one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND session_key=$1 AND group_id IS NOT NULL LIMIT 1",
                    key
                ) == true);
            }
            "validate-followup" => {
                return Ok(one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND group_id=$1 AND session_key=$2 AND bot_id=$3 AND id=$4 AND status IN ('running','needs_user')",
                    group,
                    key,
                    bot,
                    s(a, "dispatchId")
                ) == true);
            }
            "has-open" => {
                return Ok(one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND group_id=$1 AND status IN ('running','needs_user','reviewing') LIMIT 1",
                    group
                ) == true);
            }
            "claim-review" => {
                return Ok(exec!(
                    self,
                    "UPDATE app.bot_cli_dispatches SET delivered_at=$5,delivery_attempts=delivery_attempts+1 WHERE wid=app.current_wid() AND group_id=$1 AND id=$2 AND bot_id=$3 AND sent_at=$4 AND status='reviewing' AND delivered_at IS NULL",
                    group,
                    token,
                    bot,
                    sent,
                    now
                ) == 1);
            }
            "review-active" => {
                return Ok(one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND group_id=$1 AND id=$2 AND bot_id=$3 AND sent_at=$4 AND group_root_id=$5 AND status='reviewing'",
                    group,
                    token,
                    bot,
                    sent,
                    root
                ) == true);
            }
            "cleanup-pending" => {
                return Ok(one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.group_projection_cleanup c JOIN app.runtime_sessions r ON (c.wid,c.runtime_id)=(r.wid,r.id) WHERE c.wid=app.current_wid() AND r.conversation_id=$1 LIMIT 1",
                    s(a, "conversationId")
                ) == true);
            }
            "withdraw" => exec!(
                self,
                "UPDATE app.bot_cli_dispatches SET shots_off=1,shots_json=NULL WHERE wid=app.current_wid() AND group_id=$1 AND (group_root_id=$2 OR group_message_id=$3) AND shots_off=0",
                group,
                root,
                s(a, "messageId")
            ),
            "stop" => exec!(
                self,
                "UPDATE app.bot_cli_dispatches SET status='cancelled',send_uncertain=false,answer_ref=NULL,updated_at=$3 WHERE wid=app.current_wid() AND group_id=$1 AND ($2::text IS NULL OR group_root_id=$2) AND status IN ('running','needs_user','reviewing')",
                group,
                root,
                now
            ),
            "transfer" => {
                let lead = a["leadId"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .ok_or(CoreError::Invalid)?;
                // A send authorized by the outgoing lead cannot be carried
                // forward as live work after its receipt has been closed.
                let cancelled =
                    rows!(self,
                    "UPDATE app.bot_cli_dispatches d SET status='cancelled',send_uncertain=false,
                      conversation_id=NULL,session_id=NULL,shots_off=1,shots_json=NULL,
                      answer_ref=NULL,answer_text=NULL,answer_at=NULL,answered_id=NULL,updated_at=$3
                     WHERE d.wid=app.current_wid() AND d.group_id=$1 AND d.bot_id<>$2
                       AND d.status IN ('running','needs_user','reviewing')
                       AND (d.send_uncertain OR EXISTS (
                         SELECT FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key)
                         WHERE e.wid=d.wid AND e.bot_dispatch_id=d.id AND e.operation='bot-send'
                           AND o.state IN ('ready','claimed','sending','unknown')))
                     RETURNING to_jsonb(d.id)", group,lead,now);
                for id in &cancelled {
                    self.team_close_scope(
                        closure::Scope::Dispatch(id.as_str().ok_or(CoreError::Invalid)?),
                        now,
                    )
                    .await?;
                }
                // Keep confirmed dispatches active and their reconciliation intact.
                cancelled.len() as u64
                    + exec!(
                        self,
                        "UPDATE app.bot_cli_dispatches SET bot_id=$2,conversation_id=NULL,session_id=NULL,shots_off=1,shots_json=NULL,answer_ref=NULL,answer_text=NULL,answer_at=NULL,answered_id=NULL,updated_at=$3 WHERE wid=app.current_wid() AND group_id=$1 AND bot_id<>$2 AND status IN ('running','needs_user','reviewing')",
                        group,
                        lead,
                        now
                    )
            }
            _ => return Err(CoreError::Invalid),
        };
        if changed > 0 {
            self.team_changed(now).await?;
        }
        Ok(true)
    }
}

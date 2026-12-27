//! D13 invokes these callbacks on the transaction holding the workflow
//! and group locks. Never open a second connection from a callback.
use super::*;
use core_domain::domains::routines::trusted;

use core_domain::domains::groups::PendingAnswer;

impl PgWrite {
    pub async fn team_pending_answers(&mut self, group: &str) -> Result<Vec<PendingAnswer>> {
        trusted(self.context())?;
        self.lock_workflow().await?;
        let rows:Vec<(String,String,String,String)>=sqlx::query_as("SELECT id,bot_id,group_message_id,answer_ref
            FROM app.bot_cli_dispatches d WHERE d.wid=app.current_wid() AND d.group_id=$1 AND d.status='needs_user'
            AND d.group_message_id IS NOT NULL AND d.answer_ref IS NOT NULL AND NOT d.send_uncertain
            AND NOT EXISTS (SELECT FROM app.cli_team_effects e JOIN app.outbox o USING(wid,effect_key)
              WHERE e.wid=d.wid AND e.bot_dispatch_id=d.id AND e.operation='bot-send'
              AND o.state IN ('ready','claimed','sending','unknown')) ORDER BY d.id FOR UPDATE")
            .bind(group).fetch_all(self.connection()).await.map_err(db_error)?;
        Ok(rows
            .into_iter()
            .map(|(id, bot, message, answer)| PendingAnswer {
                id,
                bot,
                message,
                answer,
            })
            .collect())
    }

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
                // D13 validates the quoted message and moves its delivery before
                // this callback. Never adopt a new or unverified reference.
                let answers = match a.get("answers") {
                    Some(V::Array(items)) => items.as_slice(),
                    None => &[],
                    _ => return Err(CoreError::Invalid),
                };
                cancelled.len() as u64 + exec!(self,
                    "WITH moves AS (SELECT item->>'id' AS id,item->>'answerRef' AS answer
                        FROM jsonb_array_elements($4::jsonb) item),
                    accepted AS (SELECT d.id FROM app.bot_cli_dispatches d JOIN moves m ON m.id=d.id AND m.answer=d.answer_ref
                        WHERE d.wid=app.current_wid() AND d.group_id=$1 AND d.status='needs_user'
                          AND d.group_message_id IS NOT NULL)
                    UPDATE app.bot_cli_dispatches SET bot_id=$2,conversation_id=NULL,session_id=NULL,shots_off=1,shots_json=NULL,
                        answer_ref=CASE WHEN id IN (SELECT id FROM accepted) THEN answer_ref END,
                        answer_text=CASE WHEN id IN (SELECT id FROM accepted) THEN answer_text END,
                        answer_at=CASE WHEN id IN (SELECT id FROM accepted) THEN answer_at END,
                        answered_id=CASE WHEN id IN (SELECT id FROM accepted) THEN answered_id END,updated_at=$3
                    WHERE wid=app.current_wid() AND group_id=$1 AND bot_id<>$2 AND status IN ('running','needs_user','reviewing')",
                    group,lead,now,json!(answers))
            }
            _ => return Err(CoreError::Invalid),
        };
        if changed > 0 {
            self.team_changed(now).await?;
        }
        Ok(true)
    }
}

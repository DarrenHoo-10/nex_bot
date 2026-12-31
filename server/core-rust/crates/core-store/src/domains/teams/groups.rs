//! D13 invokes these callbacks on the transaction holding the group
//! locks. Never open a second connection from a callback.
use super::*;
use core_domain::domains::routines::trusted;

use core_domain::domains::groups::PendingAnswer;

// Match the latest dispatch exactly as in team_bot_tool_body. A replacement
// supersedes old callbacks even after the replacement itself has finished.
macro_rules! latest_group_dispatch {
    () => {
        "NOT EXISTS(SELECT FROM app.bot_cli_dispatches newer
             WHERE (newer.wid,newer.session_key)=(d.wid,d.session_key)
               AND (newer.created_at,newer.legacy_seq)>(d.created_at,d.legacy_seq))"
    };
}

// A stop, expiry or failed send can also leave a cancelled row. Only a
// returned interruption may wake the lead, never a previous turn's result.
macro_rules! group_result {
    () => {
        concat!(
            "(d.status IN ('completed','failed','accepted','reviewing')
              OR (d.status='cancelled' AND d.result_reason='interrupted' AND d.result_at IS NOT NULL))
             AND (d.result_at IS NULL OR d.result_at>=d.sent_at)
             AND (d.result_turn IS NULL OR d.result_turn>d.after_turn)
             AND NOT EXISTS(SELECT FROM app.group_cli_sessions s
                 WHERE (s.wid,s.session_key)=(d.wid,d.session_key) AND s.group_id<>d.group_id) AND ",
            latest_group_dispatch!()
        )
    };
}

impl PgWrite {
    /// Called only after review-active has locked the current round. Keep the
    /// result out of the public card, history and external group deliveries.
    pub(in crate::domains) async fn team_group_result(&mut self, delivery: &V) -> Result<V> {
        trusted(self.context())?;
        let result = one!(
            self,
            concat!(
                "SELECT jsonb_build_object('dispatchId',d.id,'key',d.session_key,'title',d.title,
                    'status',CASE WHEN d.status='accepted' THEN 'completed'
                         WHEN d.status='reviewing' THEN CASE d.result_reason
                             WHEN 'error' THEN 'failed' WHEN 'interrupted' THEN 'cancelled' ELSE 'completed' END
                         ELSE d.status END,
                    'reason',d.result_reason,'error',d.result_error,'reply',d.result_text)
                 FROM app.bot_cli_dispatches d
                 WHERE d.wid=app.current_wid() AND d.group_id=$1 AND d.bot_id=$2 AND d.id=$3
                   AND d.sent_at=$4 AND d.group_root_id=$5 AND d.group_message_id=$6
                   AND d.delivered_at IS NOT NULL AND ",
                group_result!()
            ),
            s(delivery, "group_id"),
            s(delivery, "bot_id"),
            s(delivery, "dispatch_id"),
            delivery["dispatch_sent_at"].as_i64(),
            s(delivery, "root_id"),
            s(delivery, "message_id")
        );
        if result.is_null() {
            return Err(CoreError::Conflict);
        }
        Ok(result)
    }

    pub async fn team_pending_answers(&mut self, group: &str) -> Result<Vec<PendingAnswer>> {
        trusted(self.context())?;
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
        let key = s(a, "key");
        let root = a["rootId"].as_str();
        let token = s(a, "id");
        let bot = s(a, "botId");
        let sent = a["sentAt"].as_i64();
        let now = self.team_time().await?;
        if op == "stop" {
            // Invalidate queued callbacks without rewriting the completed
            // dispatch. D13 cancels any already-running tasks itself.
            exec!(
                self,
                "UPDATE app.group_deliveries SET status='stopped'
                 WHERE wid=app.current_wid() AND group_id=$1 AND ($2::text IS NULL OR root_id=$2)
                   AND dispatch_id IS NOT NULL AND status='queued'",
                group,
                root
            );
            for dispatch in rows!(
                self,
                "SELECT to_jsonb(id) FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND group_id=$1 AND status IN ('running','needs_user') AND ($2::text IS NULL OR group_root_id=$2) FOR UPDATE",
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
                return Ok(!self.team_private_exclusions(Some(key)).await?.is_empty());
            }
            "validate-followup" => {
                return Ok(one!(
                    self,
                    concat!(
                        "SELECT to_jsonb(true) FROM app.bot_cli_dispatches d
                         JOIN app.group_messages m ON (m.wid,m.group_id,m.root_id,m.id)=(d.wid,d.group_id,d.group_root_id,d.group_message_id)
                         JOIN app.group_roots r ON (r.wid,r.id)=(m.wid,m.root_id)
                         WHERE d.wid=app.current_wid() AND d.group_id=$1 AND d.session_key=$2 AND d.bot_id=$3 AND d.id=$4
                           AND m.deleted_at IS NULL AND r.stopped=0
                           AND ($5::bigint IS NULL OR (d.sent_at=$5 AND d.group_root_id=$6 AND d.group_message_id=$7 AND d.delivered_at IS NOT NULL))
                           AND (d.status IN ('running','needs_user','completed','failed','accepted')
                             OR (d.status='reviewing' AND d.result_reason IS DISTINCT FROM 'interrupted')) AND ",
                        latest_group_dispatch!()
                    ),
                    group,
                    key,
                    bot,
                    s(a, "dispatchId"),
                    sent,
                    root,
                    a["messageId"].as_str()
                ) == true);
            }
            "has-open" => {
                return Ok(one!(
                    self,
                    "SELECT to_jsonb(true) FROM app.bot_cli_dispatches WHERE wid=app.current_wid() AND group_id=$1 AND status IN ('running','needs_user') LIMIT 1",
                    group
                ) == true);
            }
            "claim-review" => {
                return Ok(exec!(
                    self,
                    concat!(
                        "UPDATE app.bot_cli_dispatches d SET delivered_at=$5,delivery_attempts=delivery_attempts+1
                         WHERE d.wid=app.current_wid() AND d.group_id=$1 AND d.id=$2 AND d.bot_id=$3 AND d.sent_at=$4
                           AND d.group_root_id=$6 AND d.group_message_id=$7 AND d.delivered_at IS NULL AND ",
                        group_result!()
                    ),
                    group,
                    token,
                    bot,
                    sent,
                    now,
                    root,
                    a["messageId"].as_str()
                ) == 1);
            }
            "review-active" | "current-review" => {
                return Ok(one!(
                    self,
                    concat!(
                        "SELECT to_jsonb(true) FROM app.bot_cli_dispatches d
                         WHERE d.wid=app.current_wid() AND d.group_id=$1 AND d.id=$2 AND d.bot_id=$3 AND d.sent_at=$4
                           AND d.group_root_id=$5 AND ($7::text IS NULL OR d.group_message_id=$7)
                           AND d.delivered_at IS NOT NULL AND ", group_result!(), "
                           AND EXISTS(SELECT FROM app.group_deliveries g
                               WHERE (g.wid,g.group_id,g.root_id,g.message_id,g.bot_id,g.dispatch_id,g.dispatch_sent_at)
                                   =(d.wid,d.group_id,d.group_root_id,d.group_message_id,d.bot_id,d.id,d.sent_at)
                                 AND ($6::text IS NULL OR g.id=$6) AND g.status IN ('queued','running'))
                         FOR SHARE OF d"
                    ),
                    group,
                    token,
                    bot,
                    sent,
                    root,
                    a["deliveryId"].as_str(),
                    a["messageId"].as_str()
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
                "UPDATE app.bot_cli_dispatches SET status='cancelled',send_uncertain=false,answer_ref=NULL,updated_at=$3 WHERE wid=app.current_wid() AND group_id=$1 AND ($2::text IS NULL OR group_root_id=$2) AND status IN ('running','needs_user')",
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
                       AND d.status IN ('running','needs_user')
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
                    WHERE wid=app.current_wid() AND group_id=$1 AND bot_id<>$2 AND status IN ('running','needs_user')",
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

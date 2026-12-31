//! Core permission cards never cross the device answer protocol.
use super::*;
use crate::ReadTx;
use core_domain::access::RequestHash;

pub(super) const SESSION_QUERY:&str="SELECT s.cwd,coalesce(s.repo_root,(SELECT x.repo_root FROM app.cli_agent_sessions x
              WHERE x.wid=s.wid AND x.device_id=s.device_id AND hashtextextended(x.cwd,0)=hashtextextended(s.cwd,0) AND x.cwd=s.cwd AND x.repo_root IS NOT NULL
              ORDER BY x.last_activity_at DESC,x.key LIMIT 1)),s.live_in
             FROM app.cli_agent_sessions s JOIN app.cli_links l USING(wid,device_id)
             WHERE s.wid=app.current_wid() AND s.key=$1 AND s.device_id=$2 AND l.socket=$3
              AND EXISTS(SELECT FROM app.devices d WHERE d.wid=s.wid AND d.id=s.device_id AND d.status='bound' AND d.connection=l.socket)
              AND s.state<>'stopped' AND s.live_in IN ('nexbot','background')
              AND NOT EXISTS(SELECT FROM app.cli_agent_workbench w WHERE w.wid=s.wid AND w.session_key=s.key
                 AND (w.deleted_at IS NOT NULL OR w.archived<>0))
              AND EXISTS(SELECT FROM app.cli_agent_ops o WHERE o.wid=s.wid AND o.device_id=s.device_id
                 AND o.session_key=s.key AND o.status='succeeded' AND o.op IN ('start','continue'))";

pub struct NexSession {
    pub cwd: String,
    pub repo_root: Option<String>,
    pub live_in: String,
}

pub const SESSION_MESSAGE_TOOL: &str = "nexbot:message:confirm";

pub struct NexApproval {
    pub id: String,
    pub key: String,
    pub socket: Uuid,
    pub generation: Uuid,
    pub receipt: String,
    pub digest: RequestHash,
    pub tool: &'static str,
    pub binding: String,
    pub expires: i64,
}

impl<M> PgTx<M> {
    /// Both the inventory and the managed launch record must belong to
    /// this device. A row reported by the device alone grants no authority.
    pub async fn cli_nex_session(&mut self, key: &str, socket: Uuid) -> Result<Option<NexSession>> {
        let (device, _) = session_key(key).ok_or(CoreError::Invalid)?;
        let row: Option<(String, Option<String>, String)> = sqlx::query_as(SESSION_QUERY)
            .bind(key)
            .bind(device)
            .bind(socket)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        Ok(row.map(|(cwd, repo_root, live_in)| NexSession {
            cwd,
            repo_root,
            live_in,
        }))
    }
}
impl PgWrite {
    pub async fn cli_open_nex_card(
        &mut self,
        card: &NexApproval,
        summary: &str,
        detail: &str,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        let now = now_ms();
        if card.expires <= now {
            return Err(CoreError::Timeout);
        }
        if !matches!(
            card.tool,
            "nexbot:secret:confirm"
                | "nexbot:memory:confirm"
                | "nexbot:kb:confirm"
                | "nexbot:todo:confirm"
                | SESSION_MESSAGE_TOOL
        ) {
            return Err(CoreError::Invalid);
        }
        let (device, _) = session_key(&card.key).ok_or(CoreError::Invalid)?;
        self.cli_connected(device, card.socket).await?;
        sqlx::query("SELECT 1 FROM app.cli_agent_sessions WHERE wid=app.current_wid() AND key=$1 AND device_id=$2 AND state<>'stopped' FOR UPDATE")
            .bind(&card.key).bind(device).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Busy)?;
        let mut extra = json!({"binding":card.binding});
        if !detail.is_empty() {
            extra["detail"] = json!(detail)
        }
        let n=sqlx::query("INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,options_json,status,created_at,expires_at)
            SELECT app.current_wid(),$1,$2,'permission',$3,$4,$5,'pending',$6,$7
            WHERE (SELECT count(*) FROM (SELECT 1 FROM app.cli_agent_requests WHERE wid=app.current_wid() AND session_key=$2 AND status='pending' AND expires_at>$6 LIMIT 50) AS pending)<50")
            .bind(&card.id).bind(&card.key).bind(card.tool).bind(c.encrypt_json(&json!({"summary":summary}))?)
            .bind(c.encrypt_json(&extra)?).bind(now).bind(card.expires).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() != 1 {
            return Err(CoreError::Busy);
        }
        self.notify_on_commit(crate::postgres::topics::CLI_REQUESTS);
        Ok(())
    }
    pub async fn cli_decide_nex_card(
        &mut self,
        card: &NexApproval,
        allow: bool,
        c: &WorkspaceCipher,
    ) -> Result<()> {
        self.cli_connected(
            session_key(&card.key).ok_or(CoreError::Invalid)?.0,
            card.socket,
        )
        .await?;
        let extra:String=sqlx::query_scalar("SELECT options_json FROM app.cli_agent_requests
            WHERE wid=app.current_wid() AND id=$1 AND session_key=$2 AND kind='permission' AND tool=$3 AND status='pending' AND expires_at=$4 FOR UPDATE")
            .bind(&card.id).bind(&card.key).bind(card.tool).bind(card.expires)
            .fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Conflict)?;
        if c.decrypt_json::<Value>(&extra)?["binding"] != card.binding {
            return Err(CoreError::Conflict);
        }
        let choice = json!({"decision":if allow{"allow"}else{"deny"},"outcome":"ok"});
        let now = now_ms();
        let n = sqlx::query(
            "UPDATE app.cli_agent_requests SET status='answered',decided_by='nexbot',decision_json=$2
            WHERE wid=app.current_wid() AND id=$1 AND expires_at>$3 AND status='pending'",
        )
        .bind(&card.id)
        .bind(c.encrypt_json(&choice)?)
        .bind(now)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        if n.rows_affected() != 1 {
            return Err(CoreError::Timeout);
        }
        self.queue_withdraw("request", &card.id, now).await?;
        if !allow {
            self.cli_record_denial(&card.receipt, card.digest).await?
        }
        Ok(())
    }
    /// Only the latest confirmed input in the still-open originating turn
    /// can authorize a message. Consume the grant under the same transaction
    /// as enqueue, so failures never spend it and a replay cannot send twice.
    pub async fn cli_take_message_instruction(
        &mut self,
        sender: &Value,
        authorized: &[String],
        request: &str,
        cipher: &WorkspaceCipher,
    ) -> Result<bool> {
        if !matches!(
            self.context().principal(),
            core_domain::access::Principal::Job(_)
        ) {
            return Err(CoreError::Forbidden);
        }
        let row: Option<(String, String)> = sqlx::query_as(
            "WITH latest AS (
               SELECT wid,id,op,status,created_by,created_at,args_json::jsonb AS args
               FROM app.cli_agent_ops WHERE wid=app.current_wid() AND session_key=$1
                 AND op IN ('start','continue','send','steer','interrupt','stop_session')
               ORDER BY created_at DESC,legacy_seq DESC LIMIT 1
             )
             SELECT q.id,q.body FROM latest o JOIN app.cli_agent_outbox q
               ON (q.wid,q.op_id)=(o.wid,o.id)
             WHERE o.op IN ('send','steer') AND o.status='succeeded' AND o.created_by='user'
               AND q.workbench_id=$2 AND q.session_key=$1 AND q.status='confirmed'
               AND NOT EXISTS (SELECT FROM app.cli_session_attention a
                   WHERE a.wid=q.wid AND a.session_key=$1 AND a.turn_ended_at>=o.created_at)
               AND CASE WHEN jsonb_typeof(o.args->'turn')='number' AND o.args->>'turn'<>'0' THEN
                   NOT EXISTS (SELECT FROM app.cli_turn_end e
                       WHERE e.wid=q.wid AND e.session_key=$1 AND e.turn >= (o.args->>'turn')::bigint)
                   -- Steer can omit the turn, and terminal sends can report zero.
                   -- Require a live turn with no subsequent end recorded by Core.
                   ELSE (o.op='steer' OR o.args->'turn'='0'::jsonb)
                     AND EXISTS (SELECT FROM app.cli_agent_sessions s
                       WHERE s.wid=q.wid AND s.key=$1 AND s.state IN ('running','waiting'))
               END
             FOR UPDATE OF q",
        )
        .bind(field(sender, "key")?)
        .bind(field(sender, "workbenchId")?)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((id, encrypted)) = row else {
            return Ok(false);
        };
        let mut body: Value = cipher.decrypt_json(&encrypted)?;
        if body["actor"] != "user"
            || !authorized
                .iter()
                .any(|proof| body["ownerMessage"] == *proof)
        {
            return Ok(false);
        }
        if let Some(consumed) = body["ownerMessageUsed"].as_str() {
            return Ok(consumed == request);
        }
        body["ownerMessageUsed"] = json!(request);
        sqlx::query(
            "UPDATE app.cli_agent_outbox SET body=$2 WHERE wid=app.current_wid() AND id=$1",
        )
        .bind(id)
        .bind(cipher.encrypt_json(&body)?)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(true)
    }

    pub async fn cli_message_denied(&mut self, receipt: &str) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.cli_command_denials
            WHERE wid=app.current_wid() AND event_key=$1)",
        )
        .bind(receipt)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn cli_close_nex_card(&mut self, id: &str, reason: &str) -> Result<bool> {
        let n=sqlx::query("UPDATE app.cli_agent_requests SET status=CASE WHEN $2='timeout' THEN 'expired' ELSE 'resolved' END,decided_by=$2
            WHERE wid=app.current_wid() AND id=$1 AND status='pending'
            AND tool IN ('nexbot:secret:confirm','nexbot:memory:confirm','nexbot:kb:confirm','nexbot:todo:confirm','nexbot:message:confirm')")
            .bind(id).bind(reason).execute(self.connection()).await.map_err(db_error)?;
        if n.rows_affected() == 1 {
            self.queue_withdraw("request", id, now_ms()).await?;
            return Ok(true);
        }
        Ok(false)
    }
    /// The old process's oneshot waiters cannot survive a restart.
    pub async fn cli_reap_nex_cards(&mut self, boot: i64) -> Result<bool> {
        let ids: Vec<String> = sqlx::query_scalar("WITH orphan AS (SELECT id FROM app.cli_agent_requests WHERE wid=app.current_wid() AND status='pending'
              AND tool IN ('nexbot:secret:confirm','nexbot:memory:confirm','nexbot:kb:confirm','nexbot:todo:confirm','nexbot:message:confirm') AND created_at<$1
              ORDER BY created_at,id LIMIT 100 FOR UPDATE SKIP LOCKED)
            UPDATE app.cli_agent_requests SET status='resolved',decided_by='gone'
              WHERE wid=app.current_wid() AND id IN (SELECT id FROM orphan)
            RETURNING id")
            .bind(boot).fetch_all(self.connection()).await.map_err(db_error)?;
        let now = now_ms();
        for id in &ids {
            self.queue_withdraw("request", id, now).await?;
        }
        Ok(ids.len() == 100)
    }
}

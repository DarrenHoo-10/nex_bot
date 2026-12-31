//! Only already-observed device outcomes enter the bounded registration path.
//! Transport, websocket round state and publishing remain in the service.
use super::*;
use crate::postgres::registration::{Registration, sealed::Sealed};
use core_domain::{
    domains::sync_push::Pending,
    legacy_digest::{canonical, hash},
};

/// D23 repository writes in the supplied transaction. Implementations may
/// update durable rows only. No sends, task spawning or separate transactions.
pub trait TeamReceipts: Send + Sync {
    fn team_receipt_ready<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        operation: &'a str,
        source: &'a str,
    ) -> Pending<'a, bool>;
    fn team_request_closed<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        key: &'a str,
        id: &'a str,
    ) -> Pending<'a, ()>;
}

pub struct DeviceReply<'a> {
    /// A single observation survives an ambiguous COMMIT. A replay of the
    /// frame on the wire is a new observation, with no new notifications.
    pub observation: Uuid,
    pub device: &'a str,
    pub socket: Uuid,
    pub frame: &'a Value,
    pub cipher: &'a WorkspaceCipher,
    pub teams: Option<&'a dyn TeamReceipts>,
}

#[derive(Debug)]
pub struct RecordedReply {
    pub valid: bool,
    pub status: String,
    pub changed: bool,
    pub queue: Option<String>,
    pub card: Option<(String, String)>,
    pub card_resolved_by: Option<String>,
    pub session_settings: Option<(String, CliSessionSettings)>,
}

async fn recorded_op_settings(
    tx: &mut PgWrite,
    op_id: &str,
) -> Result<Option<(String, CliSessionSettings)>> {
    let row: Option<(String, Option<String>, String)> = sqlx::query_as(
        "SELECT op, session_key, args_json FROM app.cli_agent_ops
         WHERE wid=app.current_wid() AND id=$1 AND status='succeeded'",
    )
    .bind(op_id)
    .fetch_optional(tx.connection())
    .await
    .map_err(db_error)?;
    let Some((op, Some(session_key), raw_args)) = row else {
        return Ok(None);
    };
    let args: Value = serde_json::from_str(&raw_args).unwrap_or(Value::Null);
    let (permissions, effort) = match op.as_str() {
        "start" | "continue" => (
            args["permissions"]
                .as_str()
                .and_then(normalize_permission_mode)
                .map(str::to_owned),
            args["effort"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        ),
        "send" => (
            None,
            args["claudeSettings"]["effort"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        ),
        _ => return Ok(None),
    };
    if permissions.is_none() && effort.is_none() {
        return Ok(None);
    }
    Ok(Some((
        session_key,
        CliSessionSettings {
            permissions: permissions
                .map(CliSessionPermission::Recorded)
                .unwrap_or_default(),
            effort,
        },
    )))
}

impl Sealed for DeviceReply<'_> {}
impl Registration for DeviceReply<'_> {
    type Output = RecordedReply;
    async fn record(&self, tx: &mut PgWrite) -> Result<RecordedReply> {
        let op = field(self.frame, "opId")?;
        tx.cli_connected(self.device, self.socket).await?;
        let (before, stored, accepted): (String, Option<String>, Option<bool>) = sqlx::query_as(
            "SELECT status,registered_reply,registered_valid FROM app.cli_agent_ops
             WHERE wid=app.current_wid() AND device_id=$1 AND id=$2 FOR UPDATE",
        )
        .bind(self.device)
        .bind(op)
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::NotFound)?;
        let digest = hash(&canonical(&json!([
            self.frame["ok"],
            self.frame["result"],
            self.frame["error"]
        ])));
        let replay = |valid| RecordedReply {
            valid,
            status: before.clone(),
            changed: false,
            queue: None,
            card: None,
            card_resolved_by: None,
            session_settings: None,
        };
        if stored.as_deref() == Some(&digest) {
            let mut outcome = replay(accepted.ok_or(CoreError::Internal)?);
            let (changed,queue):(Option<Uuid>,Option<String>)=sqlx::query_as("SELECT registered_change,registered_queue FROM app.cli_agent_ops WHERE wid=app.current_wid() AND id=$1")
                .bind(op).fetch_one(tx.connection()).await.map_err(db_error)?;
            if changed == Some(self.observation) {
                outcome.changed = true;
                outcome.queue = queue;
                outcome.card = tx.cli_reply_card(self.device, op).await?;
                if let Some((ref key, ref id)) = outcome.card {
                    outcome.card_resolved_by = tx.cli_card_resolved_by(key, id).await?;
                }
                if before == "succeeded" {
                    outcome.session_settings = recorded_op_settings(tx, op).await?;
                }
            }
            return Ok(outcome);
        }

        // A secondary delivery confirmation may retire a native hold, but
        // never replaces the original operation receipt or advances a turn.
        if before == "succeeded" {
            let saved = tx
                .cli_receipt_by_op(op, self.cipher)
                .await?
                .ok_or(CoreError::Conflict)?;
            let result = &self.frame["result"];
            if self.frame["ok"] != true
                || result["delivery"] != "confirmed"
                || ["turn", "started", "accepted"]
                    .iter()
                    .any(|k| saved[*k] != result[*k])
            {
                return Err(CoreError::Conflict);
            }
            let prior:Option<(String,String)>=sqlx::query_as("SELECT session_key,status FROM app.cli_agent_outbox
                WHERE wid=app.current_wid() AND op_id=$1 AND status IN ('sent','confirmed') FOR UPDATE")
                .bind(op).fetch_optional(tx.connection()).await.map_err(db_error)?;
            let Some((key, state)) = prior else {
                return Err(CoreError::Conflict);
            };
            if state == "confirmed" {
                return Ok(replay(true));
            }
            tx.cli_reply(self.device, self.frame, self.cipher).await?;
            let confirmed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.cli_agent_outbox WHERE wid=app.current_wid() AND op_id=$1 AND status='confirmed')")
                .bind(op).fetch_one(tx.connection()).await.map_err(db_error)?;
            if !confirmed {
                return Err(CoreError::Conflict);
            }
            return Ok(RecordedReply {
                queue: Some(key),
                ..replay(true)
            });
        }
        if before == "failed" && stored.is_some() {
            return Err(CoreError::Conflict);
        }
        let binding = if self.teams.is_some() {
            tx.cli_late_team_effect(op).await?
        } else {
            None
        };
        let queue = tx.cli_queue_key(op).await?;
        let valid = tx.cli_reply(self.device, self.frame, self.cipher).await?;
        let status = tx.cli_op_status(op).await?.ok_or(CoreError::NotFound)?;
        // A timeout or "unknown" can later acquire a definitive receipt.
        // Another inconclusive frame cannot change the first observation.
        if before == status && (stored.is_some() || before == "failed") {
            return Err(CoreError::Conflict);
        }
        let changed = before != status;
        // An admitted triage choice was announced when dispatch started.
        // Resolve it silently on success. Only a definite rejection reopens
        // the card and needs a new snapshot for clients.
        if changed && status == "succeeded" {
            tx.cli_close_triage(op).await?;
        }
        let card = tx.cli_reply_card(self.device, op).await?;
        let card_resolved_by = if let Some((ref key, ref id)) = card {
            tx.cli_card_resolved_by(key, id).await?
        } else {
            None
        };
        // On disconnect the op can already be unknown while its question
        // is still pending. Publish the first actual device observation
        // once, even when it only changed the card.
        let changed = changed
            || (stored.is_none()
                && before == "unknown"
                && card_resolved_by.as_deref() == Some("nexbot"));
        sqlx::query("UPDATE app.cli_agent_ops SET registered_reply=$2,registered_valid=$3,registered_change=$4,registered_queue=$5 WHERE wid=app.current_wid() AND id=$1")
            .bind(op).bind(digest).bind(valid).bind(changed.then_some(self.observation)).bind(&queue).execute(tx.connection()).await.map_err(db_error)?;
        if let Some(teams) = self.teams
            && changed
        {
            if let Some((key, id)) = &card
                && card_resolved_by.is_some()
            {
                teams.team_request_closed(tx, key, id).await?;
            }
            if valid
                && matches!(status.as_str(), "succeeded" | "failed")
                && let Some((operation, source)) = binding
            {
                teams.team_receipt_ready(tx, &operation, &source).await?;
            }
        }
        let session_settings = if changed && status == "succeeded" {
            recorded_op_settings(tx, op).await?
        } else {
            None
        };
        Ok(RecordedReply {
            valid,
            status,
            changed,
            queue,
            card,
            card_resolved_by,
            session_settings,
        })
    }
}

pub struct ResolvedRequest<'a> {
    pub observation: Uuid,
    pub device: &'a str,
    pub socket: Uuid,
    pub id: &'a str,
    pub by: &'a str,
    pub teams: Option<&'a dyn TeamReceipts>,
}
impl Sealed for ResolvedRequest<'_> {}
impl Registration for ResolvedRequest<'_> {
    type Output = (String, Uuid);
    async fn record(&self, tx: &mut PgWrite) -> Result<Self::Output> {
        tx.cli_connected(self.device, self.socket).await?;
        let (key,created):(String,i64)=sqlx::query_as("SELECT session_key,created_at FROM app.cli_agent_requests
            WHERE wid=app.current_wid() AND id=$1 AND split_part(session_key,':',1)=$2 AND tool NOT LIKE 'nexbot:%' FOR UPDATE")
            .bind(self.id).bind(self.device).fetch_optional(tx.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        let event = hash(&json!([key, self.id, created]).to_string());
        let digest = core_domain::access::RequestHash::of(self.by.as_bytes());
        if let Some(original) = tx
            .accept_delivery(
                "cli.request.resolved",
                &event,
                digest,
                &self.observation.to_string(),
            )
            .await?
        {
            return Ok((
                key,
                Uuid::parse_str(&original).map_err(|_| CoreError::Internal)?,
            ));
        }
        tx.cli_resolve(self.id, self.device, self.by)
            .await?
            .ok_or(CoreError::Conflict)?;
        if let Some(teams) = self.teams {
            teams.team_request_closed(tx, &key, self.id).await?;
        }
        Ok((key, self.observation))
    }
}

pub struct StoppedAbandoned<'a> {
    pub op: &'a str,
    pub key: &'a str,
}
impl Sealed for StoppedAbandoned<'_> {}
impl Registration for StoppedAbandoned<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        tx.cli_stopped_abandoned(self.op, self.key).await
    }
}

pub struct TeamWake<'a> {
    pub action: &'a Value,
    pub socket: Uuid,
}
impl Sealed for TeamWake<'_> {}
impl Registration for TeamWake<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        let device = field(self.action, "deviceId")?;
        if self.action["op"] != "wake" || !tx.cli_team_bound(self.action).await? {
            return Err(CoreError::Conflict);
        }
        tx.cli_connected(device, self.socket).await?;
        let done:bool=sqlx::query_scalar("SELECT done FROM app.cli_team_deliveries WHERE wid=app.current_wid()
            AND operation IN ('wake','wake-start') AND identity_json->>'deviceId'=$1 AND identity_json->>'sourceKey'=$2 FOR UPDATE")
            .bind(device).bind(field(self.action,"id")?).fetch_optional(tx.connection()).await.map_err(db_error)?.ok_or(CoreError::Conflict)?;
        if done {
            return Ok(());
        }
        tx.cli_bind_team_effect(self.action, None, None, true).await
    }
}

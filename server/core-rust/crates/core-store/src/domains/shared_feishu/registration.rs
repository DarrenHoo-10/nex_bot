//! Replays of an observed provider or downstream response are database-only.
use super::*;
use crate::postgres::registration::{Registration, sealed};
use core_domain::legacy_digest::{canonical, hash};

pub struct GatewaySendResult<'a> {
    pub attempt: Uuid,
    pub outcome: &'a Outcome,
}
impl sealed::Sealed for GatewaySendResult<'_> {}
impl Registration for GatewaySendResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        let (state,mid,evidence)=sqlx::query_as::<_,(String,Option<String>,Option<String>)>(
            "SELECT state,message_id,evidence FROM control.feishu_sends WHERE wid=$1 AND attempt=$2 AND epoch=$3 FOR UPDATE")
            .bind(tx.context().wid()).bind(self.attempt).bind(tx.fence().epoch() as i64)
            .fetch_optional(tx.connection()).await.map_err(db_error)?.ok_or(CoreError::StaleFence)?;
        let outcome = self.outcome;
        if state == "sending" || (state == "unknown" && outcome.state == "sent") {
            return tx.confirm_feishu(self.attempt, outcome).await;
        }
        if state == outcome.state && mid == outcome.message_id && evidence == outcome.evidence {
            return Ok(());
        }
        Err(CoreError::Conflict)
    }
}
pub(super) fn receipt_hash(r: &Receipt) -> String {
    hash(&canonical(&json!(r)))
}
pub struct DispatchResult<'a> {
    pub attempt: Uuid,
    pub delivery: &'a Delivery,
    pub receipt: &'a Receipt,
}
impl sealed::Sealed for DispatchResult<'_> {}
impl Registration for DispatchResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        let d = self.delivery;
        let s = &d.scope;
        if d.digest != digest(d)
            || d.source_key != source(s, &d.kind, &d.message_id)
            || self.receipt.digest != d.digest
            || self.receipt.source_key != d.source_key
            || self.receipt.receipt_id.is_empty()
        {
            return Err(CoreError::InputMismatch);
        }
        let (state,stored)=sqlx::query_as::<_,(String,Option<String>)>(
            "SELECT state,receipt_hash FROM control.feishu_router_inbox WHERE wid=$1 AND app_id=$2
             AND tenant_key=$3 AND chat_id=$4 AND message_id=$5 AND target_wid=$6 AND binding_version=$7
             AND identity_version=$8 AND dispatch_attempt=$9 AND actor_open_id=$10 FOR UPDATE")
            .bind(tx.context().wid()).bind(&s.app_id).bind(&s.tenant_key).bind(&s.chat_id).bind(&d.message_id)
            .bind(d.destination.wid).bind(s.binding_version).bind(s.identity_version).bind(self.attempt).bind(&s.actor_open_id)
            .fetch_optional(tx.connection()).await.map_err(db_error)?.ok_or(CoreError::StaleFence)?;
        match state.as_str() {
            "pending" => tx
                .finish_feishu(d, Some(self.receipt))
                .await?
                .then_some(())
                .ok_or(CoreError::StaleFence),
            "routed" if stored == Some(receipt_hash(self.receipt)) => Ok(()),
            "routed" => Err(CoreError::Conflict),
            _ => Err(CoreError::StaleFence),
        }
    }
}
pub(super) fn handoff_hash(
    last: Option<&str>,
    disconnected: i64,
    authenticated: i64,
    catchup: &str,
) -> String {
    hash(&json!([last, disconnected, authenticated, catchup]).to_string())
}
pub struct SocketOpened<'a> {
    pub app: &'a str,
    pub generation: Uuid,
    pub last: Option<&'a str>,
    pub disconnected: i64,
    pub authenticated: i64,
    pub catchup: &'a str,
}
impl sealed::Sealed for SocketOpened<'_> {}
impl Registration for SocketOpened<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        let (state,stored)=sqlx::query_as::<_,(String,Option<String>)>(
            "SELECT a.connection,h.registration_hash FROM control.shared_feishu_apps a
             LEFT JOIN control.feishu_handoffs h ON h.wid=a.wid AND h.app_id=a.app_id AND h.generation=a.ws_generation
             WHERE a.wid=$1 AND a.app_id=$2 AND a.ws_generation=$3 AND a.ws_epoch=$4 FOR UPDATE OF a")
            .bind(tx.context().wid()).bind(self.app).bind(self.generation).bind(tx.fence().epoch() as i64)
            .fetch_optional(tx.connection()).await.map_err(db_error)?.ok_or(CoreError::StaleFence)?;
        if state == "connected" {
            return (stored
                == Some(handoff_hash(
                    self.last,
                    self.disconnected,
                    self.authenticated,
                    self.catchup,
                )))
            .then_some(())
            .ok_or(CoreError::Conflict);
        }
        tx.activate_feishu_socket(self.app, self.generation).await?;
        tx.handoff_feishu(
            self.app,
            self.generation,
            self.last,
            self.disconnected,
            self.authenticated,
            self.catchup,
        )
        .await
    }
}
pub struct SocketClosed<'a> {
    pub app: &'a str,
    pub generation: Uuid,
}
impl sealed::Sealed for SocketClosed<'_> {}
impl Registration for SocketClosed<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        // Both updates are conditional on the original generation. Replaying
        // the close leaves the observed close time and any new owner intact.
        tx.feishu_disconnect(self.app, self.generation).await
    }
}

use super::*;
use crate::{events::RequestHash, postgres::Attempt};
use core_domain::domains::{approvals::REVIEW, connectors::WORK, external_bots::WAKE};

impl PgWrite {
    /// Called only inside Registration::record. The hash is rolled back with
    /// the business changes on every error, including a lost write fence.
    pub(in crate::domains) async fn new_workflow_result(
        &mut self,
        a: &Attempt,
        kind: &'static str,
        digest: RequestHash,
    ) -> Result<bool> {
        if a.kind != kind {
            return Err(CoreError::StaleFence);
        }
        let table = match kind {
            REVIEW => "app.auto_approval_usage",
            WORK => "app.connector_work",
            WAKE => "app.external_wakes",
            _ => return Err(CoreError::Invalid),
        };
        self.lock_workflow().await?;
        let wid = self.context().wid();
        let epoch = i64::try_from(self.fence().epoch()).map_err(|_| CoreError::StaleFence)?;
        let (state, stored): (String,Option<Vec<u8>>) = sqlx::query_as(&format!(
            "SELECT o.state,r.outcome_hash FROM app.outbox o JOIN {table} r ON (r.wid,r.id)=(o.wid,o.payload_ref)
             WHERE o.wid=$1 AND o.effect_key=$2 AND o.kind=$3 AND o.payload_ref=$4
             AND o.attempt_id=$5 AND o.claim_epoch=$6 FOR UPDATE OF o,r"))
            .bind(wid).bind(a.key.as_str()).bind(kind).bind(&a.payload_ref)
            .bind(a.attempt_id).bind(epoch).fetch_optional(self.connection()).await.map_err(db_error)?
            .ok_or(CoreError::StaleFence)?;
        if let Some(prior) = stored {
            return if prior == digest.bytes().as_slice()
                && matches!(state.as_str(), "sent" | "failed" | "unknown")
            {
                Ok(false)
            } else {
                Err(CoreError::Conflict)
            };
        }
        if state != "sending" {
            return Err(CoreError::StaleFence);
        }
        sqlx::query(&format!(
            "UPDATE {table} SET outcome_hash=$3 WHERE wid=$1 AND id=$2"
        ))
        .bind(wid)
        .bind(&a.payload_ref)
        .bind(digest.bytes().as_slice())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(true)
    }
}

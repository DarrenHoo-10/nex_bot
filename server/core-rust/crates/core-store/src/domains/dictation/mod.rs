//! D05 · dictation (group 4).

use crate::ReadTx;
use crate::postgres::{Attempt, PgWrite, db_error};
use core_domain::{Result, legacy_digest::hash};

impl PgWrite {
    /// The caller has just started a new utterance. Supersede only finished,
    /// unanswered attempts in this session. Other live streams may coexist.
    pub async fn retire_dictation(&mut self, session_hash: &str, request: &str) -> Result<()> {
        self.recover_delivery_page(crate::domains::sync_push::DeliveryQueue::Dictation)
            .await?;
        let w = self.context().wid();
        sqlx::query("SELECT control.reconcile_effect(effect_key,attempt_id,'dictation-closed',$3,'cancelled',NULL)
          FROM (SELECT effect_key,attempt_id FROM app.outbox WHERE wid=$1 AND kind LIKE 'dictation.%'
          AND state='unknown' AND payload_ref=$2 ORDER BY effect_key LIMIT 32 FOR UPDATE SKIP LOCKED) old")
            .bind(w).bind(session_hash).bind(hash(request)).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn abort_unsent_dictation(&mut self, attempt: &Attempt) -> Result<()> {
        let w = self.context().wid();
        let epoch = self.fence().epoch() as i64;
        sqlx::query("UPDATE app.outbox SET state=CASE WHEN state='sending' THEN 'failed' ELSE 'cancelled' END,claim_until=NULL
          WHERE wid=$1 AND kind LIKE 'dictation.%' AND effect_key=$2 AND claim_epoch=$3 AND attempt_id=$4 AND state IN ('claimed','sending')")
            .bind(w).bind(attempt.key.as_str()).bind(epoch).bind(attempt.attempt_id).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn cancel_dictation(&mut self, attempt: &Attempt) -> Result<()> {
        sqlx::query(
            "SELECT control.reconcile_effect($1,$2,'dictation-closed',$3,'cancelled',NULL)",
        )
        .bind(attempt.key.as_str())
        .bind(attempt.attempt_id)
        .bind(hash("client-cancel"))
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
}

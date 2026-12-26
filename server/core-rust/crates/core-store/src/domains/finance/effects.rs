use super::*;

/// Parsed only from W's own receipt keys. Never accept an operation or
/// object identifier from the request as evidence of a completed effect.
pub struct PendingEffect {
    pub attempt: Uuid,
    pub operation: String,
    pub unknown: bool,
    pub due: bool,
    checks: i32,
}
impl PendingEffect {
    pub fn view(&self) -> Value {
        json!({"attempt":self.attempt,"state":if self.unknown {"unknown"} else {"sending"}})
    }
}
impl<M: Send> PgTx<M> {
    pub async fn finance_pending(&mut self, object: &str) -> Result<Option<PendingEffect>> {
        let row = sqlx::query_as::<_, (Uuid, String, bool,bool,i32)>(
            "SELECT attempt,operation,state='unknown',checks<6 AND check_after<=$3,checks FROM app.finance_receipts
             WHERE wid=$1 AND effect_object=$2 AND state IN ('sending','unknown')
             ORDER BY created_at,attempt LIMIT 1",
        )
        .bind(self.context().wid())
        .bind(object)
        .bind(now())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(
            row.map(|(attempt, operation, unknown, due, checks)| PendingEffect {
                checks,
                due,
                attempt,
                operation,
                unknown,
            }),
        )
    }
}
impl PgWrite {
    /// Serialize the check and reservation, including competing requests
    /// for different owners of the same managed app. No I/O under this lock.
    pub async fn finance_start(
        &mut self,
        object: &str,
        suffix: &str,
        retry: Option<Uuid>,
    ) -> Result<Uuid> {
        self.lock_workflow().await?;
        match (self.finance_pending(object).await?, retry) {
            (None, None) => (),
            (Some(p), Some(id)) if p.attempt == id && p.unknown => {
                self.finance_retire(object, id, "restarted").await?;
            }
            (Some(_), None) => return Err(CoreError::UnknownEffect),
            _ => return Err(CoreError::Conflict),
        }
        self.finance_reserve(&format!("{object}:{suffix}")).await
    }

    // Explicit close is scoped to the current object and attempt. The
    // archive insert and removal of its active key are a single statement.
    pub async fn finance_retire(
        &mut self,
        object: &str,
        attempt: Uuid,
        reason: &str,
    ) -> Result<()> {
        self.lock_workflow().await?;
        if !matches!(reason, "cancelled" | "restarted" | "unsent" | "not_applied") {
            return Err(CoreError::Invalid);
        }
        let epoch = self.fence().epoch() as i64;
        if run!(self,"WITH retired AS (
                    DELETE FROM app.finance_receipts
                    WHERE wid=$1 AND effect_object=$2 AND attempt=$3 AND
                      (CASE WHEN $4='unsent' THEN state='sending' AND claim_epoch=$5 ELSE state='unknown' END)
                    RETURNING wid,attempt,operation,state)
                INSERT INTO app.finance_closed(wid,attempt,operation,prior_state,reason,closed_at)
                SELECT wid,attempt,operation,state,$4,$6 FROM retired",
                object,attempt,reason,epoch,now())!=1{return Err(CoreError::Conflict)}
        Ok(())
    }
    pub(super) async fn finance_remove_compactions(&mut self, conversation: &str) -> Result<()> {
        run!(
            self,
            "WITH retired AS (
                    DELETE FROM app.finance_receipts
                    WHERE wid=$1 AND effect_object=$2 AND state IN ('unknown','sending')
                    RETURNING wid,attempt,operation,state)
                INSERT INTO app.finance_closed(wid,attempt,operation,prior_state,reason,closed_at)
                SELECT wid,attempt,operation,state,'removed',$3 FROM retired",
            format!("compact:{conversation}"),
            now()
        );
        Ok(())
    }
    /// Reconcile a previous owner epoch only from a fresh observation of
    /// the exact app/version/target, never from a stale worker's response.
    pub async fn finance_observed_channel(&mut self, operation: &str, attempt: Uuid) -> Result<()> {
        self.lock_workflow().await?;
        if !operation.starts_with("channel:")
            || run!(
                self,
                "UPDATE app.finance_receipts SET state='sent'
             WHERE wid=$1 AND operation=$2 AND attempt=$3 AND state='unknown'",
                operation,
                attempt
            ) != 1
                && one!(
                    self,
                    "SELECT to_jsonb(attempt) FROM app.finance_receipts
                WHERE wid=$1 AND operation=$2 AND attempt=$3 AND state='sent'",
                    operation,
                    attempt
                )
                .is_none()
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    pub(super) async fn finance_defer(&mut self, pending: &PendingEffect) -> Result<()> {
        run!(
            self,
            "UPDATE app.finance_receipts SET checks=checks+1,
                        check_after=$3::bigint + (30000::bigint << checks)
                    WHERE wid=$1 AND attempt=$2 AND state='unknown' AND checks<6 AND checks=$4",
            pending.attempt,
            now(),
            pending.checks
        );
        Ok(())
    }
    // Older builds persisted compaction and renewal intents. Refresh is repeatable and
    // guarded by a lease CAS. Retire those old locks in bounded batches.
    pub(super) async fn finance_clear_renewals(&mut self) -> Result<bool> {
        Ok(run!(self,"WITH retired AS (
            DELETE FROM app.finance_receipts WHERE wid=$1 AND ctid=ANY(ARRAY(
                SELECT ctid FROM app.finance_receipts WHERE wid=$1 AND (operation LIKE 'renew:%' OR operation LIKE 'compact:%')
                AND state IN ('sending','unknown') ORDER BY created_at LIMIT 128 FOR UPDATE SKIP LOCKED))
            RETURNING wid,attempt,operation,state)
            INSERT INTO app.finance_closed(wid,attempt,operation,prior_state,reason,closed_at)
            SELECT wid,attempt,operation,state,'renewable',$2 FROM retired",now())==128)
    }
    pub async fn finance_close_exchange(&mut self, digest: &str) -> Result<()> {
        if run!(
            self,
            "UPDATE control.finance_exchange SET state='closed',closed_at=$3
                      WHERE wid=$1 AND digest=$2 AND state='unknown'",
            digest,
            now()
        ) != 1
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
}

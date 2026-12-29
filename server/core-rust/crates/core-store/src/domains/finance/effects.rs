use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelOutcome {
    Applied,
    Unsent,
    NotApplied,
    Cancelled,
}
impl ChannelOutcome {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::Applied => "sent",
            Self::Unsent => "unsent",
            Self::NotApplied => "not_applied",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Parsed only from W's own receipt keys. Never accept an operation or
/// object identifier from the request as evidence of a completed effect.
pub struct PendingEffect {
    pub attempt: Uuid,
    pub operation: String,
    pub unknown: bool,
    pub due: bool,
    pub previous_owner: Option<String>,
    pub resume: Option<ChannelOutcome>,
    pub review_version: Option<i64>,
    checks: i32,
}
impl PendingEffect {
    pub fn view(&self) -> Value {
        json!({"attempt":self.attempt,"state":if self.unknown {"unknown"} else {"sending"}})
    }
}
impl<M: Send> PgTx<M> {
    /// Check persisted ownership evidence even when this boot has no Stock
    /// configuration. A closed attempt is still evidence of a managed app.
    pub(crate) async fn admit_private_channel(&mut self, app: &str, leased: bool) -> Result<()> {
        let object = format!("channel:{app}");
        if self.finance_pending(&object).await?.is_some() {
            return Err(CoreError::UnknownEffect);
        }
        if !leased {
            let managed: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM app.finance_receipts WHERE wid=$1 AND effect_object=$2)
                     OR EXISTS(SELECT FROM app.finance_closed WHERE wid=$1 AND operation LIKE 'channel:%'
                          AND regexp_replace(operation, ':[0-9]+:[^:]+$', '')=$2)"
            ).bind(self.context().wid()).bind(object).fetch_one(self.connection()).await.map_err(db_error)?;
            if managed {
                return Err(CoreError::Forbidden);
            }
        }
        Ok(())
    }

    pub async fn finance_pending(&mut self, object: &str) -> Result<Option<PendingEffect>> {
        let row = sqlx::query_as::<
            _,
            (
                Uuid,
                String,
                bool,
                bool,
                i32,
                Option<String>,
                Option<String>,
                Option<i64>,
            ),
        >(
            "SELECT attempt,operation,state='unknown',
                    review_version IS NULL AND (checks<6 OR operation LIKE 'channel:%') AND check_after<=$3,
                    checks,previous_owner,resume_reason,review_version FROM app.finance_receipts
             WHERE wid=$1 AND effect_object=$2 AND state IN ('sending','unknown')
             ORDER BY created_at,attempt LIMIT 1",
        )
        .bind(self.context().wid())
        .bind(object)
        .bind(now())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((
            attempt,
            operation,
            unknown,
            due,
            checks,
            previous_owner,
            reason,
            review_version,
        )) = row
        else {
            return Ok(None);
        };
        let resume = match reason.as_deref() {
            None => None,
            Some("sent") => Some(ChannelOutcome::Applied),
            Some("unsent") => Some(ChannelOutcome::Unsent),
            Some("not_applied") => Some(ChannelOutcome::NotApplied),
            Some("cancelled") => Some(ChannelOutcome::Cancelled),
            _ => return Err(CoreError::Invalid),
        };
        Ok(Some(PendingEffect {
            attempt,
            operation,
            unknown,
            due,
            checks,
            previous_owner,
            resume,
            review_version,
        }))
    }
}
impl PgWrite {
    pub async fn finance_start_channel(
        &mut self,
        object: &str,
        suffix: &str,
        retry: Option<Uuid>,
        previous_owner: &str,
    ) -> Result<PendingEffect> {
        if !object.starts_with("channel:") || !matches!(previous_owner, "core" | "stock" | "paused")
        {
            return Err(CoreError::Invalid);
        }
        let attempt = self.finance_start(object, suffix, retry).await?;
        run!(
            self,
            "UPDATE app.finance_receipts SET previous_owner=$3 WHERE wid=$1 AND attempt=$2",
            attempt,
            previous_owner
        );
        self.finance_pending(object)
            .await?
            .filter(|p| p.attempt == attempt)
            .ok_or(CoreError::Conflict)
    }

    pub(super) async fn finance_need_resume(
        &mut self,
        pending: &PendingEffect,
        outcome: ChannelOutcome,
    ) -> Result<()> {
        let epoch = self.fence().epoch() as i64;
        if run!(
            self,
            "UPDATE app.finance_receipts SET state='unknown',resume_reason=$4,
                review_version=NULL, check_after=0
            WHERE wid=$1 AND attempt=$2 AND operation=$3
              AND ((state='sending' AND claim_epoch=$5) OR state='unknown')
              AND review_version IS NOT DISTINCT FROM $6::bigint
              AND (resume_reason IS NULL OR (review_version IS NOT NULL AND resume_reason=$4))",
            pending.attempt,
            &pending.operation,
            outcome.reason(),
            epoch,
            pending.review_version
        ) != 1
            && one!(
                self,
                "SELECT to_jsonb(attempt) FROM app.finance_receipts
            WHERE wid=$1 AND attempt=$2 AND operation=$3 AND state='unknown'
              AND resume_reason=$4 AND review_version IS NULL",
                pending.attempt,
                &pending.operation,
                outcome.reason()
            )
            .is_none()
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }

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
            (Some(p), Some(id)) if p.attempt == id && p.unknown && p.resume.is_none() => {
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
        self.retire_effect(object, attempt, reason, None).await
    }

    // Only a confirmed, newer non-Core owner permits cancellation of an
    // outstanding resume. A normal cancellation cannot discard that duty.
    pub(super) async fn retire_effect(
        &mut self,
        object: &str,
        attempt: Uuid,
        reason: &str,
        superseded: Option<(i64, ChannelOutcome)>,
    ) -> Result<()> {
        self.lock_workflow().await?;
        if !matches!(reason, "cancelled" | "restarted" | "unsent" | "not_applied") {
            return Err(CoreError::Invalid);
        }
        let epoch = self.fence().epoch() as i64;
        if run!(
            self,
            "WITH retired AS (
                    DELETE FROM app.finance_receipts
                    WHERE wid=$1 AND effect_object=$2 AND attempt=$3 AND
                      (($7::bigint IS NULL AND (resume_reason IS NULL OR resume_reason=$4)) OR
                       ($4='cancelled' AND review_version=$7 AND resume_reason=$8)) AND
                      ((state='sending' AND $4='unsent' AND claim_epoch=$5) OR
                       (state='unknown' AND ($4<>'unsent' OR resume_reason='unsent')))
                    RETURNING wid,attempt,operation,state)
                INSERT INTO app.finance_closed(wid,attempt,operation,prior_state,reason,closed_at)
                SELECT wid,attempt,operation,state,$4,$6 FROM retired",
            object,
            attempt,
            reason,
            epoch,
            now(),
            superseded.map(|(version, _)| version),
            superseded.map(|(_, reason)| reason.reason())
        ) != 1
        {
            return Err(CoreError::Conflict);
        }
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
             WHERE wid=$1 AND operation=$2 AND attempt=$3 AND state='unknown'
               AND (resume_reason IS NULL OR resume_reason='sent')",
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
    pub(super) async fn finance_review(
        &mut self,
        pending: &PendingEffect,
        version: i64,
    ) -> Result<()> {
        if run!(
            self,
            "UPDATE app.finance_receipts SET review_version=$4
             WHERE wid=$1 AND attempt=$2 AND operation=$3 AND state='unknown'
               AND resume_reason IS NOT DISTINCT FROM $5::text AND checks=$6
               AND (review_version IS NULL OR review_version<$4)",
            pending.attempt,
            &pending.operation,
            version,
            pending.resume.map(ChannelOutcome::reason),
            pending.checks
        ) != 1
            && one!(
                self,
                "SELECT to_jsonb(attempt) FROM app.finance_receipts
             WHERE wid=$1 AND attempt=$2 AND operation=$3 AND state='unknown' AND review_version=$4
               AND resume_reason IS NOT DISTINCT FROM $5::text",
                pending.attempt,
                &pending.operation,
                version,
                pending.resume.map(ChannelOutcome::reason)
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
                        check_after=$3::bigint + (30000::bigint << LEAST(checks,5))
                    WHERE wid=$1 AND attempt=$2 AND state='unknown' AND checks=$4 AND review_version IS NULL
                      AND (checks<6 OR operation LIKE 'channel:%')",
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

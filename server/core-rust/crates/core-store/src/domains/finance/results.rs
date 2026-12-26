use super::*;
use crate::postgres::registration::{Registration, sealed};

/// An edge exchange has already contacted Stock. The same session and
/// bearer digest are retained across attempts, never the one-use code.
pub struct ExchangeResult<'a> {
    pub session: &'a str,
    pub outcome: ExchangeOutcome<'a>,
}
pub enum ExchangeOutcome<'a> {
    Local {
        digest: &'a str,
        grant: &'a Value,
        primary: Uuid,
    },
    Legacy,
    Unsent,
    Failed,
    Unknown,
}

impl sealed::Sealed for ExchangeResult<'_> {}
impl Registration for ExchangeResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        let state = match self.outcome {
            ExchangeOutcome::Local {
                digest,
                grant,
                primary,
            } => {
                return tx.finance_issue(self.session, digest, grant, primary).await;
            }
            ExchangeOutcome::Legacy => "sent",
            ExchangeOutcome::Unsent => "unsent",
            ExchangeOutcome::Failed => "failed",
            ExchangeOutcome::Unknown => "unknown",
        };
        tx.finance_end(self.session, state).await
    }
}

/// Only the observation enters the transaction. Managed transfer, quiesce,
/// resume and ownership calls remain outside the retry boundary.
pub enum TransferResult<'a> {
    Unknown(&'a PendingEffect),
    NeedResume(&'a PendingEffect, ChannelOutcome),
    Settled(&'a PendingEffect, ChannelOutcome),
    Deferred(&'a PendingEffect),
    Review(&'a PendingEffect, i64),
    Superseded(&'a PendingEffect, i64),
}

impl sealed::Sealed for TransferResult<'_> {}
impl Registration for TransferResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        tx.lock_workflow().await?;
        let (pending, outcome, superseded) = match *self {
            Self::Unknown(p) => return tx.finance_complete(p.attempt, "unknown").await,
            Self::NeedResume(p, outcome) => return tx.finance_need_resume(p, outcome).await,
            Self::Deferred(p) => return tx.finance_defer(p).await,
            Self::Review(p, version) => return tx.finance_review(p, version).await,
            Self::Superseded(p, version) => (
                p,
                ChannelOutcome::Cancelled,
                Some((version, p.resume.ok_or(CoreError::Conflict)?)),
            ),
            Self::Settled(p, outcome) => (p, outcome, None),
        };
        let operation = &pending.operation;
        let attempt = pending.attempt;
        if outcome == ChannelOutcome::Applied {
            return if pending.unknown {
                tx.finance_observed_channel(operation, attempt).await
            } else {
                tx.finance_complete(attempt, "sent").await
            };
        }
        let reason = outcome.reason();
        if one!(
            tx,
            "SELECT to_jsonb(attempt) FROM app.finance_closed
                      WHERE wid=$1 AND attempt=$2 AND operation=$3 AND reason=$4",
            attempt,
            operation,
            reason
        )
        .is_some()
        {
            return Ok(());
        }
        let (object, _) = operation
            .rsplit_once(':')
            .and_then(|(key, _)| key.rsplit_once(':'))
            .ok_or(CoreError::Invalid)?;
        tx.retire_effect(object, attempt, reason, superseded).await
    }
}

/// Encryption happens once before retry. The original binding CAS still
/// rejects an unrelated rotation or a change of owner.
pub struct RenewedLease<'a> {
    pub binding: &'a Value,
    pub lease: &'a str,
    pub expires: i64,
}
impl sealed::Sealed for RenewedLease<'_> {}
impl Registration for RenewedLease<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        tx.lock_workflow().await?;
        let b = self.binding;
        if one!(
            tx,
            &format!(
                "{BINDING} AND b.grant_id=$3 AND b.lease=$4 AND b.issuer=$5
            AND b.subject=$6 AND c.version=$7 AND b.expires_at=$8 FOR UPDATE OF b FOR SHARE OF c"
            ),
            s(&b["instance_id"]),
            s(&b["grant_id"]),
            self.lease,
            s(&b["issuer"]),
            s(&b["subject"]),
            number(&b["version"]),
            self.expires
        )
        .is_some()
        {
            return Ok(());
        }
        tx.finance_renew(b, self.lease, self.expires).await
    }
}

/// Reports::stage only stages a durable intent in the caller's transaction.
/// A committed cursor is the replay barrier for the whole batch.
pub struct ReportBatch<'a> {
    pub binding: &'a Value,
    pub feed: Feed,
    pub after: i64,
    pub data: &'a Value,
    pub reports: &'a dyn Reports<PgWrite>,
}
impl sealed::Sealed for ReportBatch<'_> {}
impl Registration for ReportBatch<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        tx.finance_reports(self.binding, self.feed, self.after, self.data, self.reports)
            .await
    }
}

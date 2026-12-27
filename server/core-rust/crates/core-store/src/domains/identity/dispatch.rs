use super::*;
use crate::postgres::registration::{Registration, sealed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchOutcome {
    Delivered,
    Retry(Option<Rejection>),
    Revoked(Option<bool>),
    RevocationNotSent,
}

impl DispatchOutcome {
    fn label(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Retry(Some(reason)) => reason.reason(),
            Self::Retry(None) => "deferred",
            Self::Revoked(Some(true)) => "revoked",
            Self::Revoked(Some(false)) => "unconfirmed",
            Self::Revoked(None) => "unusable",
            Self::RevocationNotSent => "not_dispatched",
        }
    }
}

pub struct DispatchReceipt<'a> {
    pub id: &'a str,
    pub attempt: Uuid,
    pub outcome: DispatchOutcome,
}

impl sealed::Sealed for DispatchReceipt<'_> {}
impl Registration for DispatchReceipt<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        let wid = tx.context().wid();
        let (kind, state, prior): (String, String, Option<String>) = sqlx::query_as(
            "SELECT kind,state,dispatch_result FROM control.identity_effect
             WHERE wid=$1 AND id=$2 AND dispatch_id=$3 FOR UPDATE",
        )
        .bind(wid)
        .bind(self.id)
        .bind(self.attempt)
        .fetch_optional(tx.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Conflict)?;
        let label = self.outcome.label();
        if let Some(saved) = prior {
            return if saved == label {
                Ok(())
            } else {
                Err(CoreError::Conflict)
            };
        }
        let revoke = matches!(kind.as_str(), "logout" | "expire_login" | "register_revoke");
        if state != "sending"
            || revoke
                != matches!(
                    self.outcome,
                    DispatchOutcome::Revoked(_) | DispatchOutcome::RevocationNotSent
                )
        {
            return Err(CoreError::Conflict);
        }
        match self.outcome {
            DispatchOutcome::Delivered => {
                tx.finish_identity_effect(self.id, "done").await?;
                tx.settle_auto_grant(self.id).await?;
            }
            DispatchOutcome::Retry(reason) => tx.retry_change(self.id, reason).await?,
            DispatchOutcome::Revoked(result) => tx.finish_revoke(self.id, result).await?,
            DispatchOutcome::RevocationNotSent => {
                // Shutdown won the race with COMMIT. Refund both reservations
                // without consuming a remote attempt or waiting a minute.
                let at = now();
                sqlx::query(
                    "UPDATE control.identity_effect SET state='ready',attempts=attempts-1,
                    updated_at=$3,due_ms=0 WHERE wid=$1 AND id=$2",
                )
                .bind(wid)
                .bind(self.id)
                .bind(at)
                .execute(tx.connection())
                .await
                .map_err(db_error)?;
                if let Some(session) = self.id.strip_prefix("logout:") {
                    sqlx::query("UPDATE control.identity_revocations SET attempts=attempts-1,next_attempt_at=$3
                        WHERE wid=$1 AND session_id=$2")
                        .bind(wid).bind(session).bind(at).execute(tx.connection()).await.map_err(db_error)?;
                }
            }
        }
        sqlx::query("UPDATE control.identity_effect SET dispatch_result=$3 WHERE wid=$1 AND id=$2")
            .bind(wid)
            .bind(self.id)
            .bind(label)
            .execute(tx.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
}

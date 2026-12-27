//! The caller owns the network request. These records borrow only the
//! observed result and transaction-local authorization/persistence ports.
use super::{Action, Catalog, Change, DirectoryNames, ImageTarget, Links, PgWrite, db_error};
use crate::postgres::{
    Attempt, Outcome, PgRead,
    registration::{Registration, sealed},
};
use core_domain::{CoreError, Result};

type Ports = dyn Links<PgWrite, PgRead>;

// Serialize a possible lost-COMMIT replay with recovery. A completed
// attempt never gets to publish its business changes a second time.
async fn previous(tx: &mut PgWrite, a: &Attempt, prefix: &str) -> Result<Option<String>> {
    if a.kind.strip_prefix(prefix) != Some(a.payload_ref.as_str()) {
        return Err(CoreError::Invalid);
    }
    let epoch = i64::try_from(tx.fence().epoch()).map_err(|_| CoreError::Internal)?;
    let (state, receipt) = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT state,receipt_ref FROM app.outbox WHERE wid=app.current_wid() AND effect_key=$1
         AND attempt_id=$2 AND kind=$3 AND payload_ref=$4 AND claim_epoch=$5 FOR UPDATE",
    )
    .bind(a.key.as_str())
    .bind(a.attempt_id)
    .bind(&a.kind)
    .bind(&a.payload_ref)
    .bind(epoch)
    .fetch_optional(tx.connection())
    .await
    .map_err(db_error)?
    .ok_or(CoreError::Conflict)?;
    match state.as_str() {
        "sending" => Ok(None),
        "sent" if receipt.is_some() => Ok(receipt),
        _ => Err(CoreError::Conflict),
    }
}

pub struct DirectoryResult<'a> {
    pub attempt: &'a Attempt,
    pub links: &'a Ports,
    pub bot: Option<&'a str>,
    pub provider: &'a str,
    pub endpoint: &'a str,
    pub names: DirectoryNames<'a>,
}
impl sealed::Sealed for DirectoryResult<'_> {}
impl Registration for DirectoryResult<'_> {
    // Losing access after dispatch commits the receipt but returns the
    // authorization error. A transient database error retries both writes.
    type Output = Result<()>;
    async fn record(&self, tx: &mut PgWrite) -> Result<Self::Output> {
        tx.lock_workflow().await?;
        if let Some(receipt) = previous(tx, self.attempt, "models.list:").await? {
            return match receipt.as_str() {
                "listed" => Ok(Ok(())),
                "listed-withheld" => Ok(Err(CoreError::Forbidden)),
                _ => Err(CoreError::Conflict),
            };
        }
        let access = self
            .links
            .authorize(tx, self.bot)
            .await
            .and_then(|account| Action::List.check(account.owner));
        match access {
            Err(error @ (CoreError::Busy | CoreError::Timeout | CoreError::StaleFence)) => {
                Err(error)
            }
            Err(error) => {
                tx.finish(self.attempt, Outcome::Sent("listed-withheld"))
                    .await?;
                Ok(Err(error))
            }
            Ok(()) => {
                tx.save_directory(self.provider, self.endpoint, &self.names)
                    .await?;
                tx.finish(self.attempt, Outcome::Sent("listed")).await?;
                Ok(Ok(()))
            }
        }
    }
}

pub struct CatalogResult<'a> {
    pub attempt: &'a Attempt,
    pub links: &'a Ports,
    pub catalog: &'a Catalog,
    pub status: &'static str,
}
impl sealed::Sealed for CatalogResult<'_> {}
impl Registration for CatalogResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        if let Some(receipt) = previous(tx, self.attempt, "models.refresh:").await? {
            return if receipt == self.status {
                Ok(())
            } else {
                Err(CoreError::Conflict)
            };
        }
        Action::Refresh.check(self.links.authorize(tx, None).await?.owner)?;
        tx.save_model_catalog(self.catalog).await?;
        tx.finish(self.attempt, Outcome::Sent(self.status)).await
    }
}

pub struct ImageResult<'a> {
    pub attempt: &'a Attempt,
    pub links: &'a Ports,
    pub target: &'a ImageTarget,
    pub model_id: &'a str,
    pub mime: &'a str,
    pub bytes: &'a [u8],
}
impl ImageResult<'_> {
    pub const DISCARDED: &'static str = "models.image.discarded";

    // The provider completed. A stale run can never consume these bytes.
    // Commit the audit and terminal receipt together, including on the
    // final reconciliation after a busy save or a lost COMMIT response.
    async fn settled(&self, tx: &mut PgWrite, revoked: bool) -> Result<Option<String>> {
        tx.lock_workflow().await?;
        if let Some(receipt) = previous(tx, self.attempt, "models.image:").await? {
            return Ok(Some(receipt));
        }
        let Some(reason) = tx
            .image_discard_reason(self.target)
            .await?
            .or(revoked.then_some("session_revoked"))
        else {
            return Ok(None);
        };
        self.links
            .changed(
                tx,
                Change {
                    audit: Some((
                        "model.image.discarded",
                        &self.attempt.payload_ref,
                        serde_json::json!({
                            "attemptId": self.attempt.attempt_id,
                            "runGeneration": self.target.run_generation,
                            "reason": reason,
                        }),
                    )),
                    summary: None,
                },
            )
            .await?;
        tx.finish(self.attempt, Outcome::Sent(Self::DISCARDED))
            .await?;
        Ok(Some(Self::DISCARDED.into()))
    }

    /// A live run whose bytes could not be persisted still needs reconciliation.
    pub async fn mark_unsaved(&self, tx: &mut PgWrite) -> Result<Option<String>> {
        if let Some(receipt) = self.settled(tx, false).await? {
            return Ok(Some(receipt));
        }
        tx.finish(self.attempt, Outcome::Unknown).await?;
        Ok(None)
    }
}

/// G rejected the session while the paid request was in flight. Preserve
/// the terminal receipt and audit without publishing any image bytes.
pub struct RevokedImage<'a>(pub &'a ImageResult<'a>);
impl sealed::Sealed for RevokedImage<'_> {}
impl Registration for RevokedImage<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        self.0.settled(tx, true).await?.ok_or(CoreError::Conflict)?;
        Ok(())
    }
}

impl sealed::Sealed for ImageResult<'_> {}
impl Registration for ImageResult<'_> {
    type Output = String;
    async fn record(&self, tx: &mut PgWrite) -> Result<String> {
        if let Some(receipt) = self.settled(tx, false).await? {
            return Ok(receipt);
        }
        // A provider display-name change cannot invalidate a paid result.
        // Recheck the session, task, conversation and memory epoch on every save.
        let op = &self.attempt.payload_ref;
        self.links
            .authorize_image(tx, op, &self.target.bot)
            .await?;
        let task = self.links.image_task(tx, op).await?;
        if tx.image_target(task).await? != *self.target {
            return Err(CoreError::Forbidden);
        }
        let receipt = self
            .links
            .save_image(tx, op, self.model_id, self.mime, self.bytes)
            .await?;
        if receipt == Self::DISCARDED {
            return Err(CoreError::Conflict);
        }
        tx.finish(self.attempt, Outcome::Sent(&receipt)).await?;
        Ok(receipt)
    }
}

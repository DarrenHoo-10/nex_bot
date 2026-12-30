use super::*;
use crate::postgres::{
    Attempt, Decision, Outcome, PgRead,
    registration::{Registration, sealed},
};
use core_domain::{CoreError, legacy_digest::hash};
use serde_json::json;

pub enum Applied {
    Uploaded(String, String),
    Deleted,
    Referenced,
    InvalidKey,
    Corrupt {
        owner: ObjectOwner,
        id: String,
        revision: i64,
        reason: &'static str,
    },
    Retry,
    Failed,
    Unknown,
}

pub struct ObjectResult<'a>(pub &'a Attempt, pub Applied);
impl sealed::Sealed for ObjectResult<'_> {}
impl Registration for ObjectResult<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        let a = self.0;
        let result = &self.1;
        let evidence = match result {
            Applied::Uploaded(id, digest) if a.kind == PUT => json!(["uploaded", id, digest]),
            Applied::Deleted if a.kind == DELETE => json!("deleted"),
            Applied::Retry => json!("not-executed"),
            Applied::Unknown => json!("unknown"),
            _ => return Err(CoreError::Invalid),
        };
        if !matches!(a.kind.as_str(), PUT | DELETE) {
            return Err(CoreError::Invalid);
        }
        if !tx.first_attempt_result(a, false, evidence).await? {
            return Ok(());
        }
        self.apply(tx).await
    }
}

impl ObjectResult<'_> {
    /// Only local rejections and preparation failures reach this path.
    pub async fn finish_unsent(&self, tx: &mut PgWrite) -> Result<()> {
        match (&self.1, self.0.kind.as_str()) {
            (Applied::Referenced, DELETE)
            | (Applied::InvalidKey, PUT | DELETE)
            | (Applied::Corrupt { .. }, PUT)
            | (Applied::Failed, PUT)
            | (Applied::Retry, PUT | DELETE) => self.apply(tx).await,
            _ => Err(CoreError::Invalid),
        }
    }

    async fn apply(&self, tx: &mut PgWrite) -> Result<()> {
        let a = self.0;
        let result = &self.1;
        let key = &a.payload_ref;
        if a.kind == DELETE && !matches!(result, Applied::Unknown) {
            tx.release_attachment_delete(a).await?;
        }
        match result {
            Applied::Uploaded(id, digest) => {
                tx.publish_upload(id, key, digest).await?;
                tx.finish(a, Outcome::Sent("verified")).await
            }
            Applied::Deleted => {
                tx.deleted_object(key).await?;
                tx.finish(a, Outcome::Sent("deleted")).await
            }
            Applied::Failed => tx.finish(a, Outcome::Failed).await,
            Applied::InvalidKey => {
                tx.finish(a, Outcome::Failed).await?;
                if a.kind == DELETE {
                    tx.deleted_object(key).await
                } else {
                    tx.clear_upload_intent(key).await
                }
            }
            Applied::Corrupt {
                owner,
                id,
                revision,
                reason,
            } => {
                tx.finish(a, Outcome::Failed).await?;
                tx.quarantine_upload(*owner, id, key, *revision, reason)
                    .await
            }
            Applied::Referenced => {
                tx.cancel_referenced_delete(key).await?;
                tx.finish(a, Outcome::Failed).await
            }
            Applied::Retry => tx.retry_object(a).await,
            Applied::Unknown => tx.finish(a, Outcome::Unknown).await,
        }
    }
}

/// Remote bytes were verified before entering the registration loop.
/// CLI references are rechecked in this transaction under the object lock.
pub struct ObjectProbe<'a> {
    pub attempt: &'a Attempt,
    pub remote: Option<&'a str>,
    pub verified: Option<&'a str>,
    pub references: &'a dyn References<PgRead, PgWrite>,
}
impl sealed::Sealed for ObjectProbe<'_> {}
impl Registration for ObjectProbe<'_> {
    type Output = ();
    async fn record(&self, tx: &mut PgWrite) -> Result<()> {
        let a = self.attempt;
        let key = &a.payload_ref;
        let remote = self.remote;
        let verified = self.verified;
        if !tx
            .first_attempt_result(a, true, json!([remote, verified]))
            .await?
        {
            return Ok(());
        }
        if a.kind == DELETE {
            tx.release_attachment_delete(a).await?;
        }
        let decision = match (a.kind.as_str(), remote) {
            (PUT, Some(digest)) => {
                let pending = tx.object_pending(key).await?;
                if let Some(id) = pending {
                    if verified != Some(id.as_str()) {
                        return Err(CoreError::Conflict);
                    }
                    tx.publish_upload(&id, key, digest).await?;
                }
                Decision::ConfirmedSent("oss-verified")
            }
            (PUT, None) => Decision::ConfirmedNotExecuted {
                retry: tx.object_pending(key).await?.is_some(),
            },
            (DELETE, None) => {
                tx.deleted_object(key).await?;
                Decision::ConfirmedSent("oss-absent")
            }
            (DELETE, Some(_)) => {
                let used = tx.object_referenced(key).await?
                    || tx.avatar_references_attachment(key).await?
                    || self.references.cli_object(tx, key).await?;
                if used {
                    tx.cancel_referenced_delete(key).await?
                }
                Decision::ConfirmedNotExecuted { retry: !used }
            }
            _ => return Err(CoreError::Invalid),
        };
        let evidence = format!("{}:{}", hash(key), remote.unwrap_or("404"));
        tx.reconcile(&a.key, a.attempt_id, "attachments", &evidence, decision)
            .await?;
        tx.finish_probe(a).await?;

        Ok(())
    }
}

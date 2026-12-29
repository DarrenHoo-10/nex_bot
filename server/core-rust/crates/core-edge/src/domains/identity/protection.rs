//! Commit fences for G. Explicit revocations deny immediately, while
//! replacement intents leave the original session valid until PG commits.
use super::*;
pub use core_store::domains::identity::protection::ProtectionLog;
use core_store::domains::identity::protection::{Action, Protection};

impl Gateway {
    async fn account_revocations(
        &self,
        tx: &mut PgWrite,
        changes: &[Protection],
    ) -> Result<(Vec<String>, Vec<(Uuid, String)>)> {
        if !self.is_unified() || changes.is_empty() {
            return Ok(Default::default());
        }
        // Speech can outlive a refresh. Match local subscriptions by W and
        // session ID even when the digest that opened the stream has rotated.
        Ok(tx
            .new_account_revocations()
            .await?
            .into_iter()
            .map(|(event, account, session)| (event, (account, session)))
            .unzip())
    }

    pub(super) async fn commit_login(&self, tx: PgWrite, digest: &str) -> Result<()> {
        self.commit_replacement(tx, digest, None).await
    }

    pub(super) async fn commit_replacement(
        &self,
        mut tx: PgWrite,
        digest: &str,
        staged: Option<&str>,
    ) -> Result<()> {
        let log = &self.bindings.protection;
        let mut changes = Vec::new();
        for (kind, key, version) in tx.protections().await? {
            if kind != "session" {
                return Err(CoreError::Invalid);
            }
            changes.push(Protection::new(Action::SessionReplacement, key, version));
        }
        self.fault(10)?;
        let fence = tx.fence().clone();
        let (wake, sessions) = self.account_revocations(&mut tx, &changes).await?;
        let operation = if staged.is_some() { "stage" } else { "issue" };
        tx.protect_changes(log, &format!("{operation}:{digest}"), changes.clone())
            .await?;
        if tx.commit().await.is_err()
            && if let Some(previous) = staged {
                // The old digest was already live before this transaction.
                // Only its exact replacement proves that evictions committed.
                self.read()
                    .await?
                    .refresh_receipt(previous, false)
                    .await?
                    .is_none_or(|r| r.replacement != digest)
            } else if self.network.unified {
                self.read()
                    .await?
                    .lookup_account_session_by_digest(digest)
                    .await?
                    .is_none()
            } else {
                self.read()
                    .await?
                    .primary(Some(digest), None)
                    .await?
                    .is_none()
            }
        {
            return Err(CoreError::Busy);
        }
        for change in changes {
            log.confirm_replacement(&change.object)?;
        }
        if !sessions.is_empty() {
            self.speech.revoke(&[], &sessions);
        }
        self.wake_revocations(&fence, wake).await;
        Ok(())
    }
    pub(super) async fn protected_commit(&self, tx: PgWrite) -> Result<()> {
        self.protected_commit_as(tx, &Uuid::new_v4().to_string())
            .await
    }
    pub(super) async fn protected_commit_as(&self, mut tx: PgWrite, operation: &str) -> Result<()> {
        let log = &self.bindings.protection;
        self.fault(10)?;
        let changes = tx
            .protections()
            .await?
            .into_iter()
            .map(|(action, object, version)| {
                let action = match action.as_str() {
                    "session" => Action::Session,
                    "isolate" => Action::Isolate,
                    "deleted" => Action::Deleted,
                    _ => return Err(CoreError::Invalid),
                };
                Ok(Protection::new(action, object, version))
            })
            .collect::<Result<Vec<_>>>()?;
        let fence = tx.fence().clone();
        let (wake, sessions) = if self.is_unified() {
            self.account_revocations(&mut tx, &changes).await?
        } else {
            (
                Vec::new(),
                self.speech.revocations(&mut tx, &changes).await?,
            )
        };
        tx.protect_changes(log, operation, changes.clone()).await?;
        // The durable denial applies even if the commit acknowledgement
        // is lost. Close both legs without waiting for Node delivery.
        self.speech.revoke(&changes, &sessions);
        self.fault(11)?;
        tx.commit().await?;
        self.wake_revocations(&fence, wake).await;
        self.fault(12)
    }
}

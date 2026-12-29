//! Commit fences for G. Explicit revocations deny immediately, while
//! replacement intents leave the original session valid until PG commits.
use super::*;
pub use core_store::domains::identity::protection::ProtectionLog;
use core_store::domains::identity::protection::{Action, Protection};

impl Gateway {
    pub(super) async fn commit_login(&self, mut tx: PgWrite, digest: &str) -> Result<()> {
        let log = &self.bindings.protection;
        let mut changes = Vec::new();
        for (kind, key, version) in tx.protections().await? {
            if kind != "session" {
                return Err(CoreError::Invalid);
            }
            changes.push(Protection::new(Action::SessionReplacement, key, version));
        }
        self.fault(10)?;
        tx.protect_changes(log, &format!("issue:{digest}"), changes.clone())
            .await?;
        if tx.commit().await.is_err()
            && if self.network.unified {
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
        let sessions = self.speech.revocations(&mut tx, &changes).await?;
        tx.protect_changes(log, operation, changes.clone()).await?;
        // The durable denial applies even if the commit acknowledgement
        // is lost. Close both legs without waiting for Node delivery.
        self.speech.revoke(&changes, &sessions);
        self.fault(11)?;
        tx.commit().await?;
        self.fault(12)
    }
}

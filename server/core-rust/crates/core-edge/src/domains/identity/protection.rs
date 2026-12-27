//! Commit fences for G. Explicit revocations deny immediately, while
//! replacement intents leave the original session valid until PG commits.
use super::*;
pub use core_store::domains::identity::protection::ProtectionLog;
use core_store::domains::identity::protection::{Action, Protection};

impl Gateway {
    async fn speech_revocations(
        &self,
        tx: &mut PgWrite,
        changes: &[Protection],
    ) -> Result<Vec<(Uuid, Option<String>)>> {
        let mut targets = vec![];
        for change in changes {
            if matches!(change.action, Action::Isolate | Action::Deleted) {
                targets.push((
                    Uuid::parse_str(&change.object).map_err(|_| CoreError::Internal)?,
                    None,
                ));
            }
        }
        if changes
            .iter()
            .any(|c| matches!(c.action, Action::Session | Action::SessionReplacement))
        {
            for (kind, id) in tx.pending_session_revocations().await? {
                if kind == "revoked" {
                    targets.push((self.ctx.wid(), Some(id)));
                } else {
                    let (wid, session, _): (Uuid, String, u64) =
                        serde_json::from_str(&id).map_err(|_| CoreError::Internal)?;
                    targets.push((wid, Some(session)));
                }
            }
        }
        Ok(targets)
    }

    fn cancel_speech(&self, targets: Vec<(Uuid, Option<String>)>) {
        for (wid, session) in targets {
            match session {
                Some(id) => self.speech.revoke(wid, &id),
                None => self.speech.revoke_workspace(wid),
            }
        }
    }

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
        let revoke = self.speech_revocations(&mut tx, &changes).await?;
        tx.protect_changes(log, &format!("issue:{digest}"), changes.clone())
            .await?;
        if tx.commit().await.is_err()
            && self
                .read()
                .await?
                .primary(Some(digest), None)
                .await?
                .is_none()
        {
            return Err(CoreError::Busy);
        }
        self.cancel_speech(revoke);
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
        let revoke = self.speech_revocations(&mut tx, &changes).await?;
        tx.protect_changes(log, operation, changes).await?;
        self.fault(11)?;
        tx.commit().await?;
        self.cancel_speech(revoke);
        self.fault(12)
    }
}

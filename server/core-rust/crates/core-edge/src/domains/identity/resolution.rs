use super::*;

/// Installed only on G. Implementations may query an authoritative receipt;
/// lack of a response (including a normal session lookup) is never evidence.
pub trait DeletionChecks: Send + Sync {
    fn lookup<'a>(
        &'a self,
        target: Uuid,
        operation: Uuid,
        call: &'a Call,
    ) -> Pending<'a, Option<DeletionReceipt>>;
}
pub struct DeletionReceipt {
    pub target: Uuid,
    pub operation: Uuid,
    pub reference: String,
    pub deleted: bool,
}
pub struct DeletionVerifier(pub Arc<dyn DeletionChecks>);

impl Gateway {
    // Run only when the operation was never dispatched. Use a new short
    // deadline so cancellation of the original request cannot prevent cleanup.
    pub(super) async fn unsent(&self, id: &str, claim: Option<&PendingLogin>) -> Result<()> {
        let cleanup = Call {
            cancel: tokio_util::sync::CancellationToken::new(),
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(3),
        };
        let mut tx = self.write(&cleanup).await?;
        tx.cancel_unsent(id, claim).await?;
        tx.commit().await?;
        Ok(())
    }
    pub(super) async fn check_deletion(
        &self,
        checks: &dyn DeletionChecks,
        call: &Call,
    ) -> Result<()> {
        let mut tx = self.write(call).await?;
        if call.cancel.is_cancelled() {
            return Ok(());
        }
        let next = tx.next_deletion_probe().await?;
        if call.cancel.is_cancelled() {
            return Ok(());
        }
        tx.commit().await?;
        let Some((id, wid)) = next else { return Ok(()) };
        // The committed reservation consumes a probe. Drain that read-only
        // lookup even if shutdown races the commit, without starting a new
        // isolation command. Keep the original three-second deadline.
        #[cfg(test)]
        if self.fault(20).is_err() {
            call.cancel.cancel();
        }
        let pending = Call {
            deadline: call.deadline,
            cancel: tokio_util::sync::CancellationToken::new(),
        };
        let Some(receipt) = checks.lookup(wid, id, &pending).await? else {
            return Ok(());
        };
        if receipt.operation != id || receipt.target != wid || receipt.reference.trim().is_empty() {
            return Err(CoreError::Busy);
        }
        if receipt.deleted {
            self.reconcile_deleted(wid, id, &receipt.reference, &pending)
                .await
        } else if call.cancel.is_cancelled() {
            // Releasing an isolation would require another Node command.
            Ok(())
        } else {
            self.reconcile_not_deleted(wid, id, &receipt.reference, call)
                .await
        }
    }

    /// Trusted controller API, never mounted as a user endpoint. No second
    /// deletion request is issued. The audit hash and tombstone commit together.
    pub async fn reconcile_deleted(
        &self,
        wid: Uuid,
        id: Uuid,
        evidence: &str,
        call: &Call,
    ) -> Result<()> {
        let _guard = self
            .exchange_lock(&format!("delete:{wid}"))
            .await
            .try_lock_owned()
            .map_err(|_| CoreError::Busy)?;
        if self.is_unified() {
            if wid.is_nil() || wid == self.ctx.wid() || wid == self.network.primary {
                return Err(CoreError::Forbidden);
            }
            let mut tx = self.write(call).await?;
            let streams = tx
                .confirm_account_deleted(id, wid, self.network.primary, evidence)
                .await?;
            self.protected_commit_as(tx, &id.to_string()).await?;
            self.speech.isolate(wid);
            if let Some(node) = &self.passthrough {
                node.disconnect_digests(streams.devices, streams.sessions);
            }
            if let Some(workspace_admin) = &self.workspace_admin {
                let stop = Call {
                    cancel: tokio_util::sync::CancellationToken::new(),
                    deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(5),
                };
                let _ = workspace_admin.deactivate(wid, &stop).await;
            }
            return Ok(());
        }
        self.allow_legacy(wid).await?;
        let mut tx = self.write(call).await?;
        let fence = tx.fence().clone();
        tx.lock_owner().await?;
        tx.confirm_deleted(id, wid, evidence).await?;
        self.protected_commit_as(tx, &id.to_string()).await?;
        self.release_wecom_after_delete(wid, id, &fence).await;
        Ok(())
    }
}

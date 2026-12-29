use super::*;
use core_wire::domains::identity::Upstream;
use std::collections::BTreeSet;

impl PgWrite {
    // Account route -> session -> receipt is also the order used by login
    // eviction. A revoke cannot leave behind a freshly staged replacement.
    pub async fn lock_account_session(&mut self, account: Uuid, session: &Session) -> Result<()> {
        let route = self
            .locked_account(account)
            .await?
            .ok_or(CoreError::Unauthorized)?;
        match route.state {
            AccountRouteState::Active => {}
            AccountRouteState::Draining => return Err(CoreError::Busy),
            AccountRouteState::Disabled => return Err(CoreError::Forbidden),
        }
        sqlx::query(
            "SELECT id FROM control.account_sessions
             WHERE wid=$1 AND account_wid=$2 AND id=$3 FOR UPDATE",
        )
        .bind(self.unified_wid()?)
        .bind(account)
        .bind(&session.id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Unauthorized)?;
        Ok(())
    }

    pub async fn stage_account_refresh(
        &mut self,
        receipt: &Receipt,
        online: &BTreeSet<String>,
        upstream: &Upstream,
        vault: &Vault,
    ) -> Result<()> {
        let account = receipt.target;
        self.lock_account_session(account, &receipt.session).await?;
        let live = self
            .lookup_account_session_by_id(account, &receipt.session)
            .await?
            .ok_or_else(expired)?;
        if live.active.digest != receipt.previous
            || live.active.subject != upstream.subject
            || receipt.expires <= now()
            || receipt.expires > upstream.expires_at
            || receipt.previous == receipt.replacement
            || !valid_digest(&receipt.replacement)
            || self.revoked_digest(&receipt.replacement).await?
        {
            return Err(expired());
        }
        self.limit_account_clients(account, &receipt.session.id, None, online, upstream, vault)
            .await?;
        self.touch_account_session_seen(account, &receipt.session.id)
            .await?;
        self.stage_receipt(receipt).await
    }

    /// The first use of the replacement proves delivery. It can arrive after
    /// the old expiry, but never after logout or another version change.
    pub async fn promote_account_refresh(&mut self, receipt: &Receipt) -> Result<bool> {
        let account = receipt.target;
        self.lock_account_session(account, &receipt.session).await?;
        let consumed = sqlx::query(
            "DELETE FROM control.refresh_receipt WHERE wid=$1 AND target_wid=$2 AND session_id=$3
               AND version=$4 AND previous=$5 AND replacement=$6 AND expires=$7 AND expires>$8",
        )
        .bind(self.unified_wid()?)
        .bind(account)
        .bind(&receipt.session.id)
        .bind(i64::try_from(receipt.session.version).map_err(|_| CoreError::Invalid)?)
        .bind(&receipt.previous)
        .bind(&receipt.replacement)
        .bind(receipt.expires)
        .bind(now())
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if consumed == 0 {
            // Concurrent first uses recheck the exact new digest and version.
            return Ok(false);
        }
        let at = now();
        let updated = sqlx::query(
            "UPDATE control.account_sessions SET token_hash=$6,version=version+1,expires_at=$7,
                 status_checked_at=$8, last_seen_at=CASE WHEN client_name IS NOT NULL THEN $8 END
             WHERE wid=$1 AND account_wid=$2 AND id=$3 AND version=$4 AND token_hash=$5
               AND protocol='native-v1' AND revoked_at IS NULL AND $7>$8
               AND NOT EXISTS(SELECT FROM control.revocation WHERE wid=$1 AND kind='session'
                 AND digest=decode($5,'hex'))",
        )
        .bind(self.unified_wid()?)
        .bind(account)
        .bind(&receipt.session.id)
        .bind(i64::try_from(receipt.session.version).map_err(|_| CoreError::Invalid)?)
        .bind(&receipt.previous)
        .bind(&receipt.replacement)
        .bind(receipt.expires)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if updated != 1
            || self
                .lookup_account_session_by_digest(&receipt.replacement)
                .await?
                .is_none()
        {
            return Err(CoreError::Unauthorized);
        }
        self.block_credential(&receipt.previous, receipt.session.version)
            .await?;
        self.queue_account_change(account, "rotated", &receipt.session.id)
            .await?;
        Ok(true)
    }
}

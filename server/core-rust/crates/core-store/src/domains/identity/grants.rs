//! A registration has no browser challenge that can resume an uncertain
//! grant. Reserve its cleanup before contacting N. Issuance and cleanup
//! compete for one row, so even a lost commit reply cannot authorize both.
use super::*;
use core_wire::domains::identity::Upstream;

impl<M: Send> PgTx<M> {
    /// An interactive retry may only address the original workspace.
    pub async fn matches_pending_grant(&mut self, grant: &str, target: Uuid) -> Result<bool> {
        let reference = serde_json::to_string(&(target, grant)).map_err(|_| CoreError::Invalid)?;
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.identity_effect
            WHERE wid=$1 AND id=$2 AND kind='grant_pending' AND state='ready' AND ref=$3)",
        )
        .bind(self.context().wid())
        .bind(format!("grant_logout:{grant}"))
        .bind(reference)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
}

impl PgWrite {
    pub async fn reserve_auto_grant(
        &mut self,
        grant: &str,
        target: Uuid,
        upstream: &Upstream,
        vault: &Vault,
    ) -> Result<()> {
        self.reserve_grant(grant, target, upstream, vault, false)
            .await
    }

    // A browser retry may still collect this exact receipt. Keep its
    // cancellation out of the delivery queue until the challenge ends.
    pub(super) async fn reserve_grant(
        &mut self,
        grant: &str,
        target: Uuid,
        upstream: &Upstream,
        vault: &Vault,
        interactive: bool,
    ) -> Result<()> {
        let wid = self.context().wid();
        let reference = serde_json::to_string(&(target, grant)).map_err(|_| CoreError::Invalid)?;
        let at = now();
        sqlx::query("INSERT INTO control.identity_secrets(wid,id,ciphertext) VALUES($1,$2,$3)")
            .bind(wid)
            .bind(format!("identity-session:grant:{grant}"))
            .bind(vault.seal(upstream)?)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        // The two-minute crash fallback applies only to automatic login.
        sqlx::query("INSERT INTO control.identity_effect(wid,id,kind,ref,state,updated_at,due_ms,valid_until,paused)
              VALUES($1,$2,$3,$4,'ready',$5,$6,$7,$8)")
            .bind(wid).bind(format!("grant_logout:{grant}"))
            .bind(if interactive { "grant_pending" } else { "legacy_logout" }).bind(reference)
            .bind(at).bind(at+120_000).bind(upstream.expires_at).bind(interactive)
            .execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }

    pub(super) async fn retire_interactive_grant(&mut self, grant: &str) -> Result<bool> {
        let changed = sqlx::query("UPDATE control.identity_effect SET kind='legacy_logout',paused=false,
            due_ms=0,updated_at=$3 WHERE wid=$1 AND id=$2 AND kind='grant_pending' AND state='ready'")
            .bind(self.context().wid()).bind(format!("grant_logout:{grant}")).bind(now())
            .execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if changed == 1 {
            self.release_auto_grant(grant).await?;
        }
        Ok(changed == 1)
    }

    pub async fn disarm_grant_cleanup(&mut self, grant: &str) -> Result<()> {
        if !self
            .withdraw_grant_cleanup(grant, "grant_delivered")
            .await?
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }

    pub(super) async fn withdraw_grant_cleanup(
        &mut self,
        grant: &str,
        reason: &str,
    ) -> Result<bool> {
        let wid = self.context().wid();
        let n = sqlx::query(
            "UPDATE control.identity_effect SET state='closed',resolution=$3,updated_at=$4,paused=false
            WHERE wid=$1 AND id=$2 AND state='ready' AND dispatch_id IS NULL",
        )
        .bind(wid)
        .bind(format!("grant_logout:{grant}"))
        .bind(reason)
        .bind(now())
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if n == 1 {
            self.drop_grant_secret(grant).await?;
        }
        Ok(n == 1)
    }

    pub(super) async fn drop_grant_secret(&mut self, grant: &str) -> Result<()> {
        sqlx::query("DELETE FROM control.identity_secrets WHERE wid=$1 AND id=$2")
            .bind(self.context().wid())
            .bind(format!("identity-session:grant:{grant}"))
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub(super) async fn release_auto_grant(&mut self, grant: &str) -> Result<()> {
        let wid = self.context().wid();
        sqlx::query(
            "UPDATE control.identity_effect SET due_ms=0
            WHERE wid=$1 AND id=$2 AND state='ready' AND dispatch_id IS NULL",
        )
        .bind(wid)
        .bind(format!("grant_logout:{grant}"))
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "UPDATE control.identity_effect SET state='unknown',updated_at=$3
            WHERE wid=$1 AND kind='accept' AND ref=$2 AND state='sending'",
        )
        .bind(wid)
        .bind(grant)
        .bind(now())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.notify_on_commit("identity.maintenance");
        Ok(())
    }

    // Called in the same receipt transaction that records the signed
    // command's result. No upstream logout before N has fenced the grant.
    pub(super) async fn settle_auto_grant(&mut self, id: &str) -> Result<()> {
        let Some(grant) = id.strip_prefix("grant_logout:") else {
            return Ok(());
        };
        let wid = self.context().wid();
        let at = now();
        sqlx::query("UPDATE control.identity_effect SET state='closed',resolution='grant_retired',updated_at=$3
            WHERE wid=$1 AND state IN ('unknown','sending') AND
              ((kind='accept' AND ref=$2) OR (kind='register_login' AND id=$2))")
            .bind(wid).bind(grant).bind(at).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query(
            "INSERT INTO control.identity_effect(wid,id,kind,ref,state,updated_at,valid_until)
            SELECT wid,'register_revoke:'||$3,'register_revoke',$3,'ready',$4,valid_until
              FROM control.identity_effect WHERE wid=$1 AND id=$2 AND state='done'
            ON CONFLICT DO NOTHING",
        )
        .bind(wid)
        .bind(id)
        .bind(grant)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.notify_on_commit("identity.maintenance");
        Ok(())
    }
}

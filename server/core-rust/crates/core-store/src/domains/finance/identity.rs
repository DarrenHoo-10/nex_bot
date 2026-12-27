//! Internal callbacks are workspace-bound. Only a finance exchange can
//! authorize a finance callback or revoke one of its own local sessions.
use super::*;
use core_domain::{access::Session, domains::identity::Vault};
impl PgRead {
    pub async fn finance_callback(&mut self, id: &str, version: u64) -> Result<()> {
        if version == 0 {
            one!(
                self,
                "SELECT to_jsonb(true) FROM control.finance_exchange
                WHERE wid=$1 AND session_id=$2 AND state='sending' AND created_at>$3",
                id,
                now() - 120_000
            )
            .ok_or(CoreError::Unauthorized)?;
        } else {
            let token = self
                .finance_digest(&Session {
                    id: id.into(),
                    version,
                })
                .await?;
            let row = self.finance_local(&token).await?;
            if row["id"] != id || row["version"] != version {
                return Err(CoreError::Unauthorized);
            }
        }
        Ok(())
    }
    /// Read G's exchange and owner login in one snapshot. The W task has
    /// no native session projection and must not be promoted to one.
    pub async fn finance_delegation(
        &mut self,
        primary: Uuid,
        id: &str,
        issuer: &str,
        subject: &str,
    ) -> Result<(String, u64)> {
        self.finance_active(primary, Some(id), issuer, subject)
            .await?;
        let digest: String = sqlx::query_scalar(
            "SELECT s.token_hash FROM control.user_sessions s
             JOIN control.finance_exchange x ON (x.wid,x.session_id)=(s.wid,s.id)
             WHERE s.wid=$1 AND s.id=$2 AND s.id<>'desktop-owner'
               AND s.protocol='local' AND s.revocation_mode='local'
               AND s.external_identity_id IS NULL AND x.state='sent'",
        )
        .bind(self.context().wid())
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Unauthorized)?;
        let local = self.finance_local(&digest).await?;
        if local["id"] != id || local["issuer"] != issuer || local["subject"] != subject {
            return Err(CoreError::Unauthorized);
        }
        let version = local["version"]
            .as_u64()
            .filter(|n| *n > 0)
            .ok_or(CoreError::Unauthorized)?;
        Ok((digest, version))
    }
    pub async fn finance_active(
        &mut self,
        primary: Uuid,
        id: Option<&str>,
        issuer: &str,
        subject: &str,
    ) -> Result<()> {
        if self.session_owner(issuer, subject, primary).await? != primary {
            return Err(CoreError::Forbidden);
        }
        let valid=one!(self,"SELECT to_jsonb(true) FROM control.memberships m
             JOIN control.users u ON (u.wid,u.id)=(m.wid,m.user_id)
             JOIN control.workspaces w ON (w.wid,w.id,w.owner_user_id)=(m.wid,m.workspace_id,m.user_id)
             JOIN control.identity_provider p ON p.wid=m.wid AND p.connected AND p.id=1
             JOIN control.external_identities e ON (e.wid,e.id,e.user_id)=(p.wid,p.external_identity_id,m.user_id)
             WHERE m.wid=$1 AND m.workspace_id='personal' AND m.user_id='local-owner' AND m.status='active'
             AND u.status='active' AND w.status='active' AND e.status='active' AND e.issuer=$2 AND e.subject=$3
             AND ($4::text IS NULL OR EXISTS(SELECT FROM control.user_sessions s
                 WHERE (s.wid,s.workspace_id,s.user_id)=(m.wid,m.workspace_id,m.user_id)
                 AND s.id=$4 AND s.revoked_at IS NULL AND s.expires_at>$5
                 AND ((s.protocol='native-v1' AND s.external_identity_id=e.id) OR s.protocol='local')
                 AND NOT EXISTS(SELECT FROM control.revocation r WHERE r.wid=s.wid AND r.kind='session'
                   AND r.digest=decode(s.token_hash,'hex'))))",issuer,subject,id,now());
        valid.map(|_| ()).ok_or(CoreError::Unauthorized)
    }
}
impl PgWrite {
    pub async fn finance_revoke_local(&mut self, id: &str, vault: &Vault) -> Result<()> {
        self.lock_owner().await?;
        one!(
            self,
            "SELECT to_jsonb(true) FROM control.user_sessions s WHERE s.wid=$1 AND s.id=$2
          AND s.workspace_id='personal' AND s.user_id='local-owner'
          AND s.protocol='local' AND s.revocation_mode='local' AND s.external_identity_id IS NULL
          AND s.id<>'desktop-owner' AND EXISTS(SELECT FROM control.finance_exchange f
          WHERE f.wid=s.wid AND f.session_id=s.id AND f.state='sent') FOR UPDATE",
            id
        )
        .ok_or(CoreError::Forbidden)?;
        self.revoke_session(id, false, None, vault).await
    }
}

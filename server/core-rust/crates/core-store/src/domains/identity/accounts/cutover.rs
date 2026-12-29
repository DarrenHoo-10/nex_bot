//! A running G is the only holder of the edge write lease. Apply the entire
//! frozen projection under that lease, including removal of stale stage rows.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize)]
pub struct Projection {
    pub issuer: String,
    pub subject: String,
    pub email_sha256: Option<String>,
    pub sessions: Vec<FrozenSession>,
    pub resources: Vec<FrozenResource>,
}
#[derive(Serialize, Deserialize)]
pub struct FrozenSession {
    pub id: String,
    pub workspace_id: String,
    pub user_id: String,
    pub token_hash: String,
    pub protocol: String,
    pub external_identity_id: Option<String>,
    pub upstream_session_ref: Option<String>,
    pub revocation_mode: String,
    pub status_checked_at: Option<i64>,
    pub created_at: i64,
    pub expires_at: i64,
    pub version: i64,
    pub ciphertext: Option<String>,
    pub client: Option<FrozenClient>,
}
#[derive(Serialize, Deserialize)]
pub struct FrozenClient {
    pub name: String,
    pub last_seen_at: i64,
    pub client_instance_hash: Option<String>,
}
#[derive(Serialize, Deserialize)]
pub struct FrozenResource {
    pub kind: String,
    pub digest: Vec<u8>,
    pub principal: String,
    pub expires_at: i64,
}

impl PgWrite {
    pub(super) async fn locked_account(&mut self, account: Uuid) -> Result<Option<AccountRoute>> {
        sqlx::query(
            "SELECT * FROM control.account_route WHERE wid=$1 AND account_wid=$2 FOR UPDATE",
        )
        .bind(self.unified_wid()?)
        .bind(account)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .map(super::account)
        .transpose()
    }
    pub async fn project_draining_account(
        &mut self,
        account: Uuid,
        p: &Projection,
        stage: bool,
    ) -> Result<AccountRoute> {
        let wid = self.unified_wid()?;
        match self.locked_account(account).await? {
            Some(a)
                if a.state == AccountRouteState::Draining
                    && a.route_epoch == 1
                    && a.issuer == p.issuer
                    && a.subject == p.subject => {}
            None if stage => {}
            _ => return Err(CoreError::Conflict),
        }
        let route = self
            .upsert_account_route(&UpsertAccountRoute {
                issuer: &p.issuer,
                subject: &p.subject,
                account_wid: account,
                state: AccountRouteState::Draining,
                email_sha256: p.email_sha256.as_deref(),
            })
            .await?;
        // No live G session can be issued in the initial draining epoch.
        // Replace that provisional set. Never delete a revocation tombstone.
        sqlx::query("DELETE FROM control.account_sessions WHERE wid=$1 AND account_wid=$2 AND revoked_at IS NULL")
            .bind(wid).bind(account).execute(self.connection()).await.map_err(db_error)?;
        for s in &p.sessions {
            self.import_account_session(
                account,
                ImportedAccountSession {
                    issuer: &p.issuer,
                    subject: &p.subject,
                    session_id: &s.id,
                    token_hash: &s.token_hash,
                    workspace_id: &s.workspace_id,
                    user_id: &s.user_id,
                    protocol: &s.protocol,
                    external_identity_id: s.external_identity_id.as_deref(),
                    upstream_session_ref: s.upstream_session_ref.as_deref(),
                    revocation_mode: &s.revocation_mode,
                    status_checked_at: s.status_checked_at,
                    created_at: s.created_at,
                    expires_at: s.expires_at,
                    revoked_at: None,
                    version: s.version,
                    ciphertext: s.ciphertext.as_deref(),
                    client: s.client.as_ref().map(|c| AccountClient {
                        name: &c.name,
                        last_seen_at: c.last_seen_at,
                        client_instance_hash: c.client_instance_hash.as_deref(),
                    }),
                },
            )
            .await?;
        }
        let rows = sqlx::query(
            "SELECT kind,digest,principal,(extract(epoch FROM expires_at)*1000)::bigint AS expiry
            FROM control.route JOIN control.resource_route USING(wid,kind,digest)
            WHERE wid=$1 AND target_wid=$2 AND target='W' AND revoked_at IS NULL FOR UPDATE",
        )
        .bind(wid)
        .bind(account)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        let mut old = BTreeMap::<(String, Vec<u8>), (String, i64)>::new();
        for row in rows {
            old.insert(
                (
                    row.try_get("kind").map_err(db_error)?,
                    row.try_get("digest").map_err(db_error)?,
                ),
                (
                    row.try_get("principal").map_err(db_error)?,
                    row.try_get("expiry").map_err(db_error)?,
                ),
            );
        }
        for r in &p.resources {
            if let Some((owner, expiry)) = old.remove(&(r.kind.clone(), r.digest.clone()))
                && owner == r.principal
                && expiry == r.expires_at
            {
                continue;
            }
            self.upsert_account_resource_route(
                account,
                &r.kind,
                &r.digest,
                &r.principal,
                r.expires_at,
            )
            .await?;
        }
        // Keep stale device digests for disconnect-ws, but never route them.
        for ((kind, digest), _) in old {
            sqlx::query("UPDATE control.route SET expires_at=clock_timestamp() WHERE wid=$1 AND target_wid=$2
                AND kind=$3 AND digest=$4 AND expires_at>clock_timestamp()")
                .bind(wid).bind(account).bind(kind).bind(digest).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(route)
    }

    /// Called only after W acknowledged deactivation. A late withdrawal must
    /// never erase a binding which became active while the caller was waiting.
    pub async fn withdraw_draining_account(&mut self, account: Uuid, epoch: i64) -> Result<()> {
        let wid = self.unified_wid()?;
        let route = self
            .locked_account(account)
            .await?
            .ok_or(CoreError::NotFound)?;
        if route.state != AccountRouteState::Draining || route.route_epoch != epoch {
            return Err(CoreError::Conflict);
        }
        for sql in [
            "DELETE FROM control.refresh_receipt r WHERE wid=$1 AND target_wid=$2
                 AND EXISTS(SELECT FROM control.account_sessions s WHERE s.wid=r.wid AND s.account_wid=r.target_wid
                   AND s.id=r.session_id AND s.token_hash=r.previous AND s.version=r.version)",
            "DELETE FROM control.route r WHERE wid=$1 AND target_wid=$2 AND target='W'
                AND EXISTS(SELECT FROM control.resource_route l WHERE (l.wid,l.kind,l.digest)=(r.wid,r.kind,r.digest))",
            "DELETE FROM control.account_sessions WHERE wid=$1 AND account_wid=$2",
            "DELETE FROM control.account_route WHERE wid=$1 AND account_wid=$2"
        ]{
            sqlx::query(sql).bind(wid).bind(account).execute(self.connection()).await.map_err(db_error)?;
        }
        Ok(())
    }
}

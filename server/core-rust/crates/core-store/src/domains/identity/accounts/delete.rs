//! Unified Mode per-account deletion transactions.
//! Never deletes the primary account or touches any sibling account's rows.
use super::*;

pub struct AccountDeleteStreams {
    pub devices: Vec<String>,
    pub sessions: Vec<String>,
}

impl PgWrite {
    fn guard_deletable_account(&self, account_wid: Uuid, primary: Uuid) -> Result<Uuid> {
        let edge_wid = self.unified_wid()?;
        if account_wid.is_nil() || account_wid == primary || account_wid == edge_wid {
            return Err(CoreError::Forbidden);
        }
        Ok(edge_wid)
    }

    /// Phase 1 (drain + reserve): serialize per-account deletion, verify the
    /// account is non-primary, active, unblocked and owned by `(issuer, subject)`
    /// with a live `session`, flip `account_route` to `'draining'`, and record
    /// the exclusive `kind='delete'` effect before W deactivation.
    pub async fn prepare_account_delete(
        &mut self,
        id: Uuid,
        account_wid: Uuid,
        primary: Uuid,
        issuer: &str,
        subject: &str,
        session: &Session,
    ) -> Result<AccountDeleteStreams> {
        let _edge_wid = self.guard_deletable_account(account_wid, primary)?;
        let route = self
            .locked_account(account_wid)
            .await?
            .ok_or(CoreError::Unauthorized)?;
        if route.issuer != issuer || route.subject != subject {
            return Err(CoreError::Forbidden);
        }
        if self.account_subject_deleted(issuer, subject).await? {
            return Err(error(410, "该账号已注销，请重新注册"));
        }
        self.require_available(account_wid).await?;
        match route.state {
            AccountRouteState::Active => {}
            AccountRouteState::Draining => return Err(CoreError::Busy),
            AccountRouteState::Disabled => return Err(CoreError::Forbidden),
        }
        let live = self
            .lookup_account_session_by_id(account_wid, session)
            .await?
            .ok_or(CoreError::Unauthorized)?;
        if live.active.issuer != issuer || live.active.subject != subject {
            return Err(CoreError::Busy);
        }
        let devices = self
            .list_account_resource_digests(account_wid, "device")
            .await?;
        let sessions = self.list_account_session_digests(account_wid).await?;
        self.set_account_route_state(account_wid, AccountRouteState::Draining)
            .await?;
        self.start_identity_effect(&id.to_string(), "delete", &account_wid.to_string())
            .await?;
        Ok(AccountDeleteStreams { devices, sessions })
    }

    /// Roll back a pre-dispatch drain (e.g., when W `deactivate` failed or the
    /// call was cancelled before contacting the upstream provider) so the user
    /// can safely retry with the same session.
    pub async fn abort_account_delete(
        &mut self,
        id: Uuid,
        account_wid: Uuid,
        primary: Uuid,
    ) -> Result<()> {
        let _edge_wid = self.guard_deletable_account(account_wid, primary)?;
        let Some(route) = self.locked_account(account_wid).await? else {
            return Ok(());
        };
        self.cancel_unsent(&id.to_string(), None).await?;
        if route.state == AccountRouteState::Draining
            && !self
                .account_subject_deleted(&route.issuer, &route.subject)
                .await?
            && self.require_available(account_wid).await.is_ok()
        {
            self.set_account_route_state(account_wid, AccountRouteState::Active)
                .await?;
        }
        Ok(())
    }

    /// Persist a durable retryable restore intent after a rejected or aborted
    /// deletion whose W slot was already deactivated. `identity.maintenance`
    /// retries `workspace_admin.activate` until the old PG lease expires and
    /// restores the route from `'draining'` back to `'active'`.
    pub async fn queue_account_restore(
        &mut self,
        id: Uuid,
        account_wid: Uuid,
        primary: Uuid,
    ) -> Result<()> {
        let edge_wid = self.guard_deletable_account(account_wid, primary)?;
        let Some(route) = self.locked_account(account_wid).await? else {
            return Ok(());
        };
        if route.state != AccountRouteState::Draining
            || self
                .account_subject_deleted(&route.issuer, &route.subject)
                .await?
        {
            return Ok(());
        }
        self.require_available(account_wid).await?;
        let at = now();
        sqlx::query(
            "INSERT INTO control.identity_effect
               (wid, id, kind, ref, state, updated_at, due_ms)
             VALUES ($1, $2, 'account_restore', $3, 'ready', $4, $4)
             ON CONFLICT DO NOTHING",
        )
        .bind(edge_wid)
        .bind(format!("account_restore:{id}"))
        .bind(account_wid.to_string())
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.notify_on_commit("identity.maintenance");
        Ok(())
    }

    /// Reserve one due account-restore retry for `identity.maintenance`.
    /// Bumps `due_ms` by 2s while keeping `state='ready'` so a lease-expiry
    /// wait (~15s) or process crash never leaves the account stuck in draining.
    pub async fn next_account_restore(&mut self) -> Result<Option<(Uuid, Uuid)>> {
        let edge_wid = self.unified_wid()?;
        let at = now();
        let row: Option<(String, String)> = sqlx::query_as(
            "WITH picked AS (
               SELECT id FROM control.identity_effect
               WHERE wid=$1 AND kind='account_restore' AND state='ready'
                 AND NOT paused AND due_ms<=$2
               ORDER BY due_ms, queue_no LIMIT 1 FOR UPDATE SKIP LOCKED
             )
             UPDATE control.identity_effect e
             SET attempts=e.attempts+1, updated_at=$2, due_ms=$2+2000
             FROM picked
             WHERE e.wid=$1 AND e.id=picked.id
             RETURNING e.id, e.ref",
        )
        .bind(edge_wid)
        .bind(at)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((effect_id, target)) = row else {
            return Ok(None);
        };
        let parsed = effect_id
            .strip_prefix("account_restore:")
            .and_then(|raw| Uuid::parse_str(raw).ok())
            .zip(Uuid::parse_str(&target).ok());
        let Some((id, account_wid)) = parsed else {
            sqlx::query(
                "UPDATE control.identity_effect SET paused=true, updated_at=$3
                 WHERE wid=$1 AND id=$2",
            )
            .bind(edge_wid)
            .bind(&effect_id)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            return Ok(None);
        };
        let retire = match self.locked_account(account_wid).await? {
            None => true,
            Some(route) => {
                route.state != AccountRouteState::Draining
                    || self
                        .account_subject_deleted(&route.issuer, &route.subject)
                        .await?
            }
        };
        if retire {
            sqlx::query(
                "UPDATE control.identity_effect
                 SET state='done', resolution='already_settled', updated_at=$3
                 WHERE wid=$1 AND id=$2 AND kind='account_restore' AND state='ready'",
            )
            .bind(edge_wid)
            .bind(&effect_id)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            return Ok(None);
        }
        Ok(Some((id, account_wid)))
    }

    /// Complete a pending account restore once W has been reactivated: flip
    /// `account_route` from `'draining'` back to `'active'` and close the
    /// durable `account_restore` effect.
    pub async fn complete_account_restore(
        &mut self,
        id: Uuid,
        account_wid: Uuid,
        primary: Uuid,
    ) -> Result<()> {
        let edge_wid = self.guard_deletable_account(account_wid, primary)?;
        let Some(route) = self.locked_account(account_wid).await? else {
            return Ok(());
        };
        self.require_available(account_wid).await?;
        if route.state == AccountRouteState::Draining
            && !self
                .account_subject_deleted(&route.issuer, &route.subject)
                .await?
        {
            self.set_account_route_state(account_wid, AccountRouteState::Active)
                .await?;
        }
        sqlx::query(
            "UPDATE control.identity_effect
             SET state='done', resolution='restored', updated_at=$3
             WHERE wid=$1 AND id=$2 AND kind='account_restore' AND state='ready'",
        )
        .bind(edge_wid)
        .bind(format!("account_restore:{id}"))
        .bind(now())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    /// Phase 3 (confirmed deletion): disable the account route, revoke every
    /// session, refresh receipt and resource route owned by `account_wid`,
    /// write `deleted_subjects`, purge shared Feishu bindings, release WeCom
    /// leases, and mark the `delete` effect `'done'`.
    pub async fn complete_account_delete(
        &mut self,
        id: Uuid,
        account_wid: Uuid,
        primary: Uuid,
        issuer: &str,
        subject: &str,
    ) -> Result<AccountDeleteStreams> {
        let _edge_wid = self.guard_deletable_account(account_wid, primary)?;
        let route = self
            .locked_account(account_wid)
            .await?
            .ok_or(CoreError::NotFound)?;
        if route.issuer != issuer || route.subject != subject {
            return Err(CoreError::Forbidden);
        }
        self.finish_identity_effect(&id.to_string(), "done").await?;
        self.finalize_account_tombstone(id, account_wid, primary, &route)
            .await
    }

    /// Trusted reconciliation path (`DeletionVerifier` confirmed `deleted=true`)
    /// for a Unified account whose upstream deletion outcome was `'unknown'`.
    pub async fn confirm_account_deleted(
        &mut self,
        id: Uuid,
        account_wid: Uuid,
        primary: Uuid,
        reference: &str,
    ) -> Result<AccountDeleteStreams> {
        let edge_wid = self.guard_deletable_account(account_wid, primary)?;
        if reference.trim().is_empty() {
            return Err(CoreError::Invalid);
        }
        let route = self
            .locked_account(account_wid)
            .await?
            .ok_or(CoreError::NotFound)?;
        let updated = sqlx::query(
            "UPDATE control.identity_effect
             SET state='done', updated_at=$3, resolution='confirmed:'||$4
             WHERE wid=$1 AND id=$2 AND ref=$5 AND kind='delete' AND state='unknown'",
        )
        .bind(edge_wid)
        .bind(id.to_string())
        .bind(now())
        .bind(hash(reference))
        .bind(account_wid.to_string())
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if updated != 1 {
            return Err(CoreError::Conflict);
        }
        self.finalize_account_tombstone(id, account_wid, primary, &route)
            .await
    }

    /// Trusted reconciliation path (`DeletionVerifier` confirmed `deleted=false`)
    /// for a Unified account after its W slot has been reactivated.
    pub async fn release_account_isolation(
        &mut self,
        id: Uuid,
        account_wid: Uuid,
        primary: Uuid,
        evidence: &str,
    ) -> Result<()> {
        let edge_wid = self.guard_deletable_account(account_wid, primary)?;
        if evidence.trim().is_empty() {
            return Err(CoreError::Invalid);
        }
        let route = self
            .locked_account(account_wid)
            .await?
            .ok_or(CoreError::NotFound)?;
        if self
            .account_subject_deleted(&route.issuer, &route.subject)
            .await?
        {
            return Err(CoreError::Conflict);
        }
        let updated = sqlx::query(
            "UPDATE control.identity_effect
             SET state='failed', updated_at=$4
             WHERE wid=$1 AND id=$2 AND ref=$3 AND kind='delete' AND state='unknown'",
        )
        .bind(edge_wid)
        .bind(id.to_string())
        .bind(account_wid.to_string())
        .bind(now())
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if updated != 1 {
            return Err(CoreError::Conflict);
        }
        sqlx::query(
            "UPDATE control.identity_effect SET state='done'
             WHERE wid=$1 AND id=$2 AND state='ready'",
        )
        .bind(edge_wid)
        .bind(format!("legacy_hold:{id}"))
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        if route.state == AccountRouteState::Draining {
            self.set_account_route_state(account_wid, AccountRouteState::Active)
                .await?;
        }
        let audit = format!("release:{id}");
        self.start_identity_effect(&audit, "release", &hash(evidence))
            .await?;
        self.finish_identity_effect(&audit, "done").await
    }

    async fn finalize_account_tombstone(
        &mut self,
        id: Uuid,
        account_wid: Uuid,
        primary: Uuid,
        route: &AccountRoute,
    ) -> Result<AccountDeleteStreams> {
        let edge_wid = self.guard_deletable_account(account_wid, primary)?;
        let at = now();

        // Capture digests before revocation so the caller can disconnect any
        // remaining passthrough WS sockets for this account only.
        let devices = self
            .list_account_resource_digests(account_wid, "device")
            .await?;
        let sessions = self.list_account_session_digests(account_wid).await?;

        // 1. Disable account route in place (preserves immutable binding & bumps epoch).
        self.set_account_route_state(account_wid, AccountRouteState::Disabled)
            .await?;

        // 2. Delete all pending refresh receipts for this account and revoke their replacements.
        let pending_replacements: Vec<(String, i64)> = sqlx::query_as(
            "DELETE FROM control.refresh_receipt
             WHERE wid=$1 AND target_wid=$2
             RETURNING replacement, version",
        )
        .bind(edge_wid)
        .bind(account_wid)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for (replacement, version) in pending_replacements {
            self.block_credential(&replacement, (version as u64).saturating_add(1))
                .await?;
        }

        // 3. Revoke every account session, clear all encrypted upstream secrets,
        //    and record per-session revocation audit events.
        let account_sessions: Vec<(String, String, i64, Option<i64>)> = sqlx::query_as(
            "SELECT id, token_hash, version, revoked_at
             FROM control.account_sessions
             WHERE wid=$1 AND account_wid=$2
             FOR UPDATE",
        )
        .bind(edge_wid)
        .bind(account_wid)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for (session_id, token_hash, version, revoked_at) in account_sessions {
            if revoked_at.is_none() {
                self.block_credential(&token_hash, version as u64).await?;
                let effect_id = format!("account:{account_wid}:{}", Uuid::new_v4());
                sqlx::query(
                    "INSERT INTO control.identity_effect
                       (wid, id, kind, ref, state, updated_at, resolution)
                     VALUES ($1, $2, 'revoked', $3, 'done', $4, 'account_deleted')",
                )
                .bind(edge_wid)
                .bind(effect_id)
                .bind(&session_id)
                .bind(at)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            }
        }
        sqlx::query(
            "UPDATE control.account_sessions
             SET revoked_at=coalesce(revoked_at, $3),
                 version=CASE WHEN revoked_at IS NULL THEN version + 1 ELSE version END,
                 ciphertext=NULL
             WHERE wid=$1 AND account_wid=$2 AND (revoked_at IS NULL OR ciphertext IS NOT NULL)",
        )
        .bind(edge_wid)
        .bind(account_wid)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;

        // Retire any pre-existing ready per-account W change deliveries and
        // pending restores so identity.maintenance does not spin against a stopped slot.
        sqlx::query(
            "UPDATE control.identity_effect
             SET state='done', resolution='target_deleted', paused=false, updated_at=$3
             WHERE wid=$1 AND state='ready'
               AND (starts_with(id, $2) OR (kind='account_restore' AND ref=$4))",
        )
        .bind(edge_wid)
        .bind(format!("account:{account_wid}:"))
        .bind(at)
        .bind(account_wid.to_string())
        .execute(self.connection())
        .await
        .map_err(db_error)?;

        // 4. Permanently revoke every resource route owned by this account (target='W').
        sqlx::query(
            "INSERT INTO control.revocation(wid, kind, digest, version, revoked_at)
             SELECT r.wid, r.kind, r.digest, r.route_version, clock_timestamp()
             FROM control.route r
             JOIN control.resource_route l USING (wid, kind, digest)
             WHERE r.wid=$1 AND r.target_wid=$2 AND r.target='W' AND r.kind<>'session'
             ON CONFLICT DO NOTHING",
        )
        .bind(edge_wid)
        .bind(account_wid)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        sqlx::query(
            "UPDATE control.route r
             SET revoked_at=clock_timestamp(), route_version=r.route_version+1
             WHERE r.wid=$1 AND r.target_wid=$2 AND r.target='W' AND r.kind<>'session'
               AND r.revoked_at IS NULL
               AND EXISTS (
                 SELECT FROM control.resource_route l
                 WHERE l.wid=r.wid AND l.kind=r.kind AND l.digest=r.digest
               )",
        )
        .bind(edge_wid)
        .bind(account_wid)
        .execute(self.connection())
        .await
        .map_err(db_error)?;

        // 5. Mark the optional per-account profile user row deleted (never local-owner).
        sqlx::query(
            "UPDATE control.users
             SET status='deleted', version=version+1
             WHERE wid=$1 AND id=$2 AND status<>'deleted'",
        )
        .bind(edge_wid)
        .bind(format!("account:{account_wid}"))
        .execute(self.connection())
        .await
        .map_err(db_error)?;

        // 6. Write immutable subject tombstone & schedule shared Feishu cleanup.
        sqlx::query(
            "INSERT INTO control.deleted_subjects(wid, issuer, subject, deleted_at)
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(edge_wid)
        .bind(&route.issuer)
        .bind(&route.subject)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.purge_feishu(&route.issuer, &route.subject).await?;

        // Defense-in-depth: if a pre-cutover legacy identity row still exists
        // for this exact subject and workspace, revoke it too.
        sqlx::query(
            "UPDATE control.identity
             SET revoked_at=clock_timestamp(), version=version+1
             WHERE wid=$1 AND issuer=$2 AND subject=$3 AND target_wid=$4 AND revoked_at IS NULL",
        )
        .bind(edge_wid)
        .bind(&route.issuer)
        .bind(&route.subject)
        .bind(account_wid)
        .execute(self.connection())
        .await
        .map_err(db_error)?;

        // 7. Release any global WeCom registry leases held by this deleted account.
        sqlx::query(
            "DELETE FROM control.wecom_registry r
             WHERE r.wid=$1 AND r.target_wid=$2
               AND EXISTS (
                 SELECT FROM control.identity_effect d
                 WHERE d.wid=r.wid AND d.id=$3 AND d.kind='delete'
                   AND d.ref=r.target_wid::text AND d.state='done'
               )
               AND EXISTS (
                 SELECT FROM control.account_route a
                 JOIN control.deleted_subjects ds
                   ON ds.wid=a.wid AND ds.issuer=a.issuer AND ds.subject=a.subject
                 WHERE a.wid=r.wid AND a.account_wid=r.target_wid AND a.state='disabled'
               )",
        )
        .bind(edge_wid)
        .bind(account_wid)
        .bind(id.to_string())
        .execute(self.connection())
        .await
        .map_err(db_error)?;

        Ok(AccountDeleteStreams { devices, sessions })
    }
}

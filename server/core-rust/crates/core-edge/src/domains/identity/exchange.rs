use super::*;
use core_domain::access::Session;

impl Gateway {
    #[inline]
    pub(super) fn fault(&self, _point: u8) -> Result<()> {
        #[cfg(test)]
        if self
            .fault
            .compare_exchange(
                _point,
                0,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_ok()
        {
            return Err(CoreError::Busy);
        }
        Ok(())
    }
    pub(super) async fn refresh(
        &self,
        r: Resolved,
        old: &str,
        origin: &str,
        call: &Call,
    ) -> Result<Response> {
        let previous = hash(old);
        // A concurrent exchange retains Node's 409. A later retry, including
        // after a lost reply, reads the committed receipt with its old bearer.
        let _refresh = self
            .exchange_lock(&format!("refresh:{previous}"))
            .await
            .try_lock_owned()
            .map_err(|_| error(409, "登录已刷新，请使用新凭据"))?;
        let target = r.target(self.network.primary).wid;
        let session = r.session().clone();
        let cached = self.read().await?.refresh_receipt(&previous, false).await?;
        if cached.is_none() {
            let login = match &r {
                Resolved::Main(s, u) => {
                    let at = now();
                    let expires = u.expires_at.min(at + MONTH);
                    if expires <= at {
                        return Err(expired());
                    }
                    let ceiling = expires <= s.expires && expires - at <= 1_800_000;
                    Login {
                        needs_nickname: false,
                        token: if ceiling {
                            old.to_owned()
                        } else {
                            core_domain::site::account::routed(token()?)
                        },
                        session_id: session.id.clone(),
                        expires_at: if ceiling { s.expires } else { expires },
                        core_id: self.core_id.clone(),
                        protocol: "native-v1".into(),
                        version: 1,
                    }
                }
                Resolved::Old(_) => {
                    self.bindings
                        .legacy
                        .prepare_refresh(target, &session, old, call)
                        .await?
                }
            };
            self.fault(1)?;
            if login.session_id != session.id
                || login.core_id != self.core_id
                || login.expires_at <= now()
                || login.protocol != "native-v1"
                || !provider::word(&login.token, 1, 200)
            {
                return Err(CoreError::Busy);
            }
            let mut tx = self.write(call).await?;
            tx.lock_owner().await?;
            self.bindings.protection.check(&previous)?;
            if target == self.network.primary {
                tx.primary(None, Some(&session))
                    .await?
                    .ok_or(CoreError::Busy)?;
                tx.seen(&session.id).await?;
            } else {
                tx.require_available(target).await?;
                tx.legacy(&sha(old.as_bytes()))
                    .await?
                    .ok_or(CoreError::Busy)?;
            }
            if login.token == old {
                tx.commit().await?;
                if target == self.network.primary {
                    self.remember(&session.id, session.version).await;
                }
                return self.logged_in(login, origin);
            }
            tx.stage_receipt(&Receipt {
                previous: previous.clone(),
                replacement: hash(&login.token),
                target,
                session: session.clone(),
                expires: login.expires_at,
                reply: self.vault.seal(&login)?,
            })
            .await?;
            self.fault(2)?;
            // Re-read on a separate transaction even on a lost COMMIT response.
            // A concurrent request can have inserted the winning receipt.
            let outcome = tx.commit().await;
            if outcome.is_err() || self.fault(3).is_err() {
                // A failed transaction and a lost ACK are indistinguishable
                // until we observe the winning row from the primary.
                if self
                    .read()
                    .await?
                    .refresh_receipt(&previous, false)
                    .await?
                    .is_none()
                {
                    return Err(CoreError::Busy);
                }
            }
        }
        let receipt = self
            .read()
            .await?
            .refresh_receipt(&previous, false)
            .await?
            .ok_or(CoreError::Busy)?;
        self.bindings.protection.check(&previous)?;
        let login: Login = self
            .vault
            .open(&receipt.reply)
            .map_err(|_| CoreError::Busy)?;
        if receipt.target != target
            || receipt.session != session
            || receipt.replacement != hash(&login.token)
            || login.session_id != session.id
            || login.expires_at != receipt.expires
        {
            return Err(CoreError::Busy);
        }
        if target == self.network.primary {
            self.remember(&session.id, session.version).await;
        }
        self.fault(4)?;
        self.logged_in(login, origin)
    }

    // This is the first presentation of a replacement. It proves delivery
    // without requiring a new endpoint or any client changes.
    pub(super) async fn activate(&self, r: Receipt, call: &Call) -> Result<()> {
        let primary = r.target == self.network.primary;
        self.bindings.protection.check(&r.previous)?;
        if !primary {
            self.admit_legacy(r.target).await?;
            let present = self
                .read()
                .await?
                .refresh_receipt(&r.replacement, true)
                .await?;
            if present.is_none() {
                return Ok(());
            }
            self.read().await?.legacy_exchange(&r).await?;
            self.bindings
                .legacy
                .confirm_refresh(r.target, &r.session, &r.replacement, call)
                .await?;
        }
        self.fault(5)?;
        let mut tx = self.write(call).await?;
        if tx.fence().cut_id() != self.bindings.protection.cut_id() {
            return Err(CoreError::StaleFence);
        }
        tx.lock_owner().await?;
        if !tx.consume_receipt(&r).await? {
            return Ok(());
        }
        self.bindings.protection.check(&r.previous)?;
        if primary {
            tx.promote_primary(&r).await?;
        } else {
            tx.require_available(r.target).await?;
            let mut l = tx.legacy_exchange(&r).await?;
            let reply: Login = self.vault.open(&r.reply).map_err(|_| CoreError::Busy)?;
            if hash(&reply.token) != r.replacement {
                return Err(CoreError::Busy);
            }
            tx.block_credential(&r.previous, r.session.version).await?;
            l.session.version += 1;
            tx.record_legacy(&l, &sha(reply.token.as_bytes()), r.expires)
                .await?;
        }
        self.fault(6)?;
        use core_store::domains::identity::protection::{Action, Protection};
        tx.protect_changes(
            &self.bindings.protection,
            &format!("refresh:{}", r.replacement),
            vec![Protection::new(
                Action::SessionReplacement,
                &r.previous,
                r.session.version as i64,
            )],
        )
        .await?;
        let committed = tx.commit().await;
        if committed.is_err() || self.fault(7).is_err() {
            // Never infer a commit from a transport failure, or a rollback
            // from the absence of a response.
            let mut read = self.read().await?;
            if !read.revoked_digest(&r.previous).await?
                || read.refresh_receipt(&r.replacement, true).await?.is_some()
            {
                return Err(CoreError::Busy);
            }
        }
        self.fault(8)?;
        self.bindings.protection.confirm_replacement(&r.previous)?;
        if primary && self.cached(&r.session.id, r.session.version).await {
            self.remember(&r.session.id, r.session.version + 1).await;
        }
        self.fault(9)
    }

    /// Logout consumes both halves of any in-flight receipt locally. It
    /// never promotes a credential, contacts N, or waits for user status.
    pub(super) async fn logout_local(&self, token: &str, call: &Call) -> Result<()> {
        if token.is_empty() {
            return Ok(());
        }
        let digest = hash(token);
        let mut tx = self.write(call).await?;
        tx.lock_owner().await?;
        let previous = tx.refresh_receipt(&digest, true).await?;
        if let Some(r) = previous {
            if r.target == self.network.primary {
                let live = tx.primary_exchange(&r).await?;
                tx.revoke_session(&live.session.id, false, None, &self.vault)
                    .await?;
            } else {
                let l = tx.legacy_exchange(&r).await?;
                tx.revoke_legacy_client(&l, &l.session.id).await?;
            }
        } else if let Some(id) = tx.logout_session_id(&digest).await? {
            tx.revoke_session(&id, false, None, &self.vault).await?;
        } else if let Some(l) = tx.legacy(&sha(token.as_bytes())).await? {
            tx.revoke_legacy_client(&l, &l.session.id).await?;
        } else {
            return Ok(());
        }
        self.protected_commit(tx).await
    }
    pub(super) async fn deliver_change(&self, change: &Change, call: &Call) -> Result<()> {
        // Preflight may await the store. Check stop again at dispatch, then
        // drain the request with its original deadline and an independent token.
        let sending = || -> Result<Call> {
            call.check()?;
            Ok(Call {
                deadline: call.deadline,
                cancel: tokio_util::sync::CancellationToken::new(),
            })
        };
        match change.kind.as_str() {
            "legacy_logout" if change.id.starts_with("grant_logout:") => {
                let (wid, grant): (Uuid, Uuid) =
                    serde_json::from_str(&change.reference).map_err(|_| CoreError::Invalid)?;
                if change.id != format!("grant_logout:{grant}") {
                    return Err(CoreError::Invalid);
                }
                if self.read().await?.legacy_deleted(wid).await? {
                    return Ok(());
                }
                self.admit_legacy(wid).await?;
                self.bindings
                    .legacy
                    .cancel_grant(wid, grant, &sending()?)
                    .await
            }
            "legacy_logout" => {
                let (wid, id, version): (Uuid, String, u64) =
                    serde_json::from_str(&change.reference).map_err(|_| CoreError::Invalid)?;
                if self.read().await?.legacy_deleted(wid).await? {
                    return Ok(());
                }
                self.admit_legacy(wid).await?;
                self.bindings
                    .legacy
                    .logout(wid, &Session { id, version }, &sending()?)
                    .await
            }
            "legacy_hold" => {
                let (wid, id): (Uuid, Uuid) =
                    serde_json::from_str(&change.reference).map_err(|_| CoreError::Invalid)?;
                if self.read().await?.legacy_deleted(wid).await?
                    || self.read().await?.deletion_status(id, wid).await? != "unknown"
                {
                    return Ok(());
                }
                self.allow_legacy(wid).await?;
                self.bindings
                    .legacy
                    .quarantine(wid, id, true, &sending()?)
                    .await
            }
            "rotation_log" => {
                let (digest, version): (String, i64) =
                    serde_json::from_str(&change.reference).map_err(|_| CoreError::Invalid)?;
                use core_store::domains::identity::protection::{Action, Protection};
                let tx = self.write(call).await?;
                call.check()?;
                tx.commit_protected(
                    &self.bindings.protection,
                    &change.id,
                    vec![Protection::new(Action::Session, digest, version)],
                )
                .await?;
                Ok(())
            }
            _ => self.bindings.events.deliver(change, &sending()?).await,
        }
    }
}

impl Gateway {
    pub(super) async fn lookup_session(
        &self,
        digest: &[u8],
        call: &Call,
    ) -> Result<(Option<Active>, Option<Locator>)> {
        let key = hex(digest);
        let mut read = self.read().await?;
        let main = read.primary(Some(&key), None).await?;
        let legacy = read.legacy(digest).await?;
        if main.is_some() || legacy.is_some() {
            return Ok((main, legacy));
        }
        let receipt = read.refresh_receipt(&key, true).await?;
        drop(read);
        if let Some(r) = receipt {
            // Concurrent confirmations may have already completed the swap.
            if let Err(e) = self.activate(r, call).await
                && e != CoreError::Unauthorized
            {
                return Err(e);
            }
        }
        let mut read = self.read().await?;
        Ok((
            read.primary(Some(&key), None).await?,
            read.legacy(digest).await?,
        ))
    }
    pub(super) async fn allow_legacy(&self, wid: Uuid) -> Result<()> {
        if wid == self.ctx.wid() || wid == self.network.primary || wid.is_nil() {
            return Err(CoreError::Forbidden);
        }
        if !self.network.is_legacy(wid) {
            if !self.read().await?.enrolled(wid).await? {
                return Err(CoreError::Forbidden);
            }
            self.network
                .enrolled
                .write()
                .map_err(|_| CoreError::Busy)?
                .insert(wid);
        }
        Ok(())
    }
    pub(crate) async fn admit_legacy(&self, wid: Uuid) -> Result<()> {
        self.allow_legacy(wid).await?;
        self.read().await?.require_available(wid).await?;
        self.bindings.protection.check(&wid.to_string())
    }
    pub(crate) fn check_legacy_protection(&self, wid: Uuid) -> Result<()> {
        self.bindings.protection.check(&wid.to_string())
    }
}

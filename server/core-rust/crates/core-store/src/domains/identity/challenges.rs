use super::*;
use core_wire::domains::identity::Challenge;

#[cfg(test)]
mod expiry_tests;

// Closed browser challenges must stop the client's poll loop, even for
// historical rows that persisted 5xx, 429 or a missing/invalid status.
fn terminal_reason(status: Option<u64>, message: &str) -> (u16, String) {
    match status {
        Some(s @ (400 | 401 | 403 | 409 | 410)) => (s as u16, message.to_owned()),
        _ if message.contains("重新登录") => (401, message.to_owned()),
        _ => (
            401,
            format!("{}，请重新登录", message.trim_end_matches("，请稍后重试")),
        ),
    }
}

pub struct PendingLogin {
    pub configuration_valid: bool,
    pub id: String,
    pub step: String,
    pub kind: String,
    pub binding: String,
    pub state: Option<String>,
    pub expires: i64,
    pub secret: Challenge,
    pub attempts: i64,
    pub version: i64,
}
impl<M: Send> PgTx<M> {
    pub async fn login_exchange_saved(
        &mut self,
        effect: &str,
        id: &str,
        kind: &str,
    ) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM control.identity_effect WHERE wid=$1 AND id=$2 AND ref=$3 AND kind=$4 AND state='done')")
            .bind(self.context().wid()).bind(effect).bind(id).bind(kind).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn exchange_may_have_run(&mut self, id: &str, kind: &str) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.identity_effect WHERE wid=$1 AND kind=$2 AND ref=$3
            AND state IN ('sending','unknown','done'))",
        )
        .bind(self.context().wid())
        .bind(kind)
        .bind(id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn pending_login(
        &mut self,
        id: Option<&str>,
        state: Option<&str>,
        vault: &Vault,
        poll_binding: Option<&str>,
    ) -> Result<PendingLogin> {
        let sql = "SELECT t.id,t.client_binding_hash,t.state_hash,t.nonce_hash,t.expires_at,t.attempts,t.version,t.challenge_json,k.ciphertext,t.status
                   FROM control.login_transactions t
                   LEFT JOIN control.identity_secrets k ON k.wid=t.wid AND k.id=t.secret_ref
                   WHERE t.wid=$1 AND (t.id=$2 OR (t.state_hash=$3 AND t.protocol='oidc')) AND t.provider_id='1'";
        let (id, binding, state, nonce, expires, attempts, version, step, cipher, status) =
            sqlx::query_as::<
                _,
                (
                    String,
                    String,
                    Option<String>,
                    String,
                    i64,
                    i64,
                    i64,
                    Option<String>,
                    Option<String>,
                    String,
                ),
            >(sql)
            .bind(self.context().wid())
            .bind(id)
            .bind(state)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or_else(invalid_challenge)?;
        let step: Value = step
            .as_deref()
            .and_then(|v| serde_json::from_str(v).ok())
            .unwrap_or(Value::Null);
        if let Some(b) = poll_binding {
            if binding != b || state.is_none() {
                return Err(invalid_challenge());
            }
            match status.as_str() {
                "consumed" => return Err(error(401, "登录事务已使用，请重新登录")),
                "expired" => return Err(error(410, "登录已过期，请重新登录")),
                "pending" if expires <= now() => return Err(error(410, "登录已过期，请重新登录")),
                "pending" => {}
                _ => {
                    if let Some(msg) = step["errorMessage"].as_str().filter(|s| !s.is_empty()) {
                        let (status, message) = terminal_reason(step["errorStatus"].as_u64(), msg);
                        return Err(CoreError::Identity {
                            status,
                            message: message.into(),
                            code: None,
                        });
                    }
                    return Err(error(401, "登录未完成，请重试"));
                }
            }
        }
        if status != "pending" || expires <= now() {
            return Err(invalid_challenge());
        }
        let secret: Challenge = vault
            .open(&cipher.ok_or(CoreError::Busy)?)
            .map_err(|_| CoreError::Busy)?;
        let valid_purpose = match (&self.signup_slot, secret.purpose.as_str()) {
            (None, "login" | "link") => true,
            (Some(pin), "login" | "signup_bind") => {
                step["type"] == "password"
                    && secret.method.as_deref() == Some("password")
                    && secret.operator.is_none()
                    && !secret.legacy_grant
                    && super::signup::email_matches_sha256(&secret.account, &pin.email_sha256)
            }
            _ => false,
        };
        let configuration_valid = hash(&secret.nonce) == nonce
            && valid_purpose
            && self.provider().await?.version == secret.version;
        // An undelivered grant must terminate through the bound login
        // handler, which schedules its cleanup in the denial transaction.
        if !configuration_valid && state.is_none() && !secret.legacy_grant {
            return Err(error(409, "用户中心配置已变化，请重新登录"));
        }
        Ok(PendingLogin {
            configuration_valid,
            id,
            binding,
            state,
            expires,
            attempts,
            version,
            secret,
            step: step["stepId"]
                .as_str()
                .ok_or_else(invalid_challenge)?
                .into(),
            kind: step["type"].as_str().ok_or_else(invalid_challenge)?.into(),
        })
    }
}
impl PgWrite {
    pub async fn open_login(
        &mut self,
        p: &PendingLogin,
        vault: &Vault,
        bucket: &str,
    ) -> Result<()> {
        // Bound challenges even across restarts. Lock only the public provider,
        // never hold it across SMS or identity provider I/O.
        let scope = self.context().wid();
        sqlx::query("SELECT id FROM control.identity_provider WHERE wid=$1 AND id=1 FOR UPDATE")
            .bind(scope)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        let sql = "SELECT count(*),count(*) FILTER(WHERE challenge_json::jsonb->>'bucket'=$3) FROM control.login_transactions
                   WHERE wid=$1 AND status='pending' AND expires_at>$2";
        let (total, client): (i64, i64) = sqlx::query_as(sql)
            .bind(scope)
            .bind(now())
            .bind(bucket)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        if total >= 1000 {
            return Err(error(429, "登录事务过多，请稍后重试"));
        }
        if client >= 10 {
            return Err(error(429, "当前登录请求过多，请稍后重试"));
        }
        let w = self.context().wid();
        let reference = format!("identity-login:{}", p.id);
        sqlx::query("INSERT INTO control.identity_secrets VALUES($1,$2,$3)")
            .bind(w)
            .bind(&reference)
            .bind(vault.seal(&p.secret)?)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let sql = "INSERT INTO control.login_transactions(wid,id,provider_id,protocol,client_binding_hash,nonce_hash,status,state_hash,secret_ref,challenge_json,created_at,expires_at)
                   VALUES($1,$2,'1',$3,$4,$5,'pending',$6,$7,$8,$9,$10)";
        sqlx::query(sql)
            .bind(w)
            .bind(&p.id)
            .bind(if p.state.is_some() {
                "oidc"
            } else {
                "native-v1"
            })
            .bind(&p.binding)
            .bind(hash(&p.secret.nonce))
            .bind(&p.state)
            .bind(reference)
            .bind(serde_json::json!({"type":p.kind,"stepId":p.step,"bucket":bucket}).to_string())
            .bind(now())
            .bind(p.expires)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub async fn claim_login(&mut self, p: &PendingLogin, max: i64) -> Result<()> {
        let sql = "UPDATE control.login_transactions SET attempts=attempts+1,version=version+1
                   WHERE wid=$1 AND id=$2 AND version=$3 AND attempts<$4 AND expires_at>$5 AND status='pending'";
        let count = sqlx::query(sql)
            .bind(self.context().wid())
            .bind(&p.id)
            .bind(p.version)
            .bind(max)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if count == 0 {
            return Err(error(401, "登录事务已使用，请重新登录"));
        }
        Ok(())
    }
    pub async fn hold_login(&mut self, p: &PendingLogin, vault: &Vault) -> Result<()> {
        self.store_login_secret(p, &p.secret, vault).await
    }
    pub async fn freeze_legacy_grant(
        &mut self,
        p: &PendingLogin,
        target: Uuid,
        upstream: &core_wire::domains::identity::Upstream,
        vault: &Vault,
    ) -> Result<()> {
        let mut secret = p.secret.clone();
        secret.upstream = Some(upstream.clone());
        secret.legacy_grant = true;
        self.store_login_secret(p, &secret, vault).await?;
        self.reserve_grant(&p.id, target, upstream, vault, true)
            .await
    }
    async fn store_login_secret(
        &mut self,
        p: &PendingLogin,
        secret: &Challenge,
        vault: &Vault,
    ) -> Result<()> {
        // For an existing challenge: owner (if needed), login row, login
        // secret, then grant/effects. UPDATE ... FROM only locks its target.
        // Keep the login row locked through the grant reservation and commit.
        let wid = self.context().wid();
        let (reference, expires) = sqlx::query_as::<_, (String, i64)>(
            "SELECT secret_ref,expires_at FROM control.login_transactions
             WHERE wid=$1 AND id=$2 AND status='pending' AND expires_at>$3
               AND version=$4 AND attempts=$5 AND attempts>0 AND client_binding_hash=$6
             FOR UPDATE",
        )
        .bind(wid)
        .bind(&p.id)
        .bind(now())
        .bind(p.version)
        .bind(p.attempts)
        .bind(&p.binding)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or_else(invalid_challenge)?;
        if expires <= now() {
            return Err(invalid_challenge());
        }
        let n =
            sqlx::query("UPDATE control.identity_secrets SET ciphertext=$3 WHERE wid=$1 AND id=$2")
                .bind(wid)
                .bind(reference)
                .bind(vault.seal(secret)?)
                .execute(self.connection())
                .await
                .map_err(db_error)?
                .rows_affected();
        if n != 1 {
            return Err(invalid_challenge());
        }
        Ok(())
    }
    pub async fn confirm_login_exchange(
        &mut self,
        id: &str,
        login: &str,
        kind: &str,
    ) -> Result<()> {
        let changed=sqlx::query("UPDATE control.identity_effect SET state='done',updated_at=$4
          WHERE wid=app.current_wid() AND id=$1 AND ref=$2 AND kind=$3 AND state IN ('sending','unknown')")
          .bind(id).bind(login).bind(kind).bind(now()).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if changed != 1 {
            return Err(CoreError::Busy);
        }
        Ok(())
    }
    pub async fn finish_legacy_grant(&mut self, effect: &str, grant: &str) -> Result<()> {
        self.finish_identity_effect(effect, "done").await?;
        // A matching response proves delivery of this exact grant even if
        // a previous response was lost before the directory write.
        sqlx::query("UPDATE control.identity_effect SET state='closed',updated_at=$3,resolution='grant_confirmed'
            WHERE wid=$1 AND kind='accept' AND ref=$2 AND state IN ('unknown','sending')")
            .bind(self.context().wid()).bind(grant).bind(now()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn close_login(&mut self, id: &str) -> Result<()> {
        self.end_login(id, false).await?;
        self.retire_interactive_grant(id).await?;
        Ok(())
    }
    pub async fn consume_login(&mut self, id: &str) -> Result<()> {
        self.end_login(id, true).await
    }
    async fn end_login(&mut self, id: &str, consumed: bool) -> Result<()> {
        let w = self.context().wid();
        let sql = "UPDATE control.login_transactions SET status=CASE WHEN $4 THEN 'consumed' ELSE 'denied' END,
                   consumed_at=CASE WHEN $4 THEN $3::bigint END,secret_ref=NULL,version=version+1
                   WHERE wid=$1 AND id=$2 AND status='pending' AND expires_at>$3";
        let n = sqlx::query(sql)
            .bind(w)
            .bind(id)
            .bind(now())
            .bind(consumed)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if n != 1 {
            return Err(error(401, "登录事务已使用，请重新登录"));
        }
        self.drop_login_secret(id).await
    }
    async fn drop_login_secret(&mut self, id: &str) -> Result<()> {
        sqlx::query("DELETE FROM control.identity_secrets WHERE wid=$1 AND id=$2")
            .bind(self.context().wid())
            .bind(format!("identity-login:{id}"))
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub async fn terminal_login(
        &mut self,
        id: &str,
        status: u16,
        message: &str,
    ) -> Result<(u16, String)> {
        let (status, message) = terminal_reason(Some(status.into()), message);
        sqlx::query("UPDATE control.login_transactions SET challenge_json=(coalesce(challenge_json,'{}')::jsonb || $3::jsonb)::text WHERE wid=$1 AND id=$2 AND status='denied'")
            .bind(self.context().wid()).bind(id).bind(serde_json::json!({"errorStatus":status,"errorMessage":message}))
            .execute(self.connection()).await.map_err(db_error)?;
        Ok((status, message))
    }
    async fn expire_logins(&mut self, at: i64) -> Result<()> {
        let w = self.context().wid();
        let expired: Vec<String> = sqlx::query_scalar(
            "UPDATE control.login_transactions SET status='expired',secret_ref=NULL
             WHERE wid=$1 AND status='pending' AND expires_at<=$2 RETURNING id",
        )
        .bind(w)
        .bind(at)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for id in expired {
            // A separate statement sees the reservation even if the UPDATE
            // waited for a concurrent freeze. Ordinary expiry still needs the
            // login secret; a grant has its own encrypted upstream session.
            let reserved: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM control.identity_effect
                 WHERE wid=$1 AND id=$2 AND kind='grant_pending' AND state='ready')",
            )
            .bind(w)
            .bind(format!("grant_logout:{id}"))
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if reserved {
                self.drop_login_secret(&id).await?;
                self.retire_interactive_grant(&id).await?;
            } else {
                self.queue_identity("expire_login", &id).await?;
            }
        }
        Ok(())
    }
    // Earlier writers could commit a paused reservation after expiry had
    // already run. Reconcile these only on startup, never on each tick.
    async fn recover_orphan_grants(&mut self) -> Result<()> {
        let w = self.context().wid();
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT substr(f.id,length('grant_logout:')+1) FROM control.identity_effect f
             WHERE f.wid=$1 AND f.kind='grant_pending' AND f.state='ready'
               AND starts_with(f.id,'grant_logout:')
               AND NOT EXISTS (SELECT FROM control.login_transactions t WHERE t.wid=f.wid
                    AND t.id=substr(f.id,length('grant_logout:')+1) AND t.status='pending')",
        )
        .bind(w)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)?;
        for id in ids {
            self.drop_login_secret(&id).await?;
            if self.retire_interactive_grant(&id).await? {
                // The reservation now owns cleanup, including upstream revoke.
                sqlx::query("UPDATE control.identity_effect SET state='closed',resolution='grant_cleanup',updated_at=$3
                    WHERE wid=$1 AND id=$2 AND kind='expire_login' AND state IN ('ready','sending','unknown')")
                    .bind(w).bind(format!("expire_login:{id}")).bind(now())
                    .execute(self.connection()).await.map_err(db_error)?;
            }
        }
        Ok(())
    }
    pub async fn maintain_identity(
        &mut self,
        recover: bool,
    ) -> Result<Option<(String, Option<String>)>> {
        self.maintain_identity_until(
            recover,
            &tokio_util::sync::CancellationToken::new(),
            Uuid::new_v4(),
        )
        .await
    }
    pub async fn maintain_identity_until(
        &mut self,
        recover: bool,
        stop: &tokio_util::sync::CancellationToken,
        attempt: Uuid,
    ) -> Result<Option<(String, Option<String>)>> {
        if stop.is_cancelled() {
            return Ok(None);
        }
        let w = self.context().wid();
        let at = now();
        if recover && self.signup_slot.is_some() {
            self.recover_confirmed_signup_register().await?;
        }
        // Acquire expired login rows before touching effects, in the same
        // order as hold_login, freeze_legacy_grant and close_login.
        self.expire_logins(at).await?;
        if recover {
            self.recover_orphan_grants().await?;
        }
        sqlx::query("DELETE FROM control.refresh_receipt WHERE wid=$1 AND expires<=$2")
            .bind(w)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        if recover {
            // Old attempts included transport failures and interrupted claims.
            sqlx::query("UPDATE control.identity_effect SET paused=false,attempts=0,due_ms=0
                WHERE wid=$1 AND state IN ('ready','sending','unknown') AND rejection IS NULL
                AND (paused OR attempts>0 OR due_ms>0) AND kind IN
                ('login','revoked','rotated','deleted','isolate','profile','legacy_logout','rotation_log','legacy_hold')")
                .bind(w).execute(self.connection()).await.map_err(db_error)?;
            sqlx::query("UPDATE control.identity_effect SET state='ready',due_ms=$2
                WHERE wid=$1 AND state='unknown' AND kind IN ('login','revoked','rotated','deleted','isolate','profile','logout','expire_login','legacy_logout','rotation_log','legacy_hold')")
                .bind(w).bind(at).execute(self.connection()).await.map_err(db_error)?;
        }
        // Only idempotent deliveries may be claimed again after a crash.
        let sql = "UPDATE control.identity_effect SET state=CASE WHEN kind IN
                    ('login','revoked','rotated','deleted','isolate','profile','legacy_logout','rotation_log','legacy_hold','expire_login','logout')
                    THEN 'ready' ELSE 'unknown' END,
                    due_ms=CASE WHEN kind IN ('logout','expire_login') THEN updated_at+60000
                      WHEN kind IN ('login','revoked','rotated','deleted','isolate','profile','legacy_logout','rotation_log','legacy_hold') THEN 0
                      ELSE updated_at+1000*(1 << least(8,greatest(attempts-1,0))) END
                   WHERE wid=$1 AND state='sending' AND ($2 OR updated_at<$3)";
        sqlx::query(sql)
            .bind(w)
            .bind(recover)
            .bind(at - 120_000)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        // The one-shot revoke may have been sent before a crash. Do not
        // retain its cookie or resubmit it when its outcome is unknown.
        sqlx::query(
            "DELETE FROM control.identity_secrets s USING control.identity_effect f
            WHERE f.wid=$1 AND s.wid=f.wid AND f.kind='register_revoke'
            AND f.state='unknown' AND s.id='identity-session:grant:'||f.ref",
        )
        .bind(w)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        // Expiry is the only automatic close for an uncertain upstream revoke.
        sqlx::query("UPDATE control.identity_effect SET state='closed',resolution='session_expired',updated_at=$2
            WHERE wid=$1 AND kind='register_revoke' AND state='unknown' AND valid_until<=$2")
            .bind(w).bind(at).execute(self.connection()).await.map_err(db_error)?;
        // A consumed, expired or cancelled login cannot be continued. Close
        // its attempt without pretending to know the provider outcome.
        sqlx::query("UPDATE control.identity_effect f SET state='closed',resolution='login_closed',updated_at=$2
            FROM control.login_transactions t WHERE f.wid=$1 AND t.wid=f.wid AND t.id=f.ref AND f.state='unknown'
            AND f.kind NOT IN ('delete','register_revoke') AND (t.status<>'pending' OR t.expires_at<=$2)
            AND (f.kind<>'accept' OR NOT EXISTS(
                SELECT FROM control.identity_effect g WHERE g.wid=f.wid
                  AND g.id='grant_logout:'||f.ref AND g.state IN ('ready','sending','unknown')))")
            .bind(w).bind(at).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("INSERT INTO control.identity_effect(wid,id,kind,ref,state,updated_at)
                SELECT wid,'legacy_hold:'||id,'legacy_hold',json_build_array(ref,id)::text,'ready',$2
                FROM control.identity_effect WHERE wid=$1 AND kind='delete' AND state='unknown'
                ON CONFLICT DO NOTHING").bind(w).bind(at).execute(self.connection()).await.map_err(db_error)?;
        // A permanently removed destination cannot acknowledge old work.
        // Retire even paused heads so they cannot hide later entries.
        let retired: Vec<String> = sqlx::query_scalar("UPDATE control.identity_effect f
            SET state='done',resolution='target_deleted',paused=false,updated_at=$2
            WHERE f.wid=$1 AND f.legacy_target IS NOT NULL AND f.state='ready' AND (
               EXISTS(SELECT FROM control.identity i WHERE i.wid=f.wid AND i.target_wid=f.legacy_target AND i.revoked_at IS NOT NULL)
               OR EXISTS(SELECT FROM control.identity_effect d WHERE d.wid=f.wid AND d.kind='delete'
                  AND d.ref=f.legacy_target::text AND d.state='done')) RETURNING f.id")
            .bind(w).bind(at).fetch_all(self.connection()).await.map_err(db_error)?;
        for id in retired {
            self.settle_auto_grant(&id).await?;
        }
        sqlx::query("DELETE FROM control.identity_nonce WHERE wid=$1 AND deadline<$2")
            .bind(w)
            .bind(at - 60_000)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let sql = "DELETE FROM control.login_transactions
                   WHERE wid=$1 AND status<>'pending' AND expires_at<$2";
        sqlx::query(sql)
            .bind(w)
            .bind(at - 86_400_000)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let sql = "INSERT INTO control.identity_effect SELECT wid,'logout:'||session_id,'logout',session_id,'ready',$2 FROM control.identity_revocations
                   WHERE wid=$1 AND next_attempt_at<=$2
                   ON CONFLICT DO NOTHING";
        sqlx::query(sql)
            .bind(w)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        if stop.is_cancelled() {
            return Ok(None);
        }
        let sql = "SELECT f.id,s.ciphertext FROM control.identity_effect f
                   LEFT JOIN control.identity_revocations r ON f.kind='logout' AND r.wid=f.wid AND r.session_id=f.ref
                   LEFT JOIN control.identity_secrets s ON f.wid=s.wid AND s.id=CASE WHEN f.kind='logout'
                     THEN r.secret_ref WHEN f.kind='register_revoke' THEN 'identity-session:grant:'||f.ref
                     ELSE 'identity-login:'||f.ref END
                     AND f.attempts<3 AND (f.kind<>'logout' OR (r.attempts<3 AND r.expires_at>$2))
                   WHERE f.wid=$1 AND f.kind IN ('expire_login','logout','register_revoke') AND f.state='ready' AND f.due_ms<=$2
                   ORDER BY f.updated_at,f.id LIMIT 1 FOR UPDATE OF f SKIP LOCKED";
        let row = sqlx::query_as::<_, (String, Option<String>)>(sql)
            .bind(w)
            .bind(at)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        if let Some((id, _)) = &row {
            if stop.is_cancelled() {
                return Ok(None);
            }
            sqlx::query("UPDATE control.identity_effect SET state='sending',updated_at=$3,attempts=attempts+1,
                        dispatch_id=$4,dispatch_result=NULL
                        WHERE wid=$1 AND id=$2").bind(w).bind(id).bind(at).bind(attempt)
                .execute(self.connection()).await.map_err(db_error)?;
            if let Some(s) = id.strip_prefix("logout:") {
                sqlx::query("UPDATE control.identity_revocations SET attempts=attempts+1,next_attempt_at=$3 WHERE wid=$1 AND session_id=$2")
                    .bind(w).bind(s).bind(at+60_000).execute(self.connection()).await.map_err(db_error)?;
            }
        }
        Ok(row)
    }
    pub async fn retry_change(&mut self, id: &str, rejection: Option<Rejection>) -> Result<()> {
        let n = sqlx::query(
            "UPDATE control.identity_effect SET state='ready',updated_at=$3,
                    rejection=coalesce($4,rejection),
                    attempts=attempts+($4::text IS NOT NULL OR starts_with(id,'grant_logout:'))::int,
                    paused=($4 IS NOT NULL AND attempts>=9),
                    due_ms=CASE WHEN $4 IS NULL AND NOT starts_with(id,'grant_logout:') THEN 0
                        ELSE $3+1000*(1 << least(8,attempts)) END
                    WHERE wid=$1 AND id=$2 AND state='sending' AND kind IN
                    ('login','revoked','rotated','deleted','isolate','profile','legacy_logout','rotation_log','legacy_hold')",
        )
        .bind(self.context().wid())
        .bind(id)
        .bind(now())
        .bind(rejection.map(Rejection::reason))
        .execute(self.connection())
        .await
        .map_err(db_error)?.rows_affected();
        if n != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    // None means a missing/corrupt/expired secret. Retire only that item.
    pub async fn finish_revoke(&mut self, id: &str, success: Option<bool>) -> Result<()> {
        let w = self.context().wid();
        if let Some(grant) = id.strip_prefix("register_revoke:") {
            let state = match success {
                Some(true) => "done",
                Some(false) => "unknown",
                None => "failed",
            };
            self.finish_identity_effect(id, state).await?;
            return self.drop_grant_secret(grant).await;
        }
        if success == Some(false) {
            let at = now();
            let n=sqlx::query("UPDATE control.identity_effect f SET state='ready',updated_at=$3,due_ms=$3+60000
                WHERE f.wid=$1 AND id=$2 AND state='sending' AND f.attempts<3 AND
                (f.kind<>'logout' OR EXISTS(SELECT FROM control.identity_revocations r WHERE r.wid=f.wid
                 AND r.session_id=f.ref AND r.attempts<3 AND r.expires_at>$3))")
                .bind(w).bind(id).bind(at).execute(self.connection()).await.map_err(db_error)?.rows_affected();
            if n == 1 {
                if let Some(s) = id.strip_prefix("logout:") {
                    sqlx::query("UPDATE control.identity_revocations SET next_attempt_at=$3 WHERE wid=$1 AND session_id=$2")
                        .bind(w).bind(s).bind(at+60000).execute(self.connection()).await.map_err(db_error)?;
                }
                return Ok(());
            }
        }
        self.finish_identity_effect(
            id,
            match success {
                Some(true) => "done",
                Some(false) => "closed",
                None => "failed",
            },
        )
        .await?;
        if success == Some(false) {
            sqlx::query("UPDATE control.identity_effect SET resolution='local_revocation_remote_unconfirmed'
               WHERE wid=$1 AND id=$2 AND state='closed'").bind(w).bind(id)
            .execute(self.connection()).await.map_err(db_error)?;
        }
        let reference = if let Some(s) = id.strip_prefix("logout:") {
            let sql = "DELETE FROM control.identity_revocations
                       WHERE wid=$1 AND session_id=$2
                       RETURNING secret_ref";
            sqlx::query_scalar(sql)
                .bind(w)
                .bind(s)
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?
                .unwrap_or_default()
        } else if let Some(login) = id.strip_prefix("expire_login:") {
            format!("identity-login:{login}")
        } else {
            return Ok(());
        };
        sqlx::query("DELETE FROM control.identity_secrets WHERE wid=$1 AND id=$2")
            .bind(w)
            .bind(reference)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
}

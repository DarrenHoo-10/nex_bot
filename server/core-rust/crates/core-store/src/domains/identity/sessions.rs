use super::*;
use core_wire::domains::identity::Upstream;

pub struct Issue<'a> {
    pub primary: Uuid,
    pub upstream: &'a Upstream,
    pub issuer: &'a str,
    pub config_version: i64,
    pub name: &'a str,
    pub instance: Option<&'a str>,
    pub device: DeviceSnapshot,
    pub vault: &'a Vault,
    pub expires: i64,
    pub id: &'a str,
    pub digest: &'a str,
}
impl PgWrite {
    pub async fn record_legacy(&mut self, l: &Locator, digest: &[u8], expires: i64) -> Result<()> {
        let w = self.context().wid();
        if self.signup_slot.is_some() || self.forward_owner.is_some() {
            return Err(CoreError::Forbidden);
        }
        if let Some(pin) = self.site_owner {
            pin.check(&l.issuer, &l.subject, l.wid, false)?;
        }
        if l.session.version == 0 || expires <= now() || l.wid == w {
            return Err(CoreError::Forbidden);
        }
        let sql = "INSERT INTO control.route(wid,kind,digest,target_wid,target,route_version,session_version,expires_at)
                   SELECT $1,'session',$2,$3,'N',i.version,$4,to_timestamp($5::bigint/1000.0)
                   FROM control.identity i
                   WHERE i.wid=$1 AND i.issuer=$6 AND i.subject=$7 AND i.target_wid=$3 AND i.revoked_at IS NULL
                   AND NOT EXISTS(SELECT FROM control.deleted_subjects
                   WHERE wid=$1 AND issuer=$6 AND subject=$7)
                   AND NOT EXISTS(SELECT FROM control.external_identities e
                   WHERE e.wid=$1 AND e.issuer=$6 AND e.subject=$7)
                   AND NOT EXISTS(SELECT FROM control.user_sessions
                   WHERE wid=$1 AND token_hash=encode($2,'hex'))
                   AND NOT EXISTS(SELECT FROM control.revocation
                   WHERE wid=$1 AND kind='session' AND digest=$2)";
        let n = sqlx::query(sql)
            .bind(w)
            .bind(digest)
            .bind(l.wid)
            .bind(l.session.version as i64)
            .bind(expires)
            .bind(&l.issuer)
            .bind(&l.subject)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if n != 1 {
            return Err(CoreError::Forbidden);
        }
        let sql = "INSERT INTO control.legacy_session(wid,digest,session_id,issuer,subject)
                   VALUES($1,$2,$3,$4,$5)";
        sqlx::query(sql)
            .bind(w)
            .bind(digest)
            .bind(&l.session.id)
            .bind(&l.issuer)
            .bind(&l.subject)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub async fn block_credential(&mut self, digest: &str, version: u64) -> Result<()> {
        let sql = "INSERT INTO control.revocation
                   VALUES($1,'session',decode($2,'hex'),$3,clock_timestamp())
                   ON CONFLICT DO NOTHING";
        sqlx::query(sql)
            .bind(self.context().wid())
            .bind(digest)
            .bind(version as i64)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub async fn block_subject(&mut self, l: &Locator) -> Result<()> {
        let sql = "UPDATE control.identity SET revoked_at=clock_timestamp(),version=version+1
                   WHERE wid=$1 AND issuer=$2 AND subject=$3 AND target_wid=$4 AND revoked_at IS NULL";
        let n = sqlx::query(sql)
            .bind(self.context().wid())
            .bind(&l.issuer)
            .bind(&l.subject)
            .bind(l.wid)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if n != 1 {
            return Err(CoreError::Conflict);
        }
        self.queue_identity("isolate", &l.wid.to_string()).await
    }
    pub async fn tombstone(&mut self, l: &Locator) -> Result<()> {
        sqlx::query(
            "INSERT INTO control.deleted_subjects VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
        )
        .bind(self.context().wid())
        .bind(&l.issuer)
        .bind(&l.subject)
        .bind(now())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        // A deleted account must not keep its Feishu user or groups claimed.
        self.purge_feishu(&l.issuer, &l.subject).await?;
        self.queue_identity("deleted", &l.wid.to_string()).await
    }
    pub async fn seen(&mut self, id: &str) -> Result<()> {
        let sql = "UPDATE control.client_sessions SET last_seen_at=$3
                   WHERE wid=$1 AND session_id=$2";
        sqlx::query(sql)
            .bind(self.context().wid())
            .bind(id)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    async fn flags(&mut self, internal: bool) -> Result<()> {
        let sql = "INSERT INTO control.account_flags
                   VALUES($1,'is_internal',$2,$3) ON CONFLICT(wid,key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at
                   WHERE account_flags.value<>excluded.value";
        sqlx::query(sql)
            .bind(self.context().wid())
            .bind(if internal { "1" } else { "0" })
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub async fn checked_session(&mut self, s: &Session, internal: bool) -> Result<()> {
        let sql = "UPDATE control.user_sessions SET status_checked_at=$4
                   WHERE wid=$1 AND id=$2 AND version=$3 AND revoked_at IS NULL AND expires_at>$4";
        let n = sqlx::query(sql)
            .bind(self.context().wid())
            .bind(&s.id)
            .bind(s.version as i64)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if n != 1 {
            if self.has_live_session(None, Some(&s.id)).await? {
                return Err(CoreError::Busy);
            }
            return Err(CoreError::Unauthorized);
        }
        self.flags(internal).await
    }
    pub async fn rotate(&mut self, s: &Active, next: &str, expires: i64) -> Result<()> {
        self.rotate_live(s, next, expires, now()).await
    }
    pub async fn promote_primary(&mut self, r: &Receipt) -> Result<()> {
        let s = self.primary_exchange(r).await?;
        self.rotate_live(&s, &r.replacement, r.expires, 0).await
    }
    async fn rotate_live(&mut self, s: &Active, next: &str, expires: i64, at: i64) -> Result<()> {
        self.lock_owner().await?;
        let w = self.context().wid();
        let sql = "UPDATE control.user_sessions SET token_hash=$4,expires_at=$5,status_checked_at=$6,version=version+1
                   WHERE wid=$1 AND id=$2 AND token_hash=$3 AND version=$7 AND revoked_at IS NULL AND expires_at>$8";
        let n = sqlx::query(sql)
            .bind(w)
            .bind(&s.session.id)
            .bind(&s.digest)
            .bind(next)
            .bind(expires)
            .bind(now())
            .bind(s.session.version as i64)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if n != 1 {
            let sql = "SELECT EXISTS(SELECT FROM control.user_sessions
                       WHERE wid=$1 AND id=$2 AND revoked_at IS NULL AND expires_at>$3)";
            let live: bool = sqlx::query_scalar(sql)
                .bind(w)
                .bind(&s.session.id)
                .bind(now())
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
            return Err(if live {
                error(409, "登录已刷新，请使用新凭据")
            } else {
                expired()
            });
        }
        self.block_credential(&s.digest, s.session.version).await?;
        self.seen(&s.session.id).await?;
        self.queue_identity(
            "rotated",
            &format!("{}:{}", s.session.id, s.session.version),
        )
        .await
    }
    pub async fn revoke_session(
        &mut self,
        id: &str,
        client_only: bool,
        keep: Option<&str>,
        vault: &Vault,
    ) -> Result<()> {
        let w = self.context().wid();
        let sql = "SELECT s.revoked_at,s.token_hash,s.version,s.upstream_session_ref,k.ciphertext FROM control.user_sessions s
                   LEFT JOIN control.identity_secrets k ON k.wid=s.wid AND k.id=s.upstream_session_ref
                   WHERE s.wid=$1 AND s.id=$2 AND s.workspace_id='personal' AND s.user_id='local-owner'
                   AND (NOT $3 OR EXISTS(SELECT FROM control.client_sessions c
                   WHERE c.wid=$1 AND c.session_id=s.id))
                   FOR UPDATE OF s";
        let row =
            sqlx::query_as::<_, (Option<i64>, String, i64, Option<String>, Option<String>)>(sql)
                .bind(w)
                .bind(id)
                .bind(client_only)
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?
                .ok_or(error(404, "客户端会话不存在"))?;
        if row.0.is_some() {
            return Ok(());
        }
        self.discard_refresh(&row.1, row.2 as u64).await?;
        self.block_credential(&row.1, row.2 as u64).await?;
        let sql = "UPDATE control.user_sessions SET revoked_at=$3,version=version+1
                   WHERE wid=$1 AND id=$2";
        sqlx::query(sql)
            .bind(w)
            .bind(id)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        self.queue_identity("revoked", id).await?;
        if let (Some(reference), Some(cipher)) = (row.3, row.4) {
            let prev = vault.open::<Upstream>(&cipher);
            if prev.is_err() {
                eprintln!("WARN: discarded damaged identity secret during local revocation");
            }
            if let Ok(prev) = prev
                && keep != Some(prev.cookie.as_str())
            {
                let sql="INSERT INTO control.identity_revocations(wid,session_id,secret_ref,next_attempt_at,expires_at)
                   VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING";
                sqlx::query(sql)
                    .bind(w)
                    .bind(id)
                    .bind(reference)
                    .bind(now())
                    .bind(prev.expires_at)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
            } else {
                sqlx::query("DELETE FROM control.identity_secrets WHERE wid=$1 AND id=$2")
                    .bind(w)
                    .bind(reference)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
            }
        }
        Ok(())
    }
    pub(super) async fn discard_refresh(&mut self, digest: &str, version: u64) -> Result<()> {
        let old:Option<String>=sqlx::query_scalar("DELETE FROM control.refresh_receipt WHERE wid=$1 AND previous=$2 RETURNING replacement")
            .bind(self.context().wid()).bind(digest).fetch_optional(self.connection()).await.map_err(db_error)?;
        if let Some(next) = old {
            self.block_credential(&next, version + 1).await?;
        }
        Ok(())
    }
    pub async fn logout_session_id(&mut self, digest: &str) -> Result<Option<String>> {
        sqlx::query_scalar("SELECT id FROM control.user_sessions WHERE wid=$1 AND token_hash=$2 AND protocol='native-v1' AND revoked_at IS NULL AND expires_at>$3")
            .bind(self.context().wid()).bind(digest).bind(now()).fetch_optional(self.connection()).await.map_err(db_error)
    }
    pub async fn sync_name(&mut self, display: Option<&str>, mail: Option<&str>) -> Result<()> {
        let w = self.context().wid();
        let sql = "SELECT display_name,email,nickname FROM control.users
                   WHERE wid=$1 AND id='local-owner' FOR UPDATE";
        let (old, stored, custom): (String, Option<String>, Option<String>) = sqlx::query_as(sql)
            .bind(w)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        let mail = mail
            .filter(|m| email(m))
            .or_else(|| display.filter(|s| email(s)))
            .map(str::trim)
            .or(stored.as_deref());
        let next = if custom.is_some_and(|s| !s.trim().is_empty()) {
            old.clone()
        } else {
            default_name(display.unwrap_or(&old), mail.unwrap_or_default())
        };
        let sql = "UPDATE control.users SET display_name=$2,email=$3,version=version+(display_name<>$2)::int
                   WHERE wid=$1 AND id='local-owner' AND (display_name<>$2 OR email IS DISTINCT FROM $3)";
        sqlx::query(sql)
            .bind(w)
            .bind(next)
            .bind(mail)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub async fn issue_session(&mut self, x: Issue<'_>) -> Result<()> {
        self.lock_owner().await?;
        let w = self.context().wid();
        let at = now();
        if self
            .session_owner(x.issuer, &x.upstream.subject, x.primary)
            .await?
            != x.primary
            || x.expires <= at
        {
            return Err(CoreError::Forbidden);
        }
        let sql = "DELETE FROM control.client_sessions c USING control.user_sessions s
                   WHERE c.wid=$1 AND s.wid=c.wid AND s.id=c.session_id AND (s.revoked_at IS NOT NULL OR s.expires_at<=$2)";
        sqlx::query(sql)
            .bind(w)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let mut active = self.identity_clients().await?;
        active.sort_by_key(|c| {
            (
                x.device.online.contains(&c.session_id),
                c.last_seen_at,
                c.created_at,
                c.session_id.clone(),
            )
        });
        let replaced =
            |c: &Client| x.instance.is_some() && x.instance == c.client_instance_hash.as_deref();
        let excess = active
            .iter()
            .filter(|c| !replaced(c))
            .count()
            .saturating_sub(9);
        for c in active
            .iter()
            .filter(|c| replaced(c))
            .chain(active.iter().filter(|c| !replaced(c)).take(excess))
        {
            self.revoke_session(&c.session_id, true, Some(&x.upstream.cookie), x.vault)
                .await?;
        }
        let reference = format!("identity-session:{}", x.id);
        sqlx::query("INSERT INTO control.identity_secrets VALUES($1,$2,$3)")
            .bind(w)
            .bind(&reference)
            .bind(x.vault.seal(x.upstream)?)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let sql = "INSERT INTO control.user_sessions(wid,id,workspace_id,user_id,token_hash,protocol,external_identity_id,upstream_session_ref,revocation_mode,status_checked_at,created_at,expires_at)
                   SELECT $1,$2,'personal','local-owner',$3,'native-v1',p.external_identity_id,$4,'native_status',$5,$5,$6 FROM control.identity_provider p
                   JOIN control.external_identities e ON e.wid=p.wid AND e.id=p.external_identity_id
                   WHERE p.wid=$1 AND p.connected AND p.version=$7 AND p.base_url=$8 AND e.subject=$9 AND e.status='active'";
        let n = sqlx::query(sql)
            .bind(w)
            .bind(x.id)
            .bind(x.digest)
            .bind(reference)
            .bind(at)
            .bind(x.expires)
            .bind(x.config_version)
            .bind(x.issuer)
            .bind(&x.upstream.subject)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if n != 1 {
            return Err(error(409, "登录事务已失效，请重新登录"));
        }
        let name = x
            .device
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(x.name);
        sqlx::query("INSERT INTO control.client_sessions VALUES($1,$2,$3,$4,$5)")
            .bind(w)
            .bind(x.id)
            .bind(name)
            .bind(at)
            .bind(x.instance)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        self.sync_name(Some(&x.upstream.display_name), x.upstream.email.as_deref())
            .await?;
        self.flags(x.upstream.is_internal).await?;
        self.queue_identity("login", x.id).await
    }
}

impl PgWrite {
    /// Only changes made by this transaction enter the recovery file. No
    /// passwords, session credentials or full provider responses leave PG.
    pub async fn protections(&mut self) -> Result<Vec<(String, String, i64)>> {
        let sql = "SELECT 'session',encode(digest,'hex'),version FROM control.revocation
                   WHERE wid=$1 AND kind='session' AND xmin=pg_current_xact_id()::text::xid
                   UNION ALL SELECT 'isolate',target_wid::text,version FROM control.identity
                   WHERE wid=$1 AND revoked_at IS NOT NULL AND xmin=pg_current_xact_id()::text::xid
                   UNION ALL SELECT 'deleted',i.target_wid::text,i.version FROM control.deleted_subjects d
                   JOIN control.identity i USING(wid,issuer,subject)
                   WHERE d.wid=$1 AND d.xmin=pg_current_xact_id()::text::xid
                   UNION ALL SELECT 'isolate',account_wid::text,route_epoch FROM control.account_route
                   WHERE wid=$1 AND state='disabled' AND xmin=pg_current_xact_id()::text::xid
                   UNION ALL SELECT 'deleted',a.account_wid::text,a.route_epoch FROM control.deleted_subjects d
                   JOIN control.account_route a USING(wid,issuer,subject)
                   WHERE d.wid=$1 AND d.xmin=pg_current_xact_id()::text::xid";
        sqlx::query_as(sql)
            .bind(self.context().wid())
            .fetch_all(self.connection())
            .await
            .map_err(db_error)
    }
    /// Resolve just the protected digests in this transaction, including
    /// tokens rotated since an ongoing stream was opened.
    pub async fn speech_revocations(&mut self, hashes: &[String]) -> Result<Vec<(Uuid, String)>> {
        sqlx::query_as(
            "SELECT DISTINCT r.target_wid,l.session_id
            FROM unnest($2::text[]) h(digest)
            JOIN control.legacy_session l ON l.wid=$1 AND l.digest=decode(h.digest,'hex')
            JOIN control.route r ON r.wid=l.wid AND r.kind=l.kind AND r.digest=l.digest
            WHERE r.target='N'
            UNION ALL
            SELECT s.wid,s.id FROM control.user_sessions s
            WHERE s.wid=$1 AND s.token_hash=ANY($2) AND s.protocol='native-v1'",
        )
        .bind(self.context().wid())
        .bind(hashes)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn revoke_legacy_client(&mut self, owner: &Locator, id: &str) -> Result<()> {
        let sql = "SELECT encode(l.digest,'hex'),r.session_version
                   FROM control.legacy_session l
                   JOIN control.route r USING(wid,kind,digest)
                   WHERE l.wid=$1 AND l.session_id=$2 AND r.target_wid=$3 AND l.issuer=$4 AND l.subject=$5 AND r.revoked_at IS NULL";
        let hashes: Vec<(String, i64)> = sqlx::query_as(sql)
            .bind(self.context().wid())
            .bind(id)
            .bind(owner.wid)
            .bind(&owner.issuer)
            .bind(&owner.subject)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        let Some(version) = hashes.iter().map(|(_, v)| *v).max() else {
            return Err(error(404, "客户端会话不存在"));
        };
        for (h, v) in hashes {
            self.discard_refresh(&h, v as u64).await?;
            self.block_credential(&h, v as u64).await?;
        }
        let reference =
            serde_json::to_string(&(owner.wid, id, version)).map_err(|_| CoreError::Internal)?;
        self.queue_identity("legacy_logout", &reference).await
    }
}
impl<M: Send> PgTx<M> {
    pub async fn desktop_bootstrap(&mut self, digest: &str) -> Result<bool> {
        if self.signup_slot.is_some() || self.forward_owner.is_some() {
            return Ok(false);
        }
        let sql = "SELECT EXISTS(SELECT FROM control.user_sessions s
                   JOIN control.memberships m USING(wid,workspace_id,user_id)
                   JOIN control.workspaces w ON w.wid=s.wid AND w.id=s.workspace_id
                   JOIN control.users u ON u.wid=s.wid AND u.id=s.user_id
                   WHERE s.wid=$1 AND s.id='desktop-owner' AND s.protocol='local' AND s.user_id='local-owner' AND s.workspace_id='personal'
                   AND s.token_hash=$2 AND s.expires_at>$3 AND s.revoked_at IS NULL AND u.status='active' AND w.status='active' AND m.status='active')";
        sqlx::query_scalar(sql)
            .bind(self.context().wid())
            .bind(digest)
            .bind(now())
            .fetch_one(self.connection())
            .await
            .map_err(db_error)
    }
}

impl PgWrite {
    pub async fn claim_identity_change(
        &mut self,
    ) -> Result<Option<core_domain::domains::identity::Change>> {
        Ok(self
            .claim_available_change(
                &[],
                &[],
                &[],
                &[],
                &tokio_util::sync::CancellationToken::new(),
                Uuid::new_v4(),
            )
            .await?
            .map(|(change, _)| change))
    }
    /// Within a workspace, delivered sessions and undelivered grants have
    /// independent FIFO queues. Both respect older holds. A hold only waits
    /// for older holds, never for actions blocked by the deletion itself.
    pub async fn claim_available_change(
        &mut self,
        unavailable: &[&str],
        unavailable_logouts: &[Uuid],
        unavailable_holds: &[Uuid],
        unavailable_grants: &[Uuid],
        stop: &tokio_util::sync::CancellationToken,
        attempt: Uuid,
    ) -> Result<Option<(core_domain::domains::identity::Change, Option<Uuid>)>> {
        if stop.is_cancelled() {
            return Ok(None);
        }
        let sql = "SELECT f.id,f.kind,f.ref,s.version,c.client_instance_hash,f.legacy_target FROM control.identity_effect f
                   LEFT JOIN control.user_sessions s ON f.wid=s.wid AND s.id=f.ref
                   LEFT JOIN control.client_sessions c ON c.wid=s.wid AND c.session_id=s.id
                   WHERE f.wid=$1 AND f.state='ready' AND NOT f.paused AND f.due_ms<=$2 AND f.kind IN ('legacy_logout','rotation_log','legacy_hold','login','revoked','rotated','deleted','isolate','profile')
                   AND NOT (f.kind = ANY($3::text[]))
                   AND (f.legacy_target IS NULL OR (
                     NOT (f.legacy_target=ANY(CASE WHEN f.kind='legacy_hold' THEN $5::uuid[]
                        WHEN starts_with(f.id,'grant_logout:') THEN $6::uuid[] ELSE $4::uuid[] END))
                     AND NOT EXISTS (SELECT FROM control.identity_effect older
                        WHERE older.wid=f.wid AND older.legacy_target=f.legacy_target
                        AND older.legacy_target IS NOT NULL AND older.state IN ('ready','sending','unknown')
                        AND (older.kind='legacy_hold' OR (f.kind<>'legacy_hold' AND
                            starts_with(older.id,'grant_logout:')=starts_with(f.id,'grant_logout:')))
                        AND older.queue_no<f.queue_no)))
                   ORDER BY f.queue_no LIMIT 1
                   FOR UPDATE OF f SKIP LOCKED";
        let row = sqlx::query_as::<
            _,
            (
                String,
                String,
                String,
                Option<i64>,
                Option<String>,
                Option<Uuid>,
            ),
        >(sql)
        .bind(self.context().wid())
        .bind(now())
        .bind(unavailable)
        .bind(unavailable_logouts)
        .bind(unavailable_holds)
        .bind(unavailable_grants)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some((id, kind, reference, session_version, instance, target)) = row else {
            return Ok(None);
        };
        if stop.is_cancelled() {
            return Ok(None);
        }
        let sql = "UPDATE control.identity_effect SET state='sending',updated_at=$3,dispatch_id=$4,dispatch_result=NULL
                   WHERE wid=$1 AND id=$2";
        sqlx::query(sql)
            .bind(self.context().wid())
            .bind(&id)
            .bind(now())
            .bind(attempt)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        // Rotation effect keys include the preceding version for deduplication.
        // Session IDs themselves may contain colons.
        let reference = if kind == "rotated" {
            reference
                .rsplit_once(':')
                .filter(|(_, v)| v.parse::<u64>().is_ok())
                .map(|(sid, _)| sid.to_owned())
                .unwrap_or(reference)
        } else {
            reference
        };
        let facts = if matches!(kind.as_str(), "login" | "rotated" | "revoked") {
            self.session_facts(&reference).await?
        } else {
            None
        };
        let session_version = facts.as_ref().map(|f| f.version).or(session_version);
        let instance = facts.as_ref().and_then(|f| f.machine.clone()).or(instance);
        Ok(Some((
            core_domain::domains::identity::Change {
                facts,
                id,
                kind,
                reference,
                session_version,
                instance,
            },
            target,
        )))
    }
}

impl PgWrite {
    /// Bootstrap is loopback-only. Even a valid operator cannot attach an
    /// existing legacy subject or reopen a tombstoned account as primary.
    pub async fn link_owner(
        &mut self,
        credential: &str,
        cfg: &Provider,
        subject: &str,
        vault: &Vault,
    ) -> Result<()> {
        self.lock_owner().await?;
        let w = self.context().wid();
        if self.site_owner.is_some()
            || self.signup_slot.is_some()
            || self.forward_owner.is_some()
            || cfg.connected
            || !self.desktop_bootstrap(credential).await?
        {
            return Err(error(403, "本机登录已失效"));
        }
        let id = Uuid::new_v4().to_string();
        let sql = "INSERT INTO control.external_identities(wid,id,user_id,protocol,issuer,subject,status,created_at)
                   SELECT $1,$2,'local-owner','native-v1',$3,$4,'active',$5
                   WHERE NOT EXISTS(SELECT FROM control.identity
                   WHERE wid=$1 AND issuer=$3 AND subject=$4)
                   AND NOT EXISTS(SELECT FROM control.deleted_subjects
                   WHERE wid=$1 AND issuer=$3 AND subject=$4)";
        let n = sqlx::query(sql)
            .bind(w)
            .bind(&id)
            .bind(&cfg.base)
            .bind(subject)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if n != 1 {
            return Err(CoreError::Forbidden);
        }
        let sql = "UPDATE control.identity_provider SET external_identity_id=$2,connected=true,version=version+1
                   WHERE wid=$1 AND id=1 AND NOT connected AND version=$3";
        let changed = sqlx::query(sql)
            .bind(w)
            .bind(id)
            .bind(cfg.version)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if changed != 1 {
            return Err(CoreError::Conflict);
        }
        let sql = "SELECT id FROM control.user_sessions
                   WHERE wid=$1 AND protocol='local' AND id<>'desktop-owner' AND revoked_at IS NULL";
        let old: Vec<String> = sqlx::query_scalar(sql)
            .bind(w)
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        for session in old {
            self.revoke_session(&session, false, None, vault).await?;
        }
        let sql = "UPDATE control.client_invites SET consumed_at=$2
                   WHERE wid=$1 AND consumed_at IS NULL";
        sqlx::query(sql)
            .bind(w)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
}

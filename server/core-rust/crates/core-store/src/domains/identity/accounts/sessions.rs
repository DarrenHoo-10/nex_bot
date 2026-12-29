use super::*;
use core_wire::domains::identity::Upstream;

pub struct ResolvedAccountSession {
    pub account_wid: Uuid,
    pub state: AccountRouteState,
    pub route_epoch: i64,
    pub active: Active,
}

pub struct AccountClient<'a> {
    pub name: &'a str,
    pub last_seen_at: i64,
    pub client_instance_hash: Option<&'a str>,
}

pub struct IssueAccountSession<'a> {
    pub issuer: &'a str,
    pub upstream: &'a Upstream,
    pub vault: &'a Vault,
    pub session_id: &'a str,
    pub token_hash: &'a str,
    pub workspace_id: &'a str,
    pub user_id: &'a str,
    pub external_identity_id: &'a str,
    pub expires_at: i64,
    pub client: Option<AccountClient<'a>>,
}

/// Frozen SQLite values. The importer must verify owner/membership status
/// and supply the ciphertext readable by G. Local and OIDC records can be
/// retained, but never authenticate as a native-v1 upstream session.
pub struct ImportedAccountSession<'a> {
    pub issuer: &'a str,
    pub subject: &'a str,
    pub session_id: &'a str,
    pub token_hash: &'a str,
    pub workspace_id: &'a str,
    pub user_id: &'a str,
    pub protocol: &'a str,
    pub external_identity_id: Option<&'a str>,
    pub upstream_session_ref: Option<&'a str>,
    pub revocation_mode: &'a str,
    pub status_checked_at: Option<i64>,
    pub created_at: i64,
    pub expires_at: i64,
    pub revoked_at: Option<i64>,
    pub version: i64,
    pub ciphertext: Option<&'a str>,
    pub client: Option<AccountClient<'a>>,
}

impl<M: Send> PgTx<M> {
    pub async fn list_account_session_digests(&mut self, account: Uuid) -> Result<Vec<String>> {
        sqlx::query_scalar(
            "SELECT token_hash FROM control.account_sessions
             WHERE wid=$1 AND account_wid=$2 AND revoked_at IS NULL AND expires_at>$3",
        )
        .bind(self.unified_wid()?)
        .bind(account)
        .bind(now())
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn owns_login_transaction(&mut self, id: &str) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.login_transactions WHERE wid=$1 AND id=$2)",
        )
        .bind(self.unified_wid()?)
        .bind(id)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    pub async fn account_clients(&mut self, account: Uuid) -> Result<Vec<Client>> {
        sqlx::query("SELECT id,client_name,client_instance_hash,last_seen_at,created_at,expires_at
            FROM control.account_sessions WHERE wid=$1 AND account_wid=$2 AND client_name IS NOT NULL
            AND revoked_at IS NULL AND expires_at>$3 ORDER BY created_at DESC")
            .bind(self.unified_wid()?).bind(account).bind(now())
            .fetch_all(self.connection()).await.map_err(db_error)?.into_iter().map(|r| Ok(Client {
                session_id:r.try_get("id").map_err(db_error)?,
                name:r.try_get("client_name").map_err(db_error)?,
                client_instance_hash:r.try_get("client_instance_hash").map_err(db_error)?,
                last_seen_at:r.try_get("last_seen_at").map_err(db_error)?,
                created_at:r.try_get("created_at").map_err(db_error)?,
                expires_at:r.try_get("expires_at").map_err(db_error)?,
                revoked_at:None,
            })).collect()
    }

    pub async fn account_session_facts(
        &mut self,
        account: Uuid,
        session: &Session,
    ) -> Result<Option<Facts>> {
        let Some(live) = self.lookup_account_session_by_id(account, session).await? else {
            return Ok(None);
        };
        if live.state != AccountRouteState::Active {
            return Err(CoreError::Busy);
        }
        let (machine,internal) = sqlx::query_as("SELECT s.client_instance_hash,a.is_internal
            FROM control.account_sessions s JOIN control.account_route a USING(wid,account_wid)
            WHERE s.wid=$1 AND s.account_wid=$2 AND s.id=$3 AND s.version=$4 AND s.revoked_at IS NULL AND a.state='active'")
            .bind(self.unified_wid()?).bind(account).bind(&session.id).bind(session.version as i64)
            .fetch_one(self.connection()).await.map_err(db_error)?;
        Ok(Some(Facts {
            session: session.id.clone(),
            version: session.version as i64,
            expires: live.active.expires,
            revoked: None,
            name: live.active.name,
            machine,
            internal,
        }))
    }

    pub async fn lookup_account_session_by_digest(
        &mut self,
        digest_hex: &str,
    ) -> Result<Option<ResolvedAccountSession>> {
        if !valid_digest(digest_hex) {
            return Err(CoreError::Invalid);
        }
        self.account_session(Some(digest_hex), None, None).await
    }

    pub async fn lookup_account_session_by_id(
        &mut self,
        account_wid: Uuid,
        session: &Session,
    ) -> Result<Option<ResolvedAccountSession>> {
        self.account_session(None, Some(account_wid), Some(session))
            .await
    }

    async fn account_session(
        &mut self,
        digest: Option<&str>,
        account_wid: Option<Uuid>,
        session: Option<&Session>,
    ) -> Result<Option<ResolvedAccountSession>> {
        let row = sqlx::query(
            "SELECT a.account_wid,a.state,a.route_epoch,a.issuer,a.subject,s.id,s.version,s.token_hash,
                    s.expires_at,s.ciphertext,s.client_name,s.last_seen_at
             FROM control.account_sessions s JOIN control.account_route a USING(wid,account_wid)
             WHERE s.wid=$1 AND (s.token_hash=$2 OR (s.account_wid=$3 AND s.id=$4 AND s.version=$5))
               AND s.protocol='native-v1' AND s.revoked_at IS NULL AND s.expires_at>$6
               AND NOT EXISTS(SELECT FROM control.revocation v WHERE v.wid=s.wid AND v.kind='session' AND v.digest=decode(s.token_hash,'hex'))
               AND NOT EXISTS(SELECT FROM control.deleted_subjects d WHERE d.wid=a.wid AND d.issuer=a.issuer AND d.subject=a.subject)
               AND NOT EXISTS(SELECT FROM control.identity i WHERE i.wid=a.wid AND i.issuer=a.issuer AND i.subject=a.subject AND i.revoked_at IS NOT NULL)")
            .bind(self.unified_wid()?).bind(digest).bind(account_wid).bind(session.map(|s|s.id.as_str()))
            .bind(session.map(|s|i64::try_from(s.version).unwrap_or(-1))).bind(now())
            .fetch_optional(self.connection()).await.map_err(db_error)?;
        row.map(|row| {
            Ok(ResolvedAccountSession {
                account_wid: row.try_get("account_wid").map_err(db_error)?,
                state: AccountRouteState::read(&row)?,
                route_epoch: row.try_get("route_epoch").map_err(db_error)?,
                active: Active {
                    issuer: row.try_get("issuer").map_err(db_error)?,
                    subject: row.try_get("subject").map_err(db_error)?,
                    session: Session {
                        id: row.try_get("id").map_err(db_error)?,
                        version: row.try_get::<i64, _>("version").map_err(db_error)? as u64,
                    },
                    digest: row.try_get("token_hash").map_err(db_error)?,
                    name: row.try_get("client_name").map_err(db_error)?,
                    last_seen: row.try_get("last_seen_at").map_err(db_error)?,
                    expires: row.try_get("expires_at").map_err(db_error)?,
                    cipher: row.try_get("ciphertext").map_err(db_error)?,
                },
            })
        })
        .transpose()
    }
}

impl PgWrite {
    pub async fn issue_account_session(
        &mut self,
        account_wid: Uuid,
        issue: IssueAccountSession<'_>,
    ) -> Result<()> {
        self.issue_account_session_with_devices(account_wid, issue, &Default::default())
            .await
    }

    pub async fn issue_account_session_with_devices(
        &mut self,
        account_wid: Uuid,
        issue: IssueAccountSession<'_>,
        online: &std::collections::BTreeSet<String>,
    ) -> Result<()> {
        let at = now();
        if issue.expires_at <= at || issue.upstream.expires_at <= at {
            return Err(CoreError::Unauthorized);
        }
        let reference = format!("identity-session:{}", issue.session_id);
        let cipher = issue.vault.seal(issue.upstream)?;
        let instance = issue.client.as_ref().and_then(|c| c.client_instance_hash);
        self.insert_account_session(
            account_wid,
            ImportedAccountSession {
                issuer: issue.issuer,
                subject: &issue.upstream.subject,
                session_id: issue.session_id,
                token_hash: issue.token_hash,
                workspace_id: issue.workspace_id,
                user_id: issue.user_id,
                protocol: "native-v1",
                external_identity_id: Some(issue.external_identity_id),
                upstream_session_ref: Some(&reference),
                revocation_mode: "native_status",
                status_checked_at: Some(at),
                created_at: at,
                expires_at: issue.expires_at,
                revoked_at: None,
                version: 1,
                ciphertext: Some(&cipher),
                client: issue.client,
            },
            Some(issue.upstream.is_internal),
        )
        .await?;
        // insert_account_session holds the account route lock. Count after
        // the insert, so concurrent issuances cannot each take the last slot.
        self.limit_account_clients(
            account_wid,
            issue.session_id,
            instance,
            online,
            issue.upstream,
            issue.vault,
        )
        .await?;
        self.queue_account_change(account_wid, "login", issue.session_id)
            .await
    }

    // Caller holds the account route lock. As in single-owner mode, replace
    // the same machine on login, then evict offline clients before online ones.
    pub(super) async fn limit_account_clients(
        &mut self,
        account: Uuid,
        current: &str,
        instance: Option<&str>,
        online: &std::collections::BTreeSet<String>,
        upstream: &Upstream,
        vault: &Vault,
    ) -> Result<()> {
        let mut clients = self.account_clients(account).await?;
        let slots = if clients.iter().any(|c| c.session_id == current) {
            9
        } else {
            10
        };
        clients.retain(|c| c.session_id != current);
        clients.sort_by_key(|c| {
            (
                online.contains(&c.session_id),
                c.last_seen_at,
                c.created_at,
                c.session_id.clone(),
            )
        });
        let (replaced, rest): (Vec<_>, Vec<_>) = clients
            .into_iter()
            .partition(|c| instance.is_some() && c.client_instance_hash.as_deref() == instance);
        let excess = rest.len().saturating_sub(slots);
        for old in replaced.into_iter().chain(rest.into_iter().take(excess)) {
            self.revoke_account_session_except(
                account,
                &old.session_id,
                true,
                vault,
                Some(&upstream.cookie),
            )
            .await?;
        }
        Ok(())
    }

    pub async fn import_account_session(
        &mut self,
        account_wid: Uuid,
        record: ImportedAccountSession<'_>,
    ) -> Result<()> {
        self.insert_account_session(account_wid, record, None).await
    }

    // Serialize issuance with account state changes. Allow staging sessions
    // before activation, but never issue against a drained/disabled binding.
    async fn insert_account_session(
        &mut self,
        account_wid: Uuid,
        r: ImportedAccountSession<'_>,
        internal: Option<bool>,
    ) -> Result<()> {
        let wid = self.unified_wid()?;
        if !valid_digest(r.token_hash)
            || r.session_id.is_empty()
            || r.workspace_id.is_empty()
            || r.user_id.is_empty()
            || r.version < 1
            || r.expires_at <= r.created_at
        {
            return Err(CoreError::Invalid);
        }
        let sql = "INSERT INTO control.account_sessions
                (wid,account_wid,id,workspace_id,user_id,token_hash,protocol,external_identity_id,
                 upstream_session_ref,revocation_mode,status_checked_at,created_at,expires_at,
                 revoked_at,version,ciphertext,client_name,last_seen_at,client_instance_hash)
             SELECT a.wid,a.account_wid,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21
             FROM control.account_route a
             WHERE a.wid=$1 AND a.account_wid=$2 AND a.issuer=$3 AND a.subject=$4
               AND ($22 OR a.state='active')
               AND NOT EXISTS(SELECT FROM control.deleted_subjects d WHERE d.wid=a.wid AND d.issuer=a.issuer AND d.subject=a.subject)
               AND NOT EXISTS(SELECT FROM control.identity i WHERE i.wid=a.wid AND i.issuer=a.issuer AND i.subject=a.subject AND i.revoked_at IS NOT NULL)
               AND ($16::bigint IS NOT NULL OR NOT EXISTS(
                 SELECT FROM control.revocation v WHERE v.wid=a.wid AND v.kind='session' AND v.digest=decode($8,'hex')))
             FOR UPDATE OF a";
        let client = r.client.as_ref();
        let n = sqlx::query(sql)
            .bind(wid)
            .bind(account_wid)
            .bind(r.issuer)
            .bind(r.subject)
            .bind(r.session_id)
            .bind(r.workspace_id)
            .bind(r.user_id)
            .bind(r.token_hash)
            .bind(r.protocol)
            .bind(r.external_identity_id)
            .bind(r.upstream_session_ref)
            .bind(r.revocation_mode)
            .bind(r.status_checked_at)
            .bind(r.created_at)
            .bind(r.expires_at)
            .bind(r.revoked_at)
            .bind(r.version)
            .bind(r.ciphertext)
            .bind(client.map(|c| c.name))
            .bind(client.map(|c| c.last_seen_at))
            .bind(client.and_then(|c| c.client_instance_hash))
            .bind(internal.is_none())
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if n != 1 {
            return Err(CoreError::Forbidden);
        }
        if let Some(value) = internal {
            self.set_account_internal(account_wid, value).await?;
        }
        Ok(())
    }

    async fn set_account_internal(&mut self, account_wid: Uuid, internal: bool) -> Result<()> {
        sqlx::query("UPDATE control.account_route SET is_internal=$3 WHERE wid=$1 AND account_wid=$2 AND is_internal<>$3")
            .bind(self.unified_wid()?).bind(account_wid).bind(internal)
            .execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }

    pub async fn rename_account_client(
        &mut self,
        account_wid: Uuid,
        session_id: &str,
        machine: Option<&str>,
        name: &str,
    ) -> Result<()> {
        if session_id.is_empty() || name.trim().is_empty() || name.encode_utf16().count() > 100 {
            return Err(CoreError::Invalid);
        }
        let changed = sqlx::query(
            "UPDATE control.account_sessions s SET client_name=$5
             FROM control.account_route a
             WHERE s.wid=$1 AND s.account_wid=$2 AND s.id=$3
               AND a.wid=s.wid AND a.account_wid=s.account_wid AND a.state='active'
               AND ($4::text IS NULL OR s.client_instance_hash=$4)
               AND s.client_name IS NOT NULL AND s.revoked_at IS NULL AND s.expires_at>$6
               AND NOT EXISTS(SELECT FROM control.revocation v WHERE v.wid=s.wid
                 AND v.kind='session' AND v.digest=decode(s.token_hash,'hex'))",
        )
        .bind(self.unified_wid()?)
        .bind(account_wid)
        .bind(session_id)
        .bind(machine)
        .bind(name)
        .bind(now())
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if changed != 1 {
            return Err(CoreError::NotFound);
        }
        Ok(())
    }

    pub async fn touch_account_session_seen(
        &mut self,
        account_wid: Uuid,
        session_id: &str,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE control.account_sessions SET last_seen_at=greatest(last_seen_at,$4)
                     WHERE wid=$1 AND account_wid=$2 AND id=$3 AND client_name IS NOT NULL
                       AND revoked_at IS NULL AND expires_at>$4",
        )
        .bind(self.unified_wid()?)
        .bind(account_wid)
        .bind(session_id)
        .bind(now())
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }

    pub async fn mark_account_session_checked(
        &mut self,
        account_wid: Uuid,
        session: &Session,
        is_internal: bool,
    ) -> Result<()> {
        let sql = "UPDATE control.account_sessions s SET status_checked_at=$5
             WHERE s.wid=$1 AND s.account_wid=$2 AND s.id=$3 AND s.version=$4 AND s.protocol='native-v1'
               AND s.revoked_at IS NULL AND s.expires_at>$5
               AND NOT EXISTS(SELECT FROM control.revocation v WHERE v.wid=s.wid
                 AND v.kind='session' AND v.digest=decode(s.token_hash,'hex'))";
        let n = sqlx::query(sql)
            .bind(self.unified_wid()?)
            .bind(account_wid)
            .bind(&session.id)
            .bind(i64::try_from(session.version).map_err(|_| CoreError::Invalid)?)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if n != 1 {
            return Err(CoreError::Unauthorized);
        }
        self.set_account_internal(account_wid, is_internal).await
    }

    pub async fn revoke_account_session(
        &mut self,
        account_wid: Uuid,
        session_id: &str,
        client_only: bool,
        vault: &Vault,
    ) -> Result<()> {
        self.revoke_account_session_except(account_wid, session_id, client_only, vault, None)
            .await
    }

    async fn revoke_account_session_except(
        &mut self,
        account_wid: Uuid,
        session_id: &str,
        client_only: bool,
        vault: &Vault,
        keep_cookie: Option<&str>,
    ) -> Result<()> {
        let wid = self.unified_wid()?;
        let row = sqlx::query(
            "SELECT s.revoked_at,s.token_hash,s.version,s.ciphertext,s.protocol,a.subject
             FROM control.account_sessions s JOIN control.account_route a USING(wid,account_wid)
             WHERE s.wid=$1 AND s.account_wid=$2 AND s.id=$3 AND (NOT $4 OR s.client_name IS NOT NULL)
             FOR UPDATE OF s")
            .bind(wid).bind(account_wid).bind(session_id).bind(client_only)
            .fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        if row
            .try_get::<Option<i64>, _>("revoked_at")
            .map_err(db_error)?
            .is_some()
        {
            return Ok(());
        }
        let digest: &str = row.try_get("token_hash").map_err(db_error)?;
        let version = row.try_get::<i64, _>("version").map_err(db_error)? as u64;
        let pending: Option<String> = sqlx::query_scalar(
            "DELETE FROM control.refresh_receipt
             WHERE wid=$1 AND target_wid=$2 AND session_id=$3 AND version=$4 AND previous=$5
             RETURNING replacement",
        )
        .bind(wid)
        .bind(account_wid)
        .bind(session_id)
        .bind(version as i64)
        .bind(digest)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let Some(replacement) = pending {
            self.block_credential(&replacement, version + 1).await?;
        }
        self.block_credential(digest, version).await?;
        let at = now();
        sqlx::query(
            "UPDATE control.account_sessions SET revoked_at=$4,version=version+1,ciphertext=NULL
                     WHERE wid=$1 AND account_wid=$2 AND id=$3",
        )
        .bind(wid)
        .bind(account_wid)
        .bind(session_id)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        self.queue_account_change(account_wid, "revoked", session_id)
            .await?;

        // Reuse the existing one-shot upstream revocation worker. A damaged
        // cookie must never prevent the local revocation from committing.
        if row.try_get::<&str, _>("protocol").map_err(db_error)? == "native-v1"
            && let Some(cipher) = row
                .try_get::<Option<&str>, _>("ciphertext")
                .map_err(db_error)?
            && let Ok(upstream) = vault.open::<Upstream>(cipher)
            && keep_cookie != Some(upstream.cookie.as_str())
            && upstream.subject == row.try_get::<&str, _>("subject").map_err(db_error)?
            && upstream.expires_at > at
        {
            let reference = format!("account:{account_wid}:{}", Uuid::new_v4());
            sqlx::query("INSERT INTO control.identity_secrets(wid,id,ciphertext) VALUES($1,$2,$3)")
                .bind(wid)
                .bind(format!("identity-session:grant:{reference}"))
                .bind(cipher)
                .execute(self.connection())
                .await
                .map_err(db_error)?;
            sqlx::query(
                "INSERT INTO control.identity_effect(wid,id,kind,ref,state,updated_at,valid_until)
                         VALUES($1,'register_revoke:'||$2,'register_revoke',$2,'ready',$3,$4)",
            )
            .bind(wid)
            .bind(reference)
            .bind(at)
            .bind(upstream.expires_at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
            self.notify_on_commit("identity.maintenance");
        }
        Ok(())
    }
}

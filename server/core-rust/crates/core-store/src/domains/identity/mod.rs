//! Scoped identity queries and the shared durable protection journal.
pub mod protection;
use crate::{
    ReadTx,
    postgres::{PgTx, PgWrite, db_error},
};
use core_domain::{CoreError, Result, access::Session, domains::identity::*};
use core_wire::{
    domains::identity::{Client, Profile},
    public::{NicknameQuota, QuotaWindow},
};
use serde_json::Value;
use uuid::Uuid;
mod accounts;
pub use accounts::*;
mod ports;
mod projection;
pub use ports::*;
mod challenges;
mod dispatch;
mod grants;
pub use dispatch::{DispatchOutcome, DispatchReceipt};
mod directory;
mod links;
mod recovery;
mod resolution;
pub use recovery::Receipt;
pub use resolution::InteractiveReceipt;
mod resources;
mod sessions;
mod signup;
pub use challenges::*;
pub use resources::Resource;
pub use sessions::*;
pub use signup::SIGNUP_REGISTER_KIND;
pub(crate) use signup::SignupSlotPin;

pub struct Provider {
    pub base: String,
    pub name: String,
    pub connected: bool,
    pub version: i64,
}
pub struct Active {
    pub issuer: String,
    pub session: Session,
    pub name: Option<String>,
    pub expires: i64,
    pub cipher: String,
    pub subject: String,
    pub digest: String,
    pub last_seen: Option<i64>,
}
pub struct Locator {
    pub wid: Uuid,
    pub session: Session,
    pub issuer: String,
    pub subject: String,
}
impl<M: Send> PgTx<M> {
    pub async fn provider(&mut self) -> Result<Provider> {
        let sql = "SELECT base_url,display_name,connected,version FROM control.identity_provider
                   WHERE wid=$1 AND id=1";
        let (base, name, connected, version) = sqlx::query_as(sql)
            .bind(self.context().wid())
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or(error(409, "请先在主设备设置用户中心地址"))?;
        Ok(Provider {
            base,
            name,
            connected,
            version,
        })
    }
    /// Either a legacy token hash (G) or the exact session id and version
    /// reported by W. A client_sessions association is intentionally optional.
    pub async fn primary(
        &mut self,
        digest: Option<&str>,
        session: Option<&Session>,
    ) -> Result<Option<Active>> {
        let active = self.primary_at(digest, session, now()).await?;
        // A missing joined row does not prove a logout. A rotated or
        // incompletely loaded account must not trigger a client reset.
        if active.is_none()
            && self
                .has_live_session(digest, session.map(|x| x.id.as_str()))
                .await?
        {
            return Err(CoreError::Busy);
        }
        Ok(active)
    }
    pub(super) async fn has_live_session(
        &mut self,
        digest: Option<&str>,
        id: Option<&str>,
    ) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM control.user_sessions s WHERE s.wid=$1
            AND (s.token_hash=$2 OR s.id=$3) AND s.protocol='native-v1' AND s.revoked_at IS NULL AND s.expires_at>$4
            AND NOT EXISTS(SELECT FROM control.revocation r WHERE r.wid=s.wid AND r.kind='session' AND r.digest=decode(s.token_hash,'hex')))")
            .bind(self.context().wid()).bind(digest).bind(id).bind(now()).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn primary_exchange(&mut self, r: &Receipt) -> Result<Active> {
        self.primary_at(Some(&r.previous), None, 0)
            .await?
            .filter(|s| s.session == r.session)
            .ok_or(CoreError::Unauthorized)
    }
    async fn primary_at(
        &mut self,
        digest: Option<&str>,
        session: Option<&Session>,
        at: i64,
    ) -> Result<Option<Active>> {
        let sql = "SELECT s.id,s.version,c.name,s.expires_at,k.ciphertext,e.subject,s.token_hash,c.last_seen_at,e.issuer,e.id
                   FROM control.user_sessions s
                   JOIN control.memberships m USING(wid,workspace_id,user_id)
                   JOIN control.users u ON u.wid=s.wid AND u.id=s.user_id
                   JOIN control.workspaces w ON w.wid=s.wid AND w.id=s.workspace_id AND w.owner_user_id=u.id
                   JOIN control.external_identities e ON e.wid=s.wid AND e.id=s.external_identity_id AND e.user_id=u.id
                   JOIN control.identity_provider p ON p.wid=e.wid AND p.external_identity_id=e.id AND p.base_url=e.issuer
                   JOIN control.identity_secrets k ON k.wid=s.wid AND k.id=s.upstream_session_ref
                   LEFT JOIN control.client_sessions c ON c.wid=s.wid AND c.session_id=s.id
                   WHERE s.wid=$1 AND (s.token_hash=$2 OR (s.id=$3 AND s.version=$4))
                   AND s.protocol='native-v1' AND s.revoked_at IS NULL AND s.expires_at>$5
                   AND s.workspace_id='personal' AND s.user_id='local-owner' AND p.connected
                   AND m.status='active' AND u.status='active' AND w.status='active' AND e.status='active'
                   AND NOT EXISTS(SELECT FROM control.deleted_subjects d
                   WHERE d.wid=s.wid AND d.issuer=e.issuer AND d.subject=e.subject)
                   AND NOT EXISTS(SELECT FROM control.identity i
                   WHERE i.wid=s.wid AND i.issuer=e.issuer AND i.subject=e.subject AND i.revoked_at IS NOT NULL)
                   AND NOT EXISTS(SELECT FROM control.revocation r
                   WHERE r.wid=s.wid AND r.kind='session' AND r.digest=decode(s.token_hash,'hex'))";
        let row = sqlx::query_as::<
            _,
            (
                String,
                i64,
                Option<String>,
                i64,
                String,
                String,
                String,
                Option<i64>,
                String,
                String,
            ),
        >(sql)
        .bind(self.context().wid())
        .bind(digest)
        .bind(session.map(|s| s.id.as_str()))
        .bind(session.map(|s| i64::try_from(s.version).unwrap_or(-1)))
        .bind(at)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        if let (Some(pin), Some((_, _, _, _, _, subject, _, _, issuer, _))) =
            (self.site_owner, &row)
            && !pin.selected(issuer, subject)?
        {
            return Err(CoreError::Forbidden);
        }
        if let (Some(pin), Some((_, _, _, _, _, subject, _, _, issuer, _))) =
            (self.forward_owner, &row)
            && !pin.selected(issuer, subject)?
        {
            return Err(CoreError::Forbidden);
        }
        if self.signup_slot.is_some()
            && let Some((_, _, _, _, _, subject, _, _, issuer, ext_id)) = &row
        {
            self.verify_signup_bound_identity(issuer, subject, ext_id)
                .await?;
        }
        Ok(row.map(
            |(id, version, name, expires, cipher, subject, digest, last_seen, issuer, _)| Active {
                issuer,
                session: Session {
                    id,
                    version: version as u64,
                },
                name,
                expires,
                cipher,
                subject,
                digest,
                last_seen,
            },
        ))
    }
    pub async fn legacy(&mut self, digest: &[u8]) -> Result<Option<Locator>> {
        self.legacy_at(digest, now()).await
    }
    pub async fn legacy_exchange(&mut self, r: &Receipt) -> Result<Locator> {
        let bytes: Vec<u8> = sqlx::query_scalar("SELECT decode($1,'hex')")
            .bind(&r.previous)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        self.legacy_at(&bytes, 0)
            .await?
            .filter(|l| l.wid == r.target && l.session == r.session)
            .ok_or(CoreError::Unauthorized)
    }
    const LIVE_LEGACY: &str = "FROM control.route r
                   JOIN control.legacy_session l USING(wid,kind,digest)
                   JOIN control.identity i ON i.wid=r.wid AND i.issuer=l.issuer AND i.subject=l.subject AND i.target_wid=r.target_wid
                   WHERE r.wid=$1 AND r.kind='session' AND r.target='N' AND r.revoked_at IS NULL AND r.expires_at>to_timestamp($3::bigint/1000.0)
                   AND i.revoked_at IS NULL AND i.version=r.route_version AND r.session_version>0
                   AND NOT EXISTS(SELECT FROM control.external_identities e
                   WHERE e.wid=i.wid AND e.issuer=i.issuer AND e.subject=i.subject)
                   AND NOT EXISTS(SELECT FROM control.revocation v
                   WHERE v.wid=r.wid AND v.kind=r.kind AND v.digest=r.digest)
                   AND NOT EXISTS(SELECT FROM control.deleted_subjects d
                   WHERE d.wid=r.wid AND d.issuer=i.issuer AND d.subject=i.subject)";
    /// A running dictation stream belongs to a login, not to one generation
    /// of its token. Use the same denial and expiry rules as a fresh login.
    pub async fn speech_digest(&mut self, login: &Locator) -> Result<String> {
        if self.signup_slot.is_some() || self.forward_owner.is_some() {
            return Err(CoreError::Forbidden);
        }
        if let Some(pin) = self.site_owner {
            pin.check(&login.issuer, &login.subject, login.wid, false)?;
        }
        let sql = format!(
            "SELECT encode(r.digest,'hex') {} AND r.target_wid=$2
            AND l.session_id=$4 AND l.issuer=$5 AND l.subject=$6
            ORDER BY r.session_version DESC LIMIT 1",
            Self::LIVE_LEGACY
        );
        sqlx::query_scalar(&sql)
            .bind(self.context().wid())
            .bind(login.wid)
            .bind(now())
            .bind(&login.session.id)
            .bind(&login.issuer)
            .bind(&login.subject)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or(CoreError::Unauthorized)
    }
    async fn legacy_at(&mut self, digest: &[u8], at: i64) -> Result<Option<Locator>> {
        let sql = format!(
            "SELECT r.target_wid,l.session_id,r.session_version,l.issuer,l.subject
            {} AND r.digest=$2",
            Self::LIVE_LEGACY
        );
        let row = sqlx::query_as::<_, (Uuid, String, i64, String, String)>(&sql)
            .bind(self.context().wid())
            .bind(digest)
            .bind(at)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        if let (Some(pin), Some((wid, _, _, issuer, subject))) = (self.site_owner, &row) {
            pin.check(issuer, subject, *wid, false)?;
        }
        if (self.signup_slot.is_some() || self.forward_owner.is_some()) && row.is_some() {
            return Err(CoreError::Forbidden);
        }
        Ok(row.map(|(wid, id, version, issuer, subject)| Locator {
            wid,
            session: Session {
                id,
                version: version as u64,
            },
            issuer,
            subject,
        }))
    }
    pub async fn session_owner(
        &mut self,
        issuer: &str,
        subject: &str,
        primary: Uuid,
    ) -> Result<Uuid> {
        let w = self.context().wid();
        let sql = "SELECT EXISTS(SELECT FROM control.deleted_subjects
                   WHERE wid=$1 AND issuer=$2 AND subject=$3),
                   EXISTS(SELECT FROM control.identity_provider p
                   JOIN control.external_identities e ON e.wid=p.wid AND e.id=p.external_identity_id
                   WHERE p.wid=$1 AND p.connected AND e.status='active' AND e.issuer=$2 AND p.base_url=$2 AND e.subject=$3),
                   (SELECT target_wid FROM control.identity
                   WHERE wid=$1 AND issuer=$2 AND subject=$3),
                   EXISTS(SELECT FROM control.identity
                   WHERE wid=$1 AND issuer=$2 AND subject=$3 AND revoked_at IS NOT NULL)";
        let (deleted, active, other, blocked): (bool, bool, Option<Uuid>, bool) =
            sqlx::query_as(sql)
                .bind(w)
                .bind(issuer)
                .bind(subject)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
        if deleted {
            return Err(error(410, "该账号已注销，请重新注册"));
        }
        if blocked {
            return Err(error(409, "该账号注销状态待确认，请联系服务管理员核查"));
        }
        if self.signup_slot.is_some() {
            return self.signup_session_owner(issuer, subject, primary).await;
        }
        if let Some(pin) = self.forward_owner {
            if !active || other.is_some_and(|t| t != primary) {
                return Err(CoreError::Forbidden);
            }
            pin.check_primary(issuer, subject, primary)?;
            return Ok(primary);
        }
        if let Some(pin) = self.site_owner {
            // NotFound enrolls a new legacy account. Losing the selected mapping must
            // never turn the same verified user into a second, Node-owned account.
            match (active, other) {
                (true, _) => pin.check(issuer, subject, primary, true)?,
                (false, Some(wid)) => pin.check(issuer, subject, wid, false)?,
                (false, None) if pin.selected(issuer, subject)? => {
                    return Err(CoreError::Forbidden);
                }
                (false, None) => {}
            }
        }
        match (active, other) {
            (true, None) => Ok(primary),
            (true, Some(t)) if t == primary => Ok(t),
            (false, Some(t)) if t != primary => Ok(t),
            (false,None) if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM control.external_identities WHERE wid=$1 AND issuer=$2 AND subject=$3)")
                .bind(w).bind(issuer).bind(subject).fetch_one(self.connection()).await.map_err(db_error)?=>Err(CoreError::NotFound),
            _ => Err(error(403, "此账号未获准访问这个 Core")),
        }
    }
    pub async fn identity_clients(&mut self) -> Result<Vec<Client>> {
        let sql = "SELECT c.session_id,c.name,c.client_instance_hash,c.last_seen_at,s.created_at,s.expires_at
                   FROM control.client_sessions c
                   JOIN control.user_sessions s ON s.wid=c.wid AND s.id=c.session_id
                   WHERE c.wid=$1 AND s.workspace_id='personal' AND s.user_id='local-owner' AND s.revoked_at IS NULL AND s.expires_at>$2
                   ORDER BY s.created_at DESC";
        let rows = sqlx::query_as::<_, (String, String, Option<String>, i64, i64, i64)>(sql)
            .bind(self.context().wid())
            .bind(now())
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        Ok(rows
            .into_iter()
            .map(
                |(session_id, name, client_instance_hash, last_seen_at, created_at, expires_at)| {
                    Client {
                        session_id,
                        name,
                        client_instance_hash,
                        last_seen_at,
                        created_at,
                        expires_at,
                        revoked_at: None,
                    }
                },
            )
            .collect())
    }
    pub async fn identity_profile(&mut self) -> Result<Profile> {
        let w = self.context().wid();
        let sql = "SELECT display_name,nickname,email,version FROM control.users
                   WHERE wid=$1 AND id='local-owner'";
        let (display, nick, mail, version): (String, Option<String>, Option<String>, i64) =
            sqlx::query_as(sql)
                .bind(w)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)?;
        let sql = "SELECT count(*),min(changed_at) FROM control.user_nickname_changes
                   WHERE wid=$1 AND user_id='local-owner' AND changed_at>$2";
        let (n, first): (i64, Option<i64>) = sqlx::query_as(sql)
            .bind(w)
            .bind(now() - MONTH)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
        let nick = nick.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let onboarding = if nick.is_none() {
            let raw: Option<String> = sqlx::query_scalar(
                "SELECT value_json FROM control.user_preferences WHERE wid=$1 AND key='user.nickname.onboarding'"
            ).bind(w).fetch_optional(self.connection()).await.map_err(db_error)?;
            raw.and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .filter(|v| v["pending"] == true)
        } else {
            None
        };
        let used = n as u32;
        Ok(Profile {
            nickname: nick
                .map(str::to_owned)
                .unwrap_or_else(|| default_name(&display, mail.as_deref().unwrap_or_default())),
            is_custom: nick.is_some(),
            needs_nickname: onboarding.is_some(),
            suggested_nickname: onboarding
                .and_then(|v| v["suggestedNickname"].as_str().and_then(suggested_nickname)),
            version,
            quota: NicknameQuota {
                used,
                limit: 3,
                remaining: 3u32.saturating_sub(used),
                reset_at: first.filter(|_| used >= 3).map(|t| t + MONTH),
                window: QuotaWindow::Month,
            },
        })
    }
}
impl PgWrite {
    pub async fn replace_user_avatar(
        &mut self,
        appearance: &Value,
        version: i64,
    ) -> Result<Option<String>> {
        let w = self.context().wid();
        let sql = "SELECT value_json FROM app.user_preferences
                   WHERE wid=$1 AND key='user.avatar' FOR UPDATE";
        let old: Option<String> = sqlx::query_scalar(sql)
            .bind(w)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        let value = serde_json::json!({"appearance":appearance}).to_string();
        let n = if version == 0 {
            let sql = "INSERT INTO app.user_preferences(wid,key,value_json,updated_at)
            VALUES($1,'user.avatar',$2,$3)
            ON CONFLICT DO NOTHING";
            sqlx::query(sql)
                .bind(w)
                .bind(value)
                .bind(now())
                .execute(self.connection())
                .await
        } else {
            let sql =
                "UPDATE app.user_preferences SET value_json=$2,updated_at=$3,version=version+1
            WHERE wid=$1 AND key='user.avatar' AND version=$4";
            sqlx::query(sql)
                .bind(w)
                .bind(value)
                .bind(now())
                .bind(version)
                .execute(self.connection())
                .await
        }
        .map_err(db_error)?
        .rows_affected();
        if n != 1 {
            return Err(error(400, "头像已在其他设备更改，请重新打开后再试"));
        }
        if let Some(old) = old {
            let v: Value = serde_json::from_str(&old).map_err(|_| CoreError::Internal)?;
            if v["appearance"]["kind"] == "custom" {
                return Ok(v["appearance"]["id"].as_str().map(str::to_owned));
            }
        }
        Ok(None)
    }
    pub async fn lock_owner(&mut self) -> Result<()> {
        let sql = "SELECT 1 FROM control.users
                   WHERE wid=$1 AND id='local-owner' AND status='active' FOR UPDATE";
        sqlx::query(sql)
            .bind(self.context().wid())
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or(CoreError::Busy)?;
        Ok(())
    }
    /// Called under the owner lock in the issuing/renaming transaction.
    pub async fn nickname_onboarding(&mut self, suggestion: Option<&str>) -> Result<()> {
        let mut value = serde_json::json!({"pending":suggestion.is_some()});
        if let Some(s) = suggestion {
            let nick: Option<String> = sqlx::query_scalar(
                "SELECT nickname FROM control.users WHERE wid=$1 AND id='local-owner'",
            )
            .bind(self.context().wid())
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?;
            if nick.is_some_and(|s| !s.trim().is_empty()) {
                return Ok(());
            }
            if let Some(clean) = suggested_nickname(s) {
                value["suggestedNickname"] = Value::String(clean);
            }
        }
        sqlx::query("INSERT INTO control.user_preferences AS p(wid,key,value_json,updated_at)
            VALUES($1,'user.nickname.onboarding',$2,$3)
            ON CONFLICT(wid,key) DO UPDATE SET value_json=excluded.value_json,version=p.version+1,updated_at=excluded.updated_at")
            .bind(self.context().wid()).bind(value.to_string()).bind(now())
            .execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn identity_rename(&mut self, s: &Session, value: &Value) -> Result<Profile> {
        let name = nickname(value)?;
        self.lock_owner().await?;
        self.primary(None, Some(s))
            .await?
            .ok_or(CoreError::Unauthorized)?;
        let p = self.identity_profile().await?;
        if p.needs_nickname {
            self.nickname_onboarding(None).await?;
            let audit = Uuid::new_v4().to_string();
            let metadata = serde_json::json!({"version":p.version+1,"used":p.quota.used,"limit":p.quota.limit,"onboarding":true});
            self.start_identity_effect(&audit, "user.nickname.update", &metadata.to_string())
                .await?;
            self.finish_identity_effect(&audit, "done").await?;
        } else {
            if name == p.nickname {
                return Ok(p);
            }
            if p.quota.used >= 3 {
                return Err(CoreError::NicknameRateLimited(p.quota));
            }
            sqlx::query(
                "INSERT INTO control.user_nickname_changes VALUES($1,$2,'local-owner',$3,$4)",
            )
            .bind(self.context().wid())
            .bind(Uuid::new_v4().to_string())
            .bind(name)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        let w = self.context().wid();
        let sql = "UPDATE control.users SET nickname=$2,display_name=$2,version=version+1
                   WHERE wid=$1 AND id='local-owner'";
        sqlx::query(sql)
            .bind(w)
            .bind(name)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        self.queue_identity("profile", &p.version.to_string())
            .await?;
        self.identity_profile().await
    }
    pub async fn consume_nonce(&mut self, nonce: &str, deadline: i64) -> Result<()> {
        let sql = "INSERT INTO control.identity_nonce SELECT $1,$2,$3
                   WHERE $3::bigint>floor(extract(epoch FROM clock_timestamp())*1000)
                   ON CONFLICT DO NOTHING";
        let changed = sqlx::query(sql)
            .bind(self.context().wid())
            .bind(nonce)
            .bind(deadline)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if changed != 1 {
            return Err(CoreError::Busy);
        }
        Ok(())
    }
    pub async fn queue_identity(&mut self, kind: &str, id: &str) -> Result<()> {
        let sql = "INSERT INTO control.identity_effect
                   VALUES($1,$2,$3,$4,'ready',$5)
                   ON CONFLICT DO NOTHING";
        sqlx::query(sql)
            .bind(self.context().wid())
            .bind(format!("{kind}:{id}"))
            .bind(kind)
            .bind(id)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        self.notify_on_commit("identity.maintenance");
        Ok(())
    }
    pub async fn start_identity_effect(
        &mut self,
        id: &str,
        kind: &str,
        reference: &str,
    ) -> Result<()> {
        sqlx::query("INSERT INTO control.identity_effect VALUES($1,$2,$3,$4,'sending',$5)")
            .bind(self.context().wid())
            .bind(id)
            .bind(kind)
            .bind(reference)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub async fn finish_identity_effect(&mut self, id: &str, state: &str) -> Result<()> {
        let sql = "UPDATE control.identity_effect SET state=$3,updated_at=$4
                   WHERE wid=$1 AND id=$2 AND state='sending'";
        let n = sqlx::query(sql)
            .bind(self.context().wid())
            .bind(id)
            .bind(state)
            .bind(now())
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if n != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
}

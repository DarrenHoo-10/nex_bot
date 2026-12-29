//! Per-slot signup pinning, registration confirmation, and one-shot atomic
//! subject binding for R447 signup slots. Parallel to `SiteOwner` without
//! modifying existing `pin_canary` / `pin_site_owner` behavior.

use super::*;
use crate::postgres::PgStore;
use core_domain::site::{account::valid_signup_slot as valid_slot, config::ISSUER};
use std::sync::Arc;
use subtle::ConstantTimeEq;

pub const SIGNUP_REGISTER_KIND: &str = "/v1/nexbot/register";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SignupSlotPin {
    pub(crate) edge: Uuid,
    pub(crate) primary: Uuid,
    pub(crate) slot: Arc<str>,
    pub(crate) email_sha256: Arc<str>,
}

type SlotRow = (
    Uuid,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

pub(super) fn valid_sha256_hex(hex: &str) -> bool {
    hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

pub(super) fn normalize_signup_email(raw: &str) -> Result<String> {
    if raw.encode_utf16().count() > 254 || raw.chars().any(char::is_control) {
        return Err(CoreError::Forbidden);
    }
    let normalized = raw.trim().to_ascii_lowercase();
    if !email(&normalized) {
        return Err(CoreError::Forbidden);
    }
    Ok(normalized)
}

pub(super) fn email_matches_sha256(normalized_email: &str, expected_sha256: &str) -> bool {
    let actual = hash(normalized_email);
    bool::from(actual.as_bytes().ct_eq(expected_sha256.as_bytes()))
}

fn valid_subject(subject: &str) -> bool {
    !subject.is_empty()
        && subject == subject.trim()
        && subject.len() <= 255
        && !subject.chars().any(char::is_control)
}

impl SignupSlotPin {
    fn check_row(
        &self,
        wid: Uuid,
        runtime_wid: Uuid,
        slot: &str,
        email_sha256: &str,
    ) -> Result<()> {
        if wid != self.edge
            || runtime_wid != self.primary
            || slot != self.slot.as_ref()
            || !bool::from(email_sha256.as_bytes().ct_eq(self.email_sha256.as_bytes()))
        {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
}

impl PgStore {
    /// Pin an edge store to a single signup slot `(primary, slot, email_sha256)`.
    /// Mutually exclusive with `pin_site_owner` and `pin_canary`.
    pub async fn pin_signup(
        mut self,
        primary: Uuid,
        slot: &str,
        email_sha256: &str,
    ) -> Result<Self> {
        let edge = self.permit_wid();
        if !self.edge_role()
            || self.has_owner_pin()
            || primary.is_nil()
            || primary == edge
            || !valid_slot(slot)
            || !valid_sha256_hex(email_sha256)
        {
            return Err(CoreError::Forbidden);
        }
        let pin = SignupSlotPin {
            edge,
            primary,
            slot: Arc::from(slot),
            email_sha256: Arc::from(email_sha256),
        };
        let mut tx = self.scoped_read().await?;
        let row: SlotRow = sqlx::query_as(
            "SELECT runtime_wid,slot,email_sha256,state,issuer,subject,external_identity_id,register_effect_id
             FROM control.signup_slot
             WHERE wid=$1",
        )
        .bind(edge)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Forbidden)?;
        pin.check_row(edge, row.0, &row.1, &row.2)?;

        let seed_ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM control.users u
                JOIN control.workspaces w ON w.wid=u.wid AND w.id='personal' AND w.owner_user_id=u.id
                JOIN control.memberships m ON m.wid=w.wid AND m.workspace_id=w.id AND m.user_id=u.id
                WHERE u.wid=$1 AND u.id='local-owner' AND u.status='active'
                  AND w.status='active' AND m.status='active'
             ) AND NOT EXISTS(SELECT FROM control.identity WHERE wid=$1)",
        )
        .bind(edge)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;
        if !seed_ok {
            return Err(CoreError::Forbidden);
        }

        let (base_url, connected, provider_ext_id, version): (String, bool, Option<String>, i64) =
            sqlx::query_as(
                "SELECT base_url,connected,external_identity_id,version
                 FROM control.identity_provider
                 WHERE wid=$1 AND id=1",
            )
            .bind(edge)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db_error)?
            .ok_or(CoreError::Forbidden)?;
        if base_url != ISSUER {
            return Err(CoreError::Forbidden);
        }

        match row.3.as_str() {
            "reserved" | "registered" => {
                if connected
                    || provider_ext_id.is_some()
                    || version != 1
                    || row.4.is_some()
                    || row.5.is_some()
                    || row.6.is_some()
                {
                    return Err(CoreError::Forbidden);
                }
                let clean: bool = sqlx::query_scalar(
                    "SELECT NOT EXISTS(SELECT FROM control.external_identities WHERE wid=$1)
                        AND NOT EXISTS(SELECT FROM control.user_sessions WHERE wid=$1)
                        AND NOT EXISTS(SELECT FROM control.deleted_subjects WHERE wid=$1)",
                )
                .bind(edge)
                .fetch_one(&mut *tx)
                .await
                .map_err(db_error)?;
                if !clean {
                    return Err(CoreError::Forbidden);
                }
            }
            "bound" => {
                let (Some(issuer), Some(subject), Some(ext_id)) = (row.4, row.5, row.6) else {
                    return Err(CoreError::Forbidden);
                };
                if issuer != ISSUER
                    || !valid_subject(&subject)
                    || !connected
                    || provider_ext_id.as_deref() != Some(ext_id.as_str())
                {
                    return Err(CoreError::Forbidden);
                }
                let bound_ok: bool = sqlx::query_scalar(
                    "SELECT EXISTS(
                        SELECT FROM control.external_identities e
                        WHERE e.wid=$1 AND e.id=$2 AND e.user_id='local-owner'
                          AND e.protocol='native-v1' AND e.issuer=$3 AND e.subject=$4
                          AND e.status='active' AND e.revoked_at IS NULL
                     )
                     AND NOT EXISTS(SELECT FROM control.external_identities e WHERE e.wid=$1 AND e.id<>$2)
                     AND NOT EXISTS(SELECT FROM control.deleted_subjects d WHERE d.wid=$1 AND d.issuer=$3 AND d.subject=$4)",
                )
                .bind(edge)
                .bind(&ext_id)
                .bind(&issuer)
                .bind(&subject)
                .fetch_one(&mut *tx)
                .await
                .map_err(db_error)?;
                if !bound_ok {
                    return Err(CoreError::Forbidden);
                }
            }
            _ => return Err(CoreError::Forbidden),
        }

        tx.rollback().await.map_err(db_error)?;
        self.set_signup_slot(pin);
        Ok(self)
    }

    /// Returns the pinned invited email SHA-256 hex for signup-slot stores, or
    /// `None` for non-slot stores (`nxc1`, site, dev).
    pub fn signup_email_sha256(&self) -> Option<&str> {
        self.signup_slot().map(|slot| slot.email_sha256.as_ref())
    }
}

impl<M: Send> PgTx<M> {
    fn require_signup_pin(&self) -> Result<SignupSlotPin> {
        let pin = self.signup_slot.clone().ok_or(CoreError::Forbidden)?;
        if !self.is_edge() || self.context().wid() != pin.edge {
            return Err(CoreError::Forbidden);
        }
        Ok(pin)
    }

    async fn read_signup_row(&mut self, pin: &SignupSlotPin, for_update: bool) -> Result<SlotRow> {
        let sql = if for_update {
            "SELECT runtime_wid,slot,email_sha256,state,issuer,subject,external_identity_id,register_effect_id
             FROM control.signup_slot
             WHERE wid=$1 FOR UPDATE"
        } else {
            "SELECT runtime_wid,slot,email_sha256,state,issuer,subject,external_identity_id,register_effect_id
             FROM control.signup_slot
             WHERE wid=$1"
        };
        let row: SlotRow = sqlx::query_as(sql)
            .bind(pin.edge)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or(CoreError::Forbidden)?;
        pin.check_row(pin.edge, row.0, &row.1, &row.2)?;
        Ok(row)
    }

    /// Returns the authoritative state of the pinned signup slot:
    /// `"reserved"`, `"registered"`, or `"bound"`.
    pub async fn signup_state(&mut self) -> Result<String> {
        let pin = self.require_signup_pin()?;
        let row = self.read_signup_row(&pin, false).await?;
        match row.3.as_str() {
            "reserved" | "registered" | "bound" => Ok(row.3),
            _ => Err(CoreError::Forbidden),
        }
    }

    /// Verifies that `(issuer, subject, external_identity_id)` matches the
    /// pinned signup slot in `"bound"` state.
    pub(crate) async fn verify_signup_bound_identity(
        &mut self,
        issuer: &str,
        subject: &str,
        external_identity_id: &str,
    ) -> Result<Uuid> {
        let pin = self.require_signup_pin()?;
        if issuer != ISSUER || !valid_subject(subject) || external_identity_id.is_empty() {
            return Err(CoreError::Forbidden);
        }
        let row = self.read_signup_row(&pin, false).await?;
        if row.3 != "bound"
            || row.4.as_deref() != Some(issuer)
            || row.5.as_deref() != Some(subject)
            || row.6.as_deref() != Some(external_identity_id)
        {
            return Err(CoreError::Forbidden);
        }
        Ok(pin.primary)
    }

    /// Strict signup-slot ownership resolution for `session_owner`.
    /// Never returns `NotFound` (blocking `enroll_legacy`) and never accepts
    /// legacy `control.identity` routes.
    pub(super) async fn signup_session_owner(
        &mut self,
        issuer: &str,
        subject: &str,
        primary: Uuid,
    ) -> Result<Uuid> {
        let pin = self.require_signup_pin()?;
        if primary != pin.primary || issuer != ISSUER || !valid_subject(subject) {
            return Err(CoreError::Forbidden);
        }
        let active_ext_id: Option<String> = sqlx::query_scalar(
            "SELECT e.id FROM control.identity_provider p
             JOIN control.external_identities e ON e.wid=p.wid AND e.id=p.external_identity_id
             WHERE p.wid=$1 AND p.id=1 AND p.connected AND p.base_url=$2
               AND e.user_id='local-owner' AND e.protocol='native-v1'
               AND e.issuer=$2 AND e.subject=$3 AND e.status='active' AND e.revoked_at IS NULL
               AND NOT EXISTS(SELECT FROM control.identity i WHERE i.wid=$1)
               AND NOT EXISTS(SELECT FROM control.deleted_subjects d WHERE d.wid=$1 AND d.issuer=$2 AND d.subject=$3)",
        )
        .bind(pin.edge)
        .bind(issuer)
        .bind(subject)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some(ext_id) = active_ext_id else {
            return Err(CoreError::Forbidden);
        };
        self.verify_signup_bound_identity(issuer, subject, &ext_id)
            .await
    }
}

impl PgWrite {
    async fn verify_unconnected_signup_config(&mut self, edge: Uuid) -> Result<()> {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT FROM control.identity_provider p
                JOIN control.users u ON u.wid=p.wid AND u.id='local-owner' AND u.status='active'
                JOIN control.workspaces w ON w.wid=u.wid AND w.id='personal' AND w.owner_user_id=u.id AND w.status='active'
                JOIN control.memberships m ON m.wid=w.wid AND m.workspace_id=w.id AND m.user_id=u.id AND m.status='active'
                WHERE p.wid=$1 AND p.id=1 AND p.base_url=$2
                  AND NOT p.connected AND p.external_identity_id IS NULL AND p.version=1
             )
             AND NOT EXISTS(SELECT FROM control.external_identities WHERE wid=$1)
             AND NOT EXISTS(SELECT FROM control.user_sessions WHERE wid=$1)
             AND NOT EXISTS(SELECT FROM control.identity WHERE wid=$1)
             AND NOT EXISTS(SELECT FROM control.deleted_subjects WHERE wid=$1)",
        )
        .bind(edge)
        .bind(ISSUER)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)?;
        if !ok {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }

    /// Advances a pinned signup slot from `"reserved"` to `"registered"` under
    /// `lock_owner()`. Idempotent if already `"registered"` (or `"bound"` with
    /// an intact bound identity).
    pub(super) async fn promote_signup_registered(
        &mut self,
        effect_id: Option<&str>,
    ) -> Result<()> {
        let pin = self.require_signup_pin()?;
        let row = self.read_signup_row(&pin, true).await?;
        match row.3.as_str() {
            "reserved" => {
                self.verify_unconnected_signup_config(pin.edge).await?;
                let n = sqlx::query(
                    "UPDATE control.signup_slot
                     SET state='registered', registered_at=$2, register_effect_id=$3
                     WHERE wid=$1 AND state='reserved'",
                )
                .bind(pin.edge)
                .bind(now())
                .bind(effect_id)
                .execute(self.connection())
                .await
                .map_err(db_error)?
                .rows_affected();
                if n != 1 {
                    return Err(CoreError::Conflict);
                }
                Ok(())
            }
            "registered" => {
                self.verify_unconnected_signup_config(pin.edge).await?;
                if let Some(effect_id) = effect_id
                    && row.7.is_none()
                {
                    sqlx::query(
                        "UPDATE control.signup_slot
                         SET register_effect_id=$2
                         WHERE wid=$1 AND state='registered' AND register_effect_id IS NULL",
                    )
                    .bind(pin.edge)
                    .bind(effect_id)
                    .execute(self.connection())
                    .await
                    .map_err(db_error)?;
                }
                Ok(())
            }
            "bound" => {
                let (Some(issuer), Some(subject), Some(_)) = (row.4, row.5, row.6) else {
                    return Err(CoreError::Forbidden);
                };
                if self
                    .signup_session_owner(&issuer, &subject, pin.primary)
                    .await?
                    != pin.primary
                {
                    return Err(CoreError::Forbidden);
                }
                Ok(())
            }
            _ => Err(CoreError::Forbidden),
        }
    }

    /// Recovery helper called during startup identity maintenance: if a prior
    /// upstream `REGISTER` receipt was persisted as `done` before the slot
    /// transition committed, promote the slot from `"reserved"` to
    /// `"registered"` so registration is never re-sent.
    pub(super) async fn recover_confirmed_signup_register(&mut self) -> Result<()> {
        let Some(pin) = self.signup_slot.clone() else {
            return Ok(());
        };
        if !self.is_edge() || self.context().wid() != pin.edge {
            return Err(CoreError::Forbidden);
        }
        let confirmed_effect: Option<String> = sqlx::query_scalar(
            "SELECT f.id
             FROM control.signup_slot s
             JOIN control.identity_effect f ON f.wid=s.wid
             WHERE s.wid=$1 AND s.state='reserved'
               AND f.kind=$2 AND f.state='done'
             ORDER BY f.queue_no DESC LIMIT 1",
        )
        .bind(pin.edge)
        .bind(SIGNUP_REGISTER_KIND)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let Some(effect_id) = confirmed_effect else {
            return Ok(());
        };
        self.lock_owner().await?;
        self.promote_signup_registered(Some(&effect_id)).await
    }

    /// Marks the pinned signup slot as `"registered"` after upstream `REGISTER`
    /// confirmation. Strictly validates the invited email and slot config, and
    /// is idempotent on replay.
    pub async fn confirm_signup(&mut self, email: &str) -> Result<()> {
        let pin = self.require_signup_pin()?;
        let normalized = normalize_signup_email(email)?;
        if !email_matches_sha256(&normalized, &pin.email_sha256) {
            return Err(CoreError::Forbidden);
        }
        self.lock_owner().await?;
        self.promote_signup_registered(None).await
    }

    /// Atomically binds the pinned signup slot (`registered -> bound`) to a
    /// single verified `(issuer, subject)` after upstream password verification
    /// and authoritative email verification.
    ///
    /// - Rejects any non-`registered` state except idempotent replay for the
    ///   exact already-bound `(issuer, subject)` (never rebinds).
    /// - Requires zero pre-existing sessions before the first bind.
    /// - Connects `control.identity_provider` while keeping `version = 1` so
    ///   any in-flight challenge stays valid.
    /// - Re-verifies through `session_owner` in the same transaction.
    pub async fn bind_signup(
        &mut self,
        issuer: &str,
        subject: &str,
        verified_email: &str,
    ) -> Result<()> {
        let pin = self.require_signup_pin()?;
        if issuer != ISSUER || !valid_subject(subject) {
            return Err(CoreError::Forbidden);
        }
        let normalized_email = normalize_signup_email(verified_email)?;
        if !email_matches_sha256(&normalized_email, &pin.email_sha256) {
            return Err(CoreError::Forbidden);
        }

        self.lock_owner().await?;
        let row = self.read_signup_row(&pin, true).await?;

        let (base_url, connected, provider_ext_id, version): (String, bool, Option<String>, i64) =
            sqlx::query_as(
                "SELECT base_url,connected,external_identity_id,version
                 FROM control.identity_provider
                 WHERE wid=$1 AND id=1 FOR UPDATE",
            )
            .bind(pin.edge)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or(CoreError::Forbidden)?;
        if base_url != ISSUER {
            return Err(CoreError::Forbidden);
        }

        match row.3.as_str() {
            "bound" => {
                if row.4.as_deref() == Some(issuer)
                    && row.5.as_deref() == Some(subject)
                    && row.6.is_some()
                    && connected
                    && provider_ext_id == row.6
                {
                    if self.session_owner(issuer, subject, pin.primary).await? != pin.primary {
                        return Err(CoreError::Forbidden);
                    }
                    return Ok(());
                }
                return Err(CoreError::Forbidden);
            }
            "registered" => {}
            _ => return Err(CoreError::Forbidden),
        }

        if connected
            || provider_ext_id.is_some()
            || version != 1
            || row.4.is_some()
            || row.5.is_some()
            || row.6.is_some()
        {
            return Err(CoreError::Forbidden);
        }
        self.verify_unconnected_signup_config(pin.edge).await?;

        let ext_id = Uuid::new_v4().to_string();
        let at = now();

        let inserted = sqlx::query(
            "INSERT INTO control.external_identities(wid,id,user_id,protocol,issuer,subject,status,created_at,revoked_at)
             VALUES($1,$2,'local-owner','native-v1',$3,$4,'active',$5,NULL)",
        )
        .bind(pin.edge)
        .bind(&ext_id)
        .bind(issuer)
        .bind(subject)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if inserted != 1 {
            return Err(CoreError::Forbidden);
        }

        // Keep provider.version = 1 so in-flight challenges remain valid.
        let connected_rows = sqlx::query(
            "UPDATE control.identity_provider
             SET external_identity_id=$2, connected=true
             WHERE wid=$1 AND id=1 AND base_url=$3
               AND NOT connected AND external_identity_id IS NULL AND version=1",
        )
        .bind(pin.edge)
        .bind(&ext_id)
        .bind(issuer)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if connected_rows != 1 {
            return Err(CoreError::Conflict);
        }

        let user_rows = sqlx::query(
            "UPDATE control.users
             SET email=$2
             WHERE wid=$1 AND id='local-owner' AND status='active'
               AND (email IS NULL OR lower(btrim(email))=$2)",
        )
        .bind(pin.edge)
        .bind(&normalized_email)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if user_rows != 1 {
            return Err(CoreError::Forbidden);
        }

        let bound_rows = sqlx::query(
            "UPDATE control.signup_slot
             SET state='bound', issuer=$2, subject=$3, external_identity_id=$4, bound_at=$5
             WHERE wid=$1 AND state='registered'",
        )
        .bind(pin.edge)
        .bind(issuer)
        .bind(subject)
        .bind(&ext_id)
        .bind(at)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if bound_rows != 1 {
            return Err(CoreError::Conflict);
        }

        if self.session_owner(issuer, subject, pin.primary).await? != pin.primary {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_and_email_normalization_enforce_strict_contract() {
        assert!(valid_slot("0001"));
        assert!(valid_slot("0999"));
        assert!(!valid_slot("0000"));
        assert!(!valid_slot("1000"));
        assert!(!valid_slot("001"));
        assert!(!valid_slot("0001a"));

        let normalized = normalize_signup_email("  Alice.Test+1@EXAMPLE.COM ").unwrap();
        assert_eq!(
            normalize_signup_email("a@example.com\t"),
            Err(CoreError::Forbidden)
        );
        assert_eq!(normalized, "alice.test+1@example.com");
        let digest = hash(&normalized);
        assert!(valid_sha256_hex(&digest));
        assert!(!valid_sha256_hex(&digest.to_ascii_uppercase()));
        assert!(email_matches_sha256(&normalized, &digest));
        assert!(!email_matches_sha256("other@example.com", &digest));

        assert_eq!(normalize_signup_email(""), Err(CoreError::Forbidden));
        assert_eq!(
            normalize_signup_email("bad\n@example.com"),
            Err(CoreError::Forbidden)
        );
        assert_eq!(
            normalize_signup_email("not-an-email"),
            Err(CoreError::Forbidden)
        );
    }

    #[cfg(feature = "test-support")]
    mod pg {
        use super::*;
        use crate::{
            Store, WriteTx,
            postgres::{
                Permit,
                fixture::{Database, call, isolated},
            },
        };
        use core_wire::domains::identity::Upstream;
        use sqlx::{Executor, PgPool};
        use std::collections::BTreeSet;
        use tokio_util::sync::CancellationToken;

        struct SlotFixture {
            edge_wid: Uuid,
            work_wid: Uuid,
            slot: String,
            email: String,
            email_sha256: String,
            role_name: String,
            pool: PgPool,
            store: PgStore,
        }

        async fn provision_signup_slot(db: &Database, slot: &str, raw_email: &str) -> SlotFixture {
            let edge_wid = Uuid::new_v4();
            let work_wid = Uuid::new_v4();
            let cut_id = Uuid::new_v4();
            let normalized = normalize_signup_email(raw_email).unwrap();
            let email_sha256 = hash(&normalized);

            sqlx::query(
                "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
                 VALUES ($1,$2,'personal','public'),($3,$4,'personal','public')",
            )
            .bind(edge_wid)
            .bind(format!("signup-edge:{slot}"))
            .bind(work_wid)
            .bind(format!("signup-work:{slot}"))
            .execute(&db.admin)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO control.authority(wid,cut_id,phase,cut_epoch)
                 VALUES ($1,$3,'RUST_ACTIVE',1),($2,$3,'RUST_ACTIVE',1)",
            )
            .bind(edge_wid)
            .bind(work_wid)
            .bind(cut_id)
            .execute(&db.admin)
            .await
            .unwrap();

            let role_name = format!("test_s{slot}_{}", &Uuid::new_v4().simple().to_string()[..8]);
            let pool = db.role_pool(edge_wid, &role_name, "edge").await;

            let permit = Permit {
                wid: edge_wid,
                cut_id,
                cut_epoch: 1,
                revoked: CancellationToken::new(),
            };
            let store = PgStore::from_pool(pool.clone(), permit).await.unwrap();
            let ctx = crate::test_support::workspace(edge_wid, 1).0;
            let fence = ctx.claim(&store, &call()).await.unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            sqlx::query(
                "INSERT INTO control.users VALUES($1,'local-owner','owner','active',1,1,NULL,NULL)",
            )
            .bind(edge_wid)
            .execute(tx.connection())
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO control.workspaces VALUES($1,'personal','public-core',1,'local-owner','Personal','active',1,1)",
            )
            .bind(edge_wid)
            .execute(tx.connection())
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO control.memberships VALUES($1,'personal','local-owner','active',1,1)",
            )
            .bind(edge_wid)
            .execute(tx.connection())
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO control.identity_provider VALUES($1,1,'nex-user',$2,'NexorAI',NULL,false,1)",
            )
            .bind(edge_wid)
            .bind(ISSUER)
            .execute(tx.connection())
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO control.signup_slot(wid,runtime_wid,slot,email_sha256)
                 VALUES($1,$2,$3,$4)",
            )
            .bind(edge_wid)
            .bind(work_wid)
            .bind(slot)
            .bind(&email_sha256)
            .execute(tx.connection())
            .await
            .unwrap();
            tx.commit().await.unwrap();

            SlotFixture {
                edge_wid,
                work_wid,
                slot: slot.to_owned(),
                email: normalized,
                email_sha256,
                role_name,
                pool,
                store,
            }
        }

        async fn cleanup_slot(db: &Database, pool: PgPool, role_name: &str) {
            pool.close().await;
            let _ = db
                .admin
                .execute(format!("DROP OWNED BY {role_name}").as_str())
                .await;
            let _ = db
                .admin
                .execute(format!("DROP ROLE IF EXISTS {role_name}").as_str())
                .await;
        }

        #[tokio::test]
        async fn signup_slot_lifecycle_rls_exclusions_and_session_owner() {
            isolated(|db| async move {
                // Non-signup stores return None for signup_email_sha256 and cannot
                // read or write control.signup_slot.
                let plain_edge = db.edge_store().await;
                assert_eq!(plain_edge.signup_email_sha256(), None);

                let s1 = provision_signup_slot(&db, "0001", "Invited.One@Example.com").await;
                let s2 = provision_signup_slot(&db, "0002", "invited.two@example.com").await;

                // Seed an existing non-slot account ("nxc1") plus a legacy identity and
                // deleted subject on db.wid so we verify cross-workspace exclusions.
                let legacy_wid = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
                     VALUES ($1,$1::uuid::text,'personal','public')",
                )
                .bind(legacy_wid)
                .execute(&db.admin)
                .await
                .unwrap();
                let plain_ctx = crate::test_support::workspace(db.wid, 1).0;
                let plain_fence = plain_ctx.claim(&plain_edge, &call()).await.unwrap();
                db.seed(
                    &plain_edge,
                    &plain_ctx,
                    &plain_fence,
                    &format!(
                        "INSERT INTO control.users VALUES(app.current_wid(),'local-owner','owner','active',1,1,NULL,'old@example.com');
                         INSERT INTO control.workspaces VALUES(app.current_wid(),'personal','old-core',1,'local-owner','Old','active',1,1);
                         INSERT INTO control.memberships VALUES(app.current_wid(),'personal','local-owner','active',1,1);
                         INSERT INTO control.external_identities VALUES(app.current_wid(),'old-ext','local-owner','native-v1','{ISSUER}','sub-existing-old','active',1,NULL);
                         INSERT INTO control.identity_provider VALUES(app.current_wid(),1,'nex-user','{ISSUER}','NexorAI','old-ext',true,1);
                         INSERT INTO control.identity VALUES(app.current_wid(),'{ISSUER}','sub-legacy-old','{legacy_wid}',clock_timestamp(),NULL,1);
                         INSERT INTO control.deleted_subjects VALUES(app.current_wid(),'{ISSUER}','sub-deleted-prior',1);"
                    ),
                )
                .await;
                // Non-signup edge role must not have SELECT privilege on control.signup_slot.
                {
                    let mut r = plain_edge.read(&plain_ctx).await.unwrap();
                    assert_eq!(
                        sqlx::query("SELECT count(*) FROM control.signup_slot")
                            .execute(r.connection())
                            .await
                            .map_err(db_error)
                            .err(),
                        Some(CoreError::Forbidden)
                    );
                }

                // Wrong slot / wrong email_sha256 / wrong primary must fail pin_signup.
                assert_eq!(
                    s1.store
                        .clone()
                        .pin_signup(s1.work_wid, "0002", &s1.email_sha256)
                        .await
                        .err(),
                    Some(CoreError::Forbidden)
                );
                assert_eq!(
                    s1.store
                        .clone()
                        .pin_signup(s2.work_wid, &s1.slot, &s1.email_sha256)
                        .await
                        .err(),
                    Some(CoreError::Forbidden)
                );
                assert_eq!(
                    s1.store
                        .clone()
                        .pin_signup(s1.work_wid, &s1.slot, &hash("other@example.com"))
                        .await
                        .err(),
                    Some(CoreError::Forbidden)
                );

                let store1 = s1
                    .store
                    .clone()
                    .pin_signup(s1.work_wid, &s1.slot, &s1.email_sha256)
                    .await
                    .unwrap();
                let store2 = s2
                    .store
                    .clone()
                    .pin_signup(s2.work_wid, &s2.slot, &s2.email_sha256)
                    .await
                    .unwrap();
                assert_eq!(
                    store1.signup_email_sha256(),
                    Some(s1.email_sha256.as_str())
                );
                // Mutually exclusive with pin_canary / second pin_signup.
                assert_eq!(
                    store1.clone().pin_canary(s1.work_wid, "x").await.err(),
                    Some(CoreError::Forbidden)
                );

                let ctx1 = crate::test_support::workspace(s1.edge_wid, 1).0;
                let fence1 = ctx1.claim(&store1, &call()).await.unwrap();
                let ctx2 = crate::test_support::workspace(s2.edge_wid, 1).0;
                let fence2 = ctx2.claim(&store2, &call()).await.unwrap();

                // Reserved state: cannot bind directly, session_owner/enroll/bootstrap denied.
                assert_eq!(
                    store1.read(&ctx1).await.unwrap().signup_state().await.unwrap(),
                    "reserved"
                );
                assert_eq!(
                    store1
                        .read(&ctx1)
                        .await
                        .unwrap()
                        .session_owner(ISSUER, "sub-new-1", s1.work_wid)
                        .await,
                    Err(CoreError::Forbidden)
                );
                {
                    let mut tx = store1.write(&ctx1, &fence1).await.unwrap();
                    assert_eq!(
                        tx.bind_signup(ISSUER, "sub-new-1", &s1.email).await,
                        Err(CoreError::Forbidden)
                    );
                    assert_eq!(
                        tx.confirm_signup("wrong@example.com").await,
                        Err(CoreError::Forbidden)
                    );
                    assert_eq!(
                        tx.enroll_legacy(ISSUER, "sub-new-1", s1.work_wid).await,
                        Err(CoreError::Forbidden)
                    );
                    assert!(!tx.desktop_bootstrap(&hash("tok")).await.unwrap());
                    // Direct DELETE or slot/email mutation must be blocked by grants/trigger.
                    assert!(
                        sqlx::query("DELETE FROM control.signup_slot WHERE wid=$1")
                            .bind(s1.edge_wid)
                            .execute(tx.connection())
                            .await
                            .is_err()
                    );
                }

                // Confirm signup with whitespace/mixed-case email, idempotent.
                {
                    let mut tx = store1.write(&ctx1, &fence1).await.unwrap();
                    tx.confirm_signup("  INVITED.ONE@EXAMPLE.COM ").await.unwrap();
                    assert_eq!(tx.signup_state().await.unwrap(), "registered");
                    tx.confirm_signup(&s1.email).await.unwrap();
                    tx.commit().await.unwrap();
                }
                assert_eq!(
                    store1.read(&ctx1).await.unwrap().signup_state().await.unwrap(),
                    "registered"
                );

                // RLS isolates slot 1 from slot 2; slot 1 sees only its own row.
                {
                    let mut r = store1.read(&ctx1).await.unwrap();
                    let visible: i64 = sqlx::query_scalar("SELECT count(*) FROM control.signup_slot")
                        .fetch_one(r.connection())
                        .await
                        .unwrap();
                    assert_eq!(visible, 1);
                }
                // In registered state, existing, legacy, and deleted subjects must be rejected.
                for excluded in ["sub-existing-old", "sub-legacy-old", "sub-deleted-prior"] {
                    let mut tx = store1.write(&ctx1, &fence1).await.unwrap();
                    assert_eq!(
                        tx.bind_signup(ISSUER, excluded, &s1.email).await,
                        Err(CoreError::Forbidden)
                    );
                }
                // Email mismatch or non-ISSUER rejected.
                {
                    let mut tx = store1.write(&ctx1, &fence1).await.unwrap();
                    assert_eq!(
                        tx.bind_signup(ISSUER, "sub-new-1", "other@example.com").await,
                        Err(CoreError::Forbidden)
                    );
                    assert_eq!(
                        tx.bind_signup("https://evil.example", "sub-new-1", &s1.email)
                            .await,
                        Err(CoreError::Forbidden)
                    );
                }

                // Bind slot 1 atomically: provider.version stays 1, same-tx session_owner passes,
                // replay for same subject is idempotent, rebinding to another subject is forbidden.
                {
                    let mut tx = store1.write(&ctx1, &fence1).await.unwrap();
                    tx.bind_signup(ISSUER, "sub-new-1", "  INVITED.ONE@EXAMPLE.COM ")
                        .await
                        .unwrap();
                    assert_eq!(tx.signup_state().await.unwrap(), "bound");
                    let prov = tx.provider().await.unwrap();
                    assert!(prov.connected);
                    assert_eq!(prov.version, 1);
                    assert_eq!(
                        tx.session_owner(ISSUER, "sub-new-1", s1.work_wid)
                            .await
                            .unwrap(),
                        s1.work_wid
                    );
                    assert_eq!(
                        tx.session_owner(ISSUER, "sub-other", s1.work_wid).await,
                        Err(CoreError::Forbidden)
                    );
                    // Idempotent replay for same identity.
                    tx.bind_signup(ISSUER, "sub-new-1", &s1.email).await.unwrap();
                    // Rebind to another subject rejected even with same email.
                    assert_eq!(
                        tx.bind_signup(ISSUER, "sub-hijack", &s1.email).await,
                        Err(CoreError::Forbidden)
                    );
                    tx.commit().await.unwrap();
                }

                // Outside-tx read must pass real session_owner and allow native-v1 session issuance.
                {
                    let mut r = store1.read(&ctx1).await.unwrap();
                    assert_eq!(r.signup_state().await.unwrap(), "bound");
                    assert_eq!(
                        r.session_owner(ISSUER, "sub-new-1", s1.work_wid)
                            .await
                            .unwrap(),
                        s1.work_wid
                    );
                }
                let vault = Vault::new(&[9u8; 32], None).unwrap();
                let tok_digest = hash("slot1-session-token");
                {
                    let mut tx = store1.write(&ctx1, &fence1).await.unwrap();
                    let upstream = Upstream {
                        subject: "sub-new-1".into(),
                        display_name: "Alice".into(),
                        email: Some(s1.email.clone()),
                        is_internal: false,
                        cookie: "c=1".into(),
                        csrf: "csrf".into(),
                        expires_at: now() + MONTH,
                    };
                    tx.issue_session(Issue {
                        primary: s1.work_wid,
                        upstream: &upstream,
                        issuer: ISSUER,
                        config_version: 1,
                        name: "dev",
                        instance: None,
                        device: DeviceSnapshot {
                            online: BTreeSet::new(),
                            name: None,
                        },
                        vault: &vault,
                        expires: now() + MONTH,
                        id: "sess-1",
                        digest: &tok_digest,
                    })
                    .await
                    .unwrap();
                    tx.commit().await.unwrap();
                }
                let active = store1
                    .read(&ctx1)
                    .await
                    .unwrap()
                    .primary(Some(&tok_digest), None)
                    .await
                    .unwrap()
                    .expect("bound slot session active");
                assert_eq!(active.subject, "sub-new-1");
                assert_eq!(active.session.id, "sess-1");
                assert_eq!(active.session.version, 1);

                // Slot 2 cannot bind slot 1's already-bound subject (global uniqueness).
                {
                    let mut tx = store2.write(&ctx2, &fence2).await.unwrap();
                    tx.confirm_signup(&s2.email).await.unwrap();
                    tx.commit().await.unwrap();
                }
                {
                    let mut tx = store2.write(&ctx2, &fence2).await.unwrap();
                    assert!(
                        tx.bind_signup(ISSUER, "sub-new-1", &s2.email)
                            .await
                            .is_err()
                    );
                }

                // Tombstoning slot 1's subject immediately blocks session_owner and primary,
                // and pin_signup refuses to boot a deleted slot.
                {
                    let mut tx = store1.write(&ctx1, &fence1).await.unwrap();
                    sqlx::query(
                        "INSERT INTO control.deleted_subjects VALUES($1,$2,$3,$4)",
                    )
                    .bind(s1.edge_wid)
                    .bind(ISSUER)
                    .bind("sub-new-1")
                    .bind(now())
                    .execute(tx.connection())
                    .await
                    .unwrap();
                    tx.commit().await.unwrap();
                }
                assert!(
                    store1
                        .read(&ctx1)
                        .await
                        .unwrap()
                        .session_owner(ISSUER, "sub-new-1", s1.work_wid)
                        .await
                        .is_err()
                );
                assert!(
                    store1
                        .read(&ctx1)
                        .await
                        .unwrap()
                        .primary(Some(&tok_digest), None)
                        .await
                        .unwrap()
                        .is_none()
                );
                assert_eq!(
                    s1.store
                        .clone()
                        .pin_signup(s1.work_wid, &s1.slot, &s1.email_sha256)
                        .await
                        .err(),
                    Some(CoreError::Forbidden)
                );

                drop(store1);
                drop(store2);
                drop(s1.store);
                drop(s2.store);
                cleanup_slot(&db, s1.pool, &s1.role_name).await;
                cleanup_slot(&db, s2.pool, &s2.role_name).await;
            })
            .await;
        }

        #[tokio::test]
        async fn confirmed_register_receipt_recovers_slot_without_replaying_register() {
            isolated(|db| async move {
                let s = provision_signup_slot(&db, "0003", "recover@example.com").await;
                let store = s
                    .store
                    .clone()
                    .pin_signup(s.work_wid, &s.slot, &s.email_sha256)
                    .await
                    .unwrap();
                let ctx = crate::test_support::workspace(s.edge_wid, 1).0;
                let fence = ctx.claim(&store, &call()).await.unwrap();

                // Simulate upstream REGISTER recorded via InteractiveReceipt("done")
                // before an explicit confirm_signup call runs.
                let effect_id = Uuid::new_v4().to_string();
                {
                    let mut tx = store.write(&ctx, &fence).await.unwrap();
                    tx.begin_interactive(&effect_id, SIGNUP_REGISTER_KIND, "email-ref")
                        .await
                        .unwrap();
                    tx.commit().await.unwrap();
                }
                store
                    .register_result(
                        &ctx,
                        &fence,
                        &InteractiveReceipt {
                            id: &effect_id,
                            kind: SIGNUP_REGISTER_KIND,
                            state: "done",
                            ticket: None,
                        },
                    )
                    .await
                    .unwrap();

                assert_eq!(
                    store
                        .read(&ctx)
                        .await
                        .unwrap()
                        .signup_state()
                        .await
                        .unwrap(),
                    "registered"
                );
                // Subsequent confirm_signup still validates email and is idempotent.
                {
                    let mut tx = store.write(&ctx, &fence).await.unwrap();
                    assert_eq!(
                        tx.confirm_signup("other@example.com").await,
                        Err(CoreError::Forbidden)
                    );
                    tx.confirm_signup(&s.email).await.unwrap();
                    tx.commit().await.unwrap();
                }

                // Uncertain/failed REGISTER receipts must never advance a reserved slot.
                let s4 = provision_signup_slot(&db, "0004", "uncertain@example.com").await;
                let store4 = s4
                    .store
                    .clone()
                    .pin_signup(s4.work_wid, &s4.slot, &s4.email_sha256)
                    .await
                    .unwrap();
                let ctx4 = crate::test_support::workspace(s4.edge_wid, 1).0;
                let fence4 = ctx4.claim(&store4, &call()).await.unwrap();
                let eff4 = Uuid::new_v4().to_string();
                {
                    let mut tx = store4.write(&ctx4, &fence4).await.unwrap();
                    tx.begin_interactive(&eff4, SIGNUP_REGISTER_KIND, "email-ref")
                        .await
                        .unwrap();
                    tx.commit().await.unwrap();
                }
                store4
                    .register_result(
                        &ctx4,
                        &fence4,
                        &InteractiveReceipt {
                            id: &eff4,
                            kind: SIGNUP_REGISTER_KIND,
                            state: "unknown",
                            ticket: None,
                        },
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    store4
                        .read(&ctx4)
                        .await
                        .unwrap()
                        .signup_state()
                        .await
                        .unwrap(),
                    "reserved"
                );

                drop(store);
                drop(store4);
                drop(s.store);
                drop(s4.store);
                cleanup_slot(&db, s.pool, &s.role_name).await;
                cleanup_slot(&db, s4.pool, &s4.role_name).await;
            })
            .await;
        }
    }
}

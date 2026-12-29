//! Unified G directory. Return state even during a drain or disable so the
//! caller can distinguish a known account from an unmigrated credential.
use super::{directory::valid_digest, *};
use sqlx::{Row, postgres::PgRow};

pub mod cutover;
mod profile;
mod resources;
mod sessions;
pub use resources::ResolvedAccountResource;
pub use sessions::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountRouteState {
    Active,
    Draining,
    Disabled,
}

impl AccountRouteState {
    fn label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Draining => "draining",
            Self::Disabled => "disabled",
        }
    }

    fn read(row: &PgRow) -> Result<Self> {
        match row.try_get::<&str, _>("state").map_err(db_error)? {
            "active" => Ok(Self::Active),
            "draining" => Ok(Self::Draining),
            "disabled" => Ok(Self::Disabled),
            _ => Err(CoreError::Internal),
        }
    }
}

pub struct AccountRoute {
    pub issuer: String,
    pub subject: String,
    pub account_wid: Uuid,
    pub state: AccountRouteState,
    pub route_epoch: i64,
    pub email_sha256: Option<String>,
    pub updated_at: i64,
}

pub struct UpsertAccountRoute<'a> {
    pub issuer: &'a str,
    pub subject: &'a str,
    pub account_wid: Uuid,
    pub state: AccountRouteState,
    pub email_sha256: Option<&'a str>,
}

fn account(row: PgRow) -> Result<AccountRoute> {
    Ok(AccountRoute {
        issuer: row.try_get("issuer").map_err(db_error)?,
        subject: row.try_get("subject").map_err(db_error)?,
        account_wid: row.try_get("account_wid").map_err(db_error)?,
        state: AccountRouteState::read(&row)?,
        route_epoch: row.try_get("route_epoch").map_err(db_error)?,
        email_sha256: row.try_get("email_sha256").map_err(db_error)?,
        updated_at: row.try_get("updated_at").map_err(db_error)?,
    })
}

impl<M: Send> PgTx<M> {
    // Keep the pre-existing single-account owner and slot pins fail-closed.
    fn unified_wid(&self) -> Result<Uuid> {
        if !self.is_edge()
            || self.signup_slot.is_some()
            || self.forward_owner.is_some()
            || self.site_owner.is_some()
        {
            return Err(CoreError::Forbidden);
        }
        Ok(self.context().wid())
    }

    pub async fn account_route_by_subject(
        &mut self,
        issuer: &str,
        subject: &str,
    ) -> Result<Option<AccountRoute>> {
        sqlx::query("SELECT * FROM control.account_route WHERE wid=$1 AND issuer=$2 AND subject=$3")
            .bind(self.unified_wid()?)
            .bind(issuer)
            .bind(subject)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .map(account)
            .transpose()
    }

    pub async fn account_route_by_wid(
        &mut self,
        account_wid: Uuid,
    ) -> Result<Option<AccountRoute>> {
        sqlx::query("SELECT * FROM control.account_route WHERE wid=$1 AND account_wid=$2")
            .bind(self.unified_wid()?)
            .bind(account_wid)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .map(account)
            .transpose()
    }

    pub async fn account_routes_by_email_sha256(
        &mut self,
        email_sha256: &str,
    ) -> Result<Vec<AccountRoute>> {
        if !valid_digest(email_sha256) {
            return Err(CoreError::Invalid);
        }
        sqlx::query("SELECT * FROM control.account_route WHERE wid=$1 AND email_sha256=$2 ORDER BY issuer,subject")
            .bind(self.unified_wid()?).bind(email_sha256)
            .fetch_all(self.connection()).await.map_err(db_error)?.into_iter().map(account).collect()
    }

    pub async fn list_account_routes(
        &mut self,
        state: Option<AccountRouteState>,
    ) -> Result<Vec<AccountRoute>> {
        sqlx::query("SELECT * FROM control.account_route WHERE wid=$1 AND ($2::text IS NULL OR state=$2) ORDER BY issuer,subject")
            .bind(self.unified_wid()?).bind(state.map(AccountRouteState::label))
            .fetch_all(self.connection()).await.map_err(db_error)?.into_iter().map(account).collect()
    }
}

impl PgWrite {
    /// Retries preserve the epoch. A subject cannot be rebound to another W.
    pub async fn upsert_account_route(
        &mut self,
        route: &UpsertAccountRoute<'_>,
    ) -> Result<AccountRoute> {
        let wid = self.unified_wid()?;
        if route.account_wid.is_nil()
            || route.account_wid == wid
            || route.issuer.trim().is_empty()
            || route.subject.trim().is_empty()
            || route.email_sha256.is_some_and(|s| !valid_digest(s))
        {
            return Err(CoreError::Invalid);
        }
        let row = sqlx::query(
            "INSERT INTO control.account_route AS a (wid,issuer,subject,account_wid,state,email_sha256,updated_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7)
             ON CONFLICT (wid,issuer,subject) DO UPDATE SET state=excluded.state,
               email_sha256=excluded.email_sha256,updated_at=excluded.updated_at,
               route_epoch=a.route_epoch+(a.state<>excluded.state)::int
             WHERE a.account_wid=excluded.account_wid RETURNING *")
            .bind(wid).bind(route.issuer).bind(route.subject).bind(route.account_wid)
            .bind(route.state.label()).bind(route.email_sha256).bind(now())
            .fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Conflict)?;
        account(row)
    }

    pub async fn set_account_route_state(
        &mut self,
        account_wid: Uuid,
        state: AccountRouteState,
    ) -> Result<AccountRoute> {
        let row = sqlx::query(
            "UPDATE control.account_route SET state=$3,updated_at=$4,route_epoch=route_epoch+(state<>$3)::int
             WHERE wid=$1 AND account_wid=$2 RETURNING *")
            .bind(self.unified_wid()?).bind(account_wid).bind(state.label()).bind(now())
            .fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::NotFound)?;
        account(row)
    }
}

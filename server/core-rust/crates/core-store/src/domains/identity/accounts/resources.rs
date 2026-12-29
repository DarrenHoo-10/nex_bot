use super::*;
use core_wire::internal::{RouteTarget, Target};

pub struct ResolvedAccountResource {
    pub account_wid: Uuid,
    pub state: AccountRouteState,
    pub route_epoch: i64,
    pub resource: Resource,
}

impl<M: Send> PgTx<M> {
    pub async fn lookup_account_resource(
        &mut self,
        kind: &str,
        digest_hex: &str,
    ) -> Result<Option<ResolvedAccountResource>> {
        if !valid_digest(digest_hex) {
            return Err(CoreError::Invalid);
        }
        let row = sqlx::query(
            "SELECT a.account_wid,a.state,a.route_epoch,r.route_version,l.principal
             FROM control.route r JOIN control.resource_route l USING(wid,kind,digest)
             JOIN control.account_route a ON a.wid=r.wid AND a.account_wid=r.target_wid
             WHERE r.wid=$1 AND r.kind=$2 AND r.digest=decode($3,'hex') AND r.target='W'
               AND r.revoked_at IS NULL AND r.expires_at>clock_timestamp()
               AND NOT EXISTS(SELECT FROM control.revocation v WHERE v.wid=r.wid AND v.kind=r.kind AND v.digest=r.digest)
               AND NOT EXISTS(SELECT FROM control.deleted_subjects d WHERE d.wid=a.wid AND d.issuer=a.issuer AND d.subject=a.subject)
               AND NOT EXISTS(SELECT FROM control.identity i WHERE i.wid=a.wid AND i.issuer=a.issuer AND i.subject=a.subject AND i.revoked_at IS NOT NULL)")
            .bind(self.unified_wid()?).bind(kind).bind(digest_hex)
            .fetch_optional(self.connection()).await.map_err(db_error)?;
        row.map(|row| {
            let account_wid = row.try_get("account_wid").map_err(db_error)?;
            Ok(ResolvedAccountResource {
                account_wid,
                state: AccountRouteState::read(&row)?,
                route_epoch: row.try_get("route_epoch").map_err(db_error)?,
                resource: Resource {
                    destination: RouteTarget {
                        wid: account_wid,
                        target: Target::Workspace,
                    },
                    version: row.try_get("route_version").map_err(db_error)?,
                    principal: row.try_get("principal").map_err(db_error)?,
                },
            })
        })
        .transpose()
    }

    /// Distinguish revoked or deleted Rust-managed resources from credentials
    /// that were never migrated, so unified routing denies them locally rather
    /// than forwarding to Node passthrough.
    pub async fn is_account_resource_revoked(
        &mut self,
        kind: &str,
        digest_hex: &str,
    ) -> Result<bool> {
        if !valid_digest(digest_hex) {
            return Err(CoreError::Invalid);
        }
        sqlx::query_scalar(
            "SELECT
               EXISTS(
                 SELECT FROM control.revocation v
                 WHERE v.wid=$1 AND v.kind=$2 AND v.digest=decode($3,'hex')
               )
               OR EXISTS(
                 SELECT FROM control.route r
                 JOIN control.resource_route l USING(wid,kind,digest)
                 JOIN control.account_route a ON a.wid=r.wid AND a.account_wid=r.target_wid
                 WHERE r.wid=$1 AND r.kind=$2 AND r.digest=decode($3,'hex') AND r.target='W'
                   AND (
                     r.revoked_at IS NOT NULL
                     OR a.state='disabled'
                     OR EXISTS(
                       SELECT FROM control.deleted_subjects d
                       WHERE d.wid=a.wid AND d.issuer=a.issuer AND d.subject=a.subject
                     )
                     OR EXISTS(
                       SELECT FROM control.identity i
                       WHERE i.wid=a.wid AND i.issuer=a.issuer AND i.subject=a.subject
                         AND i.revoked_at IS NOT NULL
                     )
                   )
               )",
        )
        .bind(self.unified_wid()?)
        .bind(kind)
        .bind(digest_hex)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }

    /// Inventory for disconnecting pre-cutover streams. Include even expired
    /// and revoked bindings: a socket might predate that change.
    pub async fn list_account_resource_digests(
        &mut self,
        account_wid: Uuid,
        kind: &str,
    ) -> Result<Vec<String>> {
        sqlx::query_scalar(
            "SELECT encode(r.digest,'hex') FROM control.route r
             JOIN control.resource_route l USING(wid,kind,digest)
             JOIN control.account_route a ON a.wid=r.wid AND a.account_wid=r.target_wid
             WHERE r.wid=$1 AND r.target_wid=$2 AND r.kind=$3 AND r.target='W' ORDER BY r.digest",
        )
        .bind(self.unified_wid()?)
        .bind(account_wid)
        .bind(kind)
        .fetch_all(self.connection())
        .await
        .map_err(db_error)
    }
}

impl PgWrite {
    /// Only a proven N owner may move an existing digest to another wid.
    /// A W binding and its principal are permanent. Revocation is final.
    pub async fn upsert_account_resource_route(
        &mut self,
        account_wid: Uuid,
        kind: &str,
        digest: &[u8],
        principal: &str,
        expires_at: i64,
    ) -> Result<i64> {
        if digest.len() != 32
            || principal.trim().is_empty()
            || expires_at <= now()
            || !matches!(
                kind,
                "device"
                    | "device_pair"
                    | "ext"
                    | "ext_pair"
                    | "signal"
                    | "github"
                    | "google_oauth"
                    | "github_oauth"
                    | "feishu_scan"
                    | "cli_image"
                    | "site"
            )
        {
            return Err(CoreError::Invalid);
        }
        let sql = "WITH changed AS (
            INSERT INTO control.route AS r (wid,kind,digest,target_wid,target,route_version,session_version,expires_at)
            SELECT a.wid,$2,$3,a.account_wid,'W',1,0,to_timestamp($6::bigint/1000.0)
            FROM control.account_route a WHERE a.wid=$1 AND a.account_wid=$4
              AND NOT EXISTS(SELECT FROM control.revocation v WHERE v.wid=$1 AND v.kind=$2 AND v.digest=$3)
            ON CONFLICT (wid,kind,digest) DO UPDATE SET target='W',target_wid=excluded.target_wid,
              route_version=r.route_version+1,expires_at=excluded.expires_at
            WHERE r.revoked_at IS NULL
              AND (r.kind NOT IN ('device_pair','ext_pair') OR (r.expires_at>clock_timestamp() AND excluded.expires_at<=r.expires_at))
              AND (r.target_wid=excluded.target_wid OR (r.target='N' AND EXISTS(
                SELECT FROM control.identity i JOIN control.account_route a USING(wid,issuer,subject)
                WHERE i.wid=r.wid AND i.target_wid=r.target_wid AND i.revoked_at IS NULL AND a.account_wid=excluded.target_wid)))
              AND EXISTS(SELECT FROM control.resource_route l WHERE l.wid=r.wid AND l.kind=r.kind AND l.digest=r.digest AND l.principal=$5)
            RETURNING wid,kind,digest,route_version
        ), locator AS (
            INSERT INTO control.resource_route (wid,kind,digest,principal)
            SELECT wid,kind,digest,$5 FROM changed ON CONFLICT (wid,kind,digest) DO NOTHING
        ) SELECT route_version FROM changed";
        sqlx::query_scalar(sql)
            .bind(self.unified_wid()?)
            .bind(kind)
            .bind(digest)
            .bind(account_wid)
            .bind(principal)
            .bind(expires_at)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or(CoreError::Conflict)
    }
}

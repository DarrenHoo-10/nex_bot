use super::*;
use core_wire::internal::{RouteTarget, Target};

pub struct Resource {
    pub destination: RouteTarget,
    pub version: i64,
    pub principal: String,
}
impl<M: Send> PgTx<M> {
    pub async fn resource_route(&mut self, kind: &str, digest: &str) -> Result<Resource> {
        let sql="SELECT r.target_wid,r.target,r.route_version,l.principal
 FROM control.route r JOIN control.resource_route l USING(wid,kind,digest)
 WHERE r.wid=$1 AND r.kind=$2 AND r.digest=decode($3,'hex')
 AND r.revoked_at IS NULL AND r.expires_at>clock_timestamp()
 AND NOT EXISTS(SELECT FROM control.revocation v WHERE v.wid=r.wid AND v.kind=r.kind AND v.digest=r.digest)
 AND NOT EXISTS(SELECT FROM control.identity i LEFT JOIN control.deleted_subjects d USING(wid,issuer,subject)
 WHERE i.wid=r.wid AND i.target_wid=r.target_wid AND (i.revoked_at IS NOT NULL OR d.deleted_at IS NOT NULL))";
        let (wid, backend, version, principal): (Uuid, String, i64, String) = sqlx::query_as(sql)
            .bind(self.context().wid())
            .bind(kind)
            .bind(digest)
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?
            .ok_or(CoreError::Unauthorized)?;
        let target = match backend.as_str() {
            "W" => Target::Workspace,
            "N" => Target::Legacy,
            _ => return Err(CoreError::Busy),
        };
        Ok(Resource {
            destination: RouteTarget { wid, target },
            version,
            principal,
        })
    }
}
impl PgWrite {
    /// A higher version may extend the same binding. Never reassign a
    /// standing credential to a different principal or clear a revocation.
    /// A Linux pairing code is single-use. Only its original directory
    /// receipt is replayable, never a new issuance for the same digest.
    pub async fn register_resource(
        &mut self,
        kind: &str,
        digest: &str,
        resource: &Resource,
        expires: i64,
    ) -> Result<()> {
        let w = self.context().wid();
        let d = resource.destination;
        if expires <= now()
            || resource.version < 1
            || resource.principal.trim().is_empty()
            || d.wid == w
        {
            return Err(CoreError::Invalid);
        }
        let sql="INSERT INTO control.route AS r(wid,kind,digest,target_wid,target,route_version,session_version,expires_at)
 SELECT $1,$2,decode($3,'hex'),$4,$5,$6,0,to_timestamp($7::bigint/1000.0)
 WHERE NOT EXISTS(SELECT FROM control.revocation WHERE wid=$1 AND kind=$2 AND digest=decode($3,'hex'))
 ON CONFLICT(wid,kind,digest) DO UPDATE SET route_version=excluded.route_version,expires_at=excluded.expires_at
 WHERE r.kind<>'device_pair' AND r.target_wid=excluded.target_wid AND r.target=excluded.target AND r.revoked_at IS NULL
 AND (r.route_version<excluded.route_version OR (r.route_version=excluded.route_version AND r.expires_at=excluded.expires_at))";
        let n = sqlx::query(sql)
            .bind(w)
            .bind(kind)
            .bind(digest)
            .bind(d.wid)
            .bind(if d.target == Target::Workspace {
                "W"
            } else {
                "N"
            })
            .bind(resource.version)
            .bind(expires)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if n != 1 {
            return Err(CoreError::Conflict);
        }
        let sql = "INSERT INTO control.resource_route AS a VALUES($1,$2,decode($3,'hex'),$4) ON CONFLICT(wid,kind,digest) DO UPDATE SET principal=excluded.principal WHERE a.principal=excluded.principal";
        let n = sqlx::query(sql)
            .bind(w)
            .bind(kind)
            .bind(digest)
            .bind(&resource.principal)
            .execute(self.connection())
            .await
            .map_err(db_error)?
            .rows_affected();
        if n != 1 {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    pub async fn revoke_resource(&mut self, kind: &str, digest: &str, wid: Uuid) -> Result<()> {
        let sql = "INSERT INTO control.revocation SELECT wid,kind,digest,route_version,clock_timestamp() FROM control.route WHERE wid=$1 AND kind=$2 AND digest=decode($3,'hex') AND target_wid=$4 AND kind<>'session' ON CONFLICT DO NOTHING";
        sqlx::query(sql)
            .bind(self.context().wid())
            .bind(kind)
            .bind(digest)
            .bind(wid)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
}

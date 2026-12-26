use super::*;
use core_wire::internal::{RouteTarget, Target};
impl crate::postgres::PgRead {
    /// Use the same scoped owner function as the writer without taking
    /// ownership or making a write claim for a delivery check.
    pub async fn current_push_binding(
        &mut self,
        b: &core_wire::domains::sync_push::Binding,
    ) -> Result<bool> {
        if b.hashes.is_empty() || b.hashes.len() > 2 || b.target.is_nil() || b.version.is_nil() {
            return Err(CoreError::Invalid);
        }
        sqlx::query_scalar(
            "SELECT bool_and(control.push_binding(app.current_wid(),d,$2,$3,false))
            FROM unnest($1::text[]) AS u(d)",
        )
        .bind(&b.hashes)
        .bind(b.target)
        .bind(b.version)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
}
impl PgWrite {
    pub async fn rename_device_session(
        &mut self,
        id: Option<&str>,
        machine: Option<&str>,
        name: &str,
    ) -> Result<()> {
        if name.trim().is_empty()
            || name.encode_utf16().count() > 100
            || id.is_none() && machine.is_none()
        {
            return Err(CoreError::Invalid);
        }
        let n=sqlx::query("UPDATE control.client_sessions c SET name=$3 FROM control.user_sessions s
         WHERE c.wid=app.current_wid() AND s.wid=c.wid AND c.session_id=s.id AND s.revoked_at IS NULL AND s.expires_at>$4
          AND s.workspace_id='personal' AND s.user_id='local-owner' AND ($1::text IS NULL OR s.id=$1)
          AND ($2::text IS NULL OR c.client_instance_hash=$2)")
          .bind(id).bind(machine).bind(name).bind(now()).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n == 0 {
            return Err(CoreError::NotFound);
        }
        Ok(())
    }
}

impl<M: Send> PgTx<M> {
    // The single active G fences the receipt key before taking the snapshot.
    pub async fn directory_applied(&mut self, target: Uuid, key: &str) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM control.directory_receipt WHERE wid=app.current_wid() AND target_wid=$1 AND effect_key=$2)")
         .bind(target).bind(key).fetch_one(self.connection()).await.map_err(db_error)
    }
}
impl PgWrite {
    async fn lock_directory(&mut self, target: Uuid, key: &str) -> Result<()> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('d02:'||app.current_wid()::text||$1::uuid::text||$2,0))")
        .bind(target).bind(key).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn apply_device(
        &mut self,
        target: Uuid,
        key: &str,
        device: &str,
        version: i64,
        digest: Option<&str>,
    ) -> Result<()> {
        if device.is_empty()
            || version < 1
            || key.is_empty()
            || digest.is_some_and(|v| !valid_digest(v))
        {
            return Err(CoreError::Invalid);
        }
        let fingerprint = hash(
            &serde_json::to_string(&(device, version, digest)).map_err(|_| CoreError::Invalid)?,
        );
        self.lock_directory(target, key).await?;
        let n=sqlx::query("INSERT INTO control.directory_receipt VALUES(app.current_wid(),$1,$2,$3) ON CONFLICT DO NOTHING")
          .bind(target).bind(key).bind(&fingerprint).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n == 0 {
            let previous:String=sqlx::query_scalar("SELECT request_hash FROM control.directory_receipt WHERE wid=app.current_wid() AND target_wid=$1 AND effect_key=$2")
             .bind(target).bind(key).fetch_one(self.connection()).await.map_err(db_error)?;
            return if previous == fingerprint {
                Ok(())
            } else {
                Err(CoreError::Conflict)
            };
        }
        self.lock_directory(target, &format!("device:{device}"))
            .await?;
        let current:Option<(i64,Option<String>)>=sqlx::query_as("SELECT version,digest FROM control.directory_head WHERE wid=app.current_wid() AND target_wid=$1 AND kind='device' AND object_id=$2")
          .bind(target).bind(device).fetch_optional(self.connection()).await.map_err(db_error)?;
        let current=match current{
            Some(v)=>Some(v),
            None=>sqlx::query_as("SELECT r.route_version,encode(r.digest,'hex') FROM control.resource_route x JOIN control.route r USING(wid,kind,digest)
              WHERE r.wid=app.current_wid() AND r.target_wid=$1 AND r.kind='device' AND x.principal=$2 AND r.revoked_at IS NULL ORDER BY r.route_version DESC LIMIT 1")
              .bind(target).bind(device).fetch_optional(self.connection()).await.map_err(db_error)?
        };
        if let Some((v, prior)) = current {
            if v > version || (v == version && (prior.is_none() || prior.as_deref() == digest)) {
                return Ok(());
            }
            if v == version && digest.is_some() {
                return Err(CoreError::Conflict);
            }
            if let Some(old) = prior
                && Some(old.as_str()) != digest
            {
                self.revoke_resource("device", &old, target).await?;
            }
        }
        if let Some(d) = digest {
            self.register_resource(
                "device",
                d,
                &Resource {
                    destination: RouteTarget {
                        wid: target,
                        target: Target::Workspace,
                    },
                    principal: device.into(),
                    version,
                },
                253402300799000,
            )
            .await?;
        }
        sqlx::query("INSERT INTO control.directory_head VALUES(app.current_wid(),$1,'device',$2,$3,$4)
            ON CONFLICT(wid,target_wid,kind,object_id) DO UPDATE SET version=excluded.version,digest=excluded.digest")
          .bind(target).bind(device).bind(version).bind(digest).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn apply_callback(&mut self, target: Uuid, r: &CallbackRoute) -> Result<()> {
        let allowed = match r.kind.as_str() {
            "github" => r
                .principal
                .strip_prefix("github.hook:")
                .is_some_and(|id| !id.is_empty() && hash(id) == r.digest),
            "google_oauth" => r.principal == "oauth.gmail",
            "github_oauth" => r.principal == "oauth.github",
            _ => false,
        };
        if !allowed || !valid_digest(&r.digest) || r.version < 1 {
            return Err(CoreError::Invalid);
        }
        let n=sqlx::query("INSERT INTO control.directory_head AS h VALUES(app.current_wid(),$1,$2,$3,$4,$3)
          ON CONFLICT(wid,target_wid,kind,object_id) DO UPDATE SET version=excluded.version WHERE h.version<excluded.version")
          .bind(target).bind(&r.kind).bind(&r.digest).bind(r.version).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n == 0 {
            return Ok(());
        }
        if r.expires <= now() {
            // A disabled monitor can be enabled again with the same id.
            sqlx::query("UPDATE control.route SET expires_at=clock_timestamp(),route_version=$4 WHERE wid=app.current_wid() AND target_wid=$1 AND kind=$2 AND digest=decode($3,'hex') AND route_version<$4")
            .bind(target).bind(&r.kind).bind(&r.digest).bind(r.version).execute(self.connection()).await.map_err(db_error)?;
            return Ok(());
        }
        self.register_resource(
            &r.kind,
            &r.digest,
            &Resource {
                destination: RouteTarget {
                    wid: target,
                    target: Target::Workspace,
                },
                version: r.version,
                principal: r.principal.clone(),
            },
            r.expires,
        )
        .await
    }
}
fn valid_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

mod calls;
mod masks;
mod preview;
mod read_media;
pub use masks::{DeviceInjection, DeviceMasks, PreparedDeviceResult};
pub use read_media::{
    DeviceReadContext, DeviceReadTarget, PreparedReadMedia, PreparedUpload,
    finalize_device_read_json,
};
mod results;
pub use results::{
    DeviceDisconnected, DeviceReceipt, DeviceUnknown, UpgradeProgress, UpgradeReconnect,
};
const DEVICE_STALE_GRANTS: &str = "UPDATE app.device_grants SET status='stale' WHERE wid=$1 AND device_id=$2 AND status='active' AND local_policy_version<>$3";
mod directory;
use crate::{
    ReadTx,
    postgres::{PgTx, PgWrite, db_error},
};
pub use calls::*;
use core_domain::{
    CoreError, Result,
    domains::{
        devices::*,
        sync_push::{error, now_ms},
    },
    legacy_digest::hash,
};
use core_wire::domains::devices::Paired;
pub use directory::{DirectoryObservation, PendingPairing};
use serde_json::{Value, json};
use sqlx::{Row, postgres::PgRow};
use subtle::ConstantTimeEq;
use uuid::Uuid;

fn id() -> String {
    Uuid::new_v4().to_string()
}
pub struct Device {
    pub created: i64,
    pub seen: Option<i64>,
    pub id: String,
    pub name: String,
    pub platform: String,
    pub status: String,
    pub session: Option<String>,
    pub machine: Option<String>,
    pub connection: Option<Uuid>,
    pub scope: Value,
    pub upgrade: Option<Value>,
}
fn device(r: PgRow) -> Result<Device> {
    Ok(Device {
        created: r.try_get("created_at").map_err(db_error)?,
        seen: r.try_get("last_seen_at").map_err(db_error)?,
        id: r.try_get("id").map_err(db_error)?,
        name: r.try_get("name").map_err(db_error)?,
        platform: r.try_get("platform").map_err(db_error)?,
        status: r.try_get("status").map_err(db_error)?,
        session: r.try_get("session_id").map_err(db_error)?,
        machine: r.try_get("machine_id").map_err(db_error)?,
        connection: r.try_get("connection").map_err(db_error)?,
        scope: r.try_get("scope").map_err(db_error)?,
        upgrade: r.try_get("upgrade").map_err(db_error)?,
    })
}
impl<M: Send> PgTx<M> {
    pub async fn devices(&mut self, owner: &Owner, device_id: Option<&str>) -> Result<Vec<Device>> {
        let w = self.context().wid();
        sqlx::query("SELECT d.*,coalesce(g.scope_json::jsonb,'{}') AS scope FROM app.devices d LEFT JOIN app.device_local_grants g ON g.wid=d.wid AND g.device_id=d.id AND g.local_grant_id='shared' AND g.status='active'
 WHERE d.wid=$1 AND d.workspace_id=$2 AND d.owner_user_id=$3 AND ($4::text IS NULL OR d.id=$4) ORDER BY d.created_at,d.id")
 .bind(w).bind(&owner.workspace).bind(&owner.user).bind(device_id).fetch_all(self.connection()).await.map_err(db_error)?.into_iter().map(device).collect()
    }
    pub async fn device_local_grant(
        &mut self,
        owner: &Owner,
        device_id: &str,
    ) -> Result<Option<(i64, Value)>> {
        let w = self.context().wid();
        sqlx::query_as(
            "SELECT g.policy_version,g.scope_json::jsonb
             FROM app.device_local_grants g
             JOIN app.devices d ON (d.wid,d.id)=(g.wid,g.device_id)
             WHERE g.wid=$1 AND g.device_id=$2 AND g.local_grant_id='shared'
               AND g.status='active' AND d.status='bound'
               AND g.workspace_id=$3 AND g.owner_user_id=$4
               AND (d.workspace_id,d.owner_user_id)=(g.workspace_id,g.owner_user_id)",
        )
        .bind(w)
        .bind(device_id)
        .bind(&owner.workspace)
        .bind(&owner.user)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn task_client_session(
        &mut self,
        owner: &Owner,
        task_id: &str,
    ) -> Result<Option<(String, String)>> {
        let w = self.context().wid();
        sqlx::query_as(
            "SELECT i.sender_session_id,c.name
             FROM app.conversation_inputs i
             JOIN app.client_sessions c ON (c.wid,c.session_id)=(i.wid,i.sender_session_id)
             JOIN app.user_sessions s ON (s.wid,s.id)=(c.wid,c.session_id)
             WHERE i.wid=$1 AND i.task_id=$2 AND i.status='accepted'
               AND i.workspace_id=$3 AND i.owner_user_id=$4
               AND s.workspace_id=$3 AND s.user_id=$4
             ORDER BY i.input_seq DESC
             LIMIT 1",
        )
        .bind(w)
        .bind(task_id)
        .bind(&owner.workspace)
        .bind(&owner.user)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn session_bound_device(
        &mut self,
        owner: &Owner,
        session_id: &str,
    ) -> Result<Option<String>> {
        let w = self.context().wid();
        sqlx::query_scalar(
            "SELECT d.id
             FROM app.devices d
             WHERE d.wid=$1 AND d.workspace_id=$2 AND d.owner_user_id=$3
               AND d.session_id=$4 AND d.status='bound'
             ORDER BY d.created_at,d.id
             LIMIT 1",
        )
        .bind(w)
        .bind(&owner.workspace)
        .bind(&owner.user)
        .bind(session_id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)
    }
    /// A rotated phone ticket is single use. Its established connection
    /// expires with the login, not with the short-lived pairing ticket.
    pub async fn check_device_connection(&mut self, link: &Link) -> Result<()> {
        let w = self.context().wid();
        let current:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.devices d JOIN app.device_credentials c
          ON c.wid=d.wid AND c.device_id=d.id WHERE d.wid=$1 AND d.id=$2 AND d.connection=$3
          AND d.status='bound' AND c.id=$4 AND c.generation=$5 AND c.status=$6 AND ($7 OR c.access_expires_at>$8))")
          .bind(w).bind(&link.device).bind(link.socket).bind(&link.credential).bind(link.generation)
          .bind(if link.phone{"rotated"}else{"active"}).bind(link.phone).bind(now_ms()).fetch_one(self.connection()).await.map_err(db_error)?;
        if current {
            Ok(())
        } else {
            Err(CoreError::Forbidden)
        }
    }
    pub async fn device_token(&mut self, token: &str) -> Result<Link> {
        let mode = core_domain::site::account::route_mode().map_err(|_| CoreError::Unauthorized)?;
        if !valid_device_token_for_mode(token, &mode) {
            return Err(CoreError::Unauthorized);
        }
        let w = self.context().wid();
        let r=sqlx::query("SELECT d.id,d.platform,d.session_id,c.id AS credential,c.generation FROM app.device_credentials c JOIN app.devices d ON c.wid=d.wid AND c.device_id=d.id
 WHERE d.wid=$1 AND c.access_hash=$2 AND c.status='active' AND c.access_expires_at>$3 AND d.status='bound'")
 .bind(w).bind(hash(token)).bind(now_ms()).fetch_optional(self.connection()).await.map_err(db_error)?.ok_or(CoreError::Unauthorized)?;
        Ok(Link {
            device: r.try_get("id").map_err(db_error)?,
            credential: r.try_get("credential").map_err(db_error)?,
            generation: r.try_get("generation").map_err(db_error)?,
            socket: Uuid::new_v4(),
            phone: r.try_get::<String, _>("platform").map_err(db_error)? == "android",
            session: r.try_get("session_id").map_err(db_error)?,
        })
    }
}
impl PgWrite {
    pub async fn pairing_code(&mut self, name: &str) -> Result<PendingPairing> {
        let w = self.context().wid();
        let at = now_ms();
        sqlx::query("DELETE FROM app.device_pair_codes WHERE wid=$1 AND expires_at<=$2")
            .bind(w)
            .bind(at)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        let code = core_domain::site::account::try_pairing(make_code()?)?;
        let expires = at + 600000;
        let n=sqlx::query("INSERT INTO app.device_pair_codes SELECT $1,$2,$3,$4 WHERE (SELECT count(*) FROM app.device_pair_codes WHERE wid=$1)<20")
 .bind(w).bind(hash(&normalize(&code))).bind(limited(name.trim(),80)).bind(expires).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n == 0 {
            return Err(bad("未使用的配对码过多，请 10 分钟后再试"));
        }
        // No code in the outbox. D02 keys the scope-specific routing digest
        // at G; only this workspace can consume the one-time code.
        let key = self
            .queue_directory(&PairRegistration::locator(
                &hash(&normalize(&code)),
                expires,
            ))
            .await?;
        Ok(PendingPairing {
            code,
            expires,
            key,
            issuer: self.context().clone(),
            fence: self.fence().clone(),
        })
    }
    pub async fn claim_linux(
        &mut self,
        owner: &Owner,
        input: &Value,
        issued_until: i64,
    ) -> Result<Paired> {
        let w = self.context().wid();
        let code = normalize(input["code"].as_str().unwrap_or_default());
        let name:Option<String>=sqlx::query_scalar("DELETE FROM app.device_pair_codes WHERE wid=$1 AND digest=$2 AND expires_at>$3 AND expires_at=$4 RETURNING name")
 .bind(w).bind(hash(&code)).bind(now_ms()).bind(issued_until).fetch_optional(self.connection()).await.map_err(db_error)?;
        let name = name.ok_or(error(
            404,
            "配对码无效或已过期，请在 NexBot「设备」里重新生成",
        ))?;
        let name = if name.is_empty() {
            limited(
                input["name"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| *c >= ' ')
                    .collect::<String>()
                    .trim(),
                80,
            )
        } else {
            name
        };
        self.pair_device(
            owner,
            if name.is_empty() { "Linux" } else { &name },
            None,
            "linux",
            machine_id(input["machineId"].as_str()).as_deref(),
            &[],
        )
        .await
    }
    pub async fn pair_device(
        &mut self,
        owner: &Owner,
        name: &str,
        session: Option<&str>,
        platform: &str,
        machine: Option<&str>,
        legacy_sessions: &[String],
    ) -> Result<Paired> {
        let w = self.context().wid();
        let at = now_ms();
        let phone = platform == "android";
        let existing=sqlx::query_as::<_,(String,String,i64)>("SELECT id,status,version FROM app.devices WHERE wid=$1 AND workspace_id=$2 AND owner_user_id=$3 AND
 (CASE WHEN $4 THEN platform='android' AND session_id=$5 ELSE platform<>'android' AND (machine_id=$6 OR (machine_id IS NULL AND session_id=ANY($7))) END)
 ORDER BY (machine_id IS NOT NULL) DESC,(status='bound') DESC,coalesce(last_seen_at,created_at) DESC LIMIT 1")
 .bind(w).bind(&owner.workspace).bind(&owner.user).bind(phone).bind(session).bind(machine).bind(legacy_sessions).fetch_optional(self.connection()).await.map_err(db_error)?;
        let device = if let Some((device, status, version)) = existing {
            if owner.host.as_ref() == Some(&device) {
                return Err(CoreError::Forbidden);
            }
            if phone && status != "bound" {
                return Err(error(403, "手机授权已撤销，请重新登录"));
            }
            // Claim this binding revision before changing any credentials. A
            // concurrent revocation must not be undone by a stale pairing.
            let changed = if phone {
                sqlx::query(
                    "UPDATE app.devices SET version=version+1
                     WHERE wid=$1 AND id=$2 AND version=$3 AND status='bound'
                       AND platform='android' AND session_id=$4",
                )
                .bind(w)
                .bind(&device)
                .bind(version)
                .bind(session)
                .execute(self.connection())
                .await
                .map_err(db_error)?
            } else {
                sqlx::query(
                    "UPDATE app.devices SET name=coalesce(nullif(name,''),$3),platform=$4,
                       status='bound',session_id=$5,machine_id=$6,revoked_at=NULL,
                       version=version+1,connection=NULL
                     WHERE wid=$1 AND id=$2 AND version=$7 AND platform<>'android'
                       AND (machine_id=$6 OR (machine_id IS NULL AND session_id=ANY($8)))",
                )
                .bind(w)
                .bind(&device)
                .bind(name)
                .bind(platform)
                .bind(session)
                .bind(machine)
                .bind(version)
                .bind(legacy_sessions)
                .execute(self.connection())
                .await
                .map_err(db_error)?
            };
            if changed.rows_affected() != 1 {
                return Err(CoreError::Conflict);
            }
            if !phone {
                sqlx::query("UPDATE app.device_credentials SET status='revoked' WHERE wid=$1 AND device_id=$2 AND status='active'").bind(w).bind(&device).execute(self.connection()).await.map_err(db_error)?;
            }
            device
        } else {
            let device = id();
            sqlx::query("INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,session_id,machine_id,created_at,version) VALUES($1,$2,$3,$4,$5,$6,'dcp/1','bound','[]',$7,$8,$9,1)")
 .bind(w).bind(&device).bind(&owner.workspace).bind(&owner.user).bind(name).bind(platform).bind(session).bind(machine).bind(at).execute(self.connection()).await.map_err(db_error)?;
            device
        };
        let token = core_domain::site::account::try_routed(ticket()?)?;
        let access = hash(&token);
        let refresh = hash(&ticket()?);
        let expires = at + if phone { 60000 } else { 365 * 86400000_i64 };
        let credential = id();
        let rotated=phone&&sqlx::query("UPDATE app.device_credentials SET generation=generation+1,access_hash=$3,refresh_hash=$4,status='active',issued_at=$5,access_expires_at=$6,refresh_idle_expires_at=$6,family_expires_at=$6 WHERE wid=$1 AND device_id=$2")
 .bind(w).bind(&device).bind(&access).bind(&refresh).bind(at).bind(expires).execute(self.connection()).await.map_err(db_error)?.rows_affected()>0;
        if !rotated {
            sqlx::query("INSERT INTO app.device_credentials VALUES($1,$2,$3,$4,1,$5,$6,'active',$7,$8,$8,$8)")
 .bind(w).bind(&credential).bind(&device).bind(id()).bind(access).bind(refresh).bind(at).bind(expires).execute(self.connection()).await.map_err(db_error)?;
        }
        self.queue_directory(&device).await?;
        Ok(Paired {
            device_id: device,
            token,
            credential_id: (!phone).then_some(credential),
            core_id: if phone {
                Some(owner.core.clone())
            } else if session.is_none() {
                Some(owner.public_core.clone())
            } else {
                None
            },
        })
    }
    pub async fn device_binding(
        &mut self,
        owner: &Owner,
        device: &str,
        token: Option<&str>,
        caller: &str,
        login: &Login,
    ) -> Result<Value> {
        let w = self.context().wid();
        let (mut out, relink) = self
            .inspect_device_binding(owner, device, token, caller, login)
            .await?;
        if relink {
            let machine = login.machine.as_deref();
            let linked=sqlx::query("UPDATE app.devices SET session_id=$3,version=version+1,machine_id=coalesce(machine_id,$4) WHERE wid=$1 AND id=$2 AND (machine_id IS NOT NULL OR NOT EXISTS(SELECT FROM app.devices WHERE wid=$1 AND machine_id=$4)) AND (session_id IS DISTINCT FROM $3 OR machine_id IS NULL AND $4 IS NOT NULL)")
 .bind(w).bind(device).bind(caller).bind(machine).execute(self.connection()).await.map_err(db_error)?.rows_affected();
            if linked == 1 {
                self.queue_directory(device).await?;
                out["sessionId"] = json!(caller);
            }
        }
        Ok(out)
    }
    pub async fn revoke_device(
        &mut self,
        owner: &Owner,
        device: &str,
        v: &Value,
    ) -> Result<Option<&'static str>> {
        if owner.host.as_deref() == Some(device) {
            return Err(bad("主设备无需撤销配对；可在助手的工具权限中限制能力"));
        }
        let w = self.context().wid();
        let Some(d) = self.devices(owner, Some(device)).await?.pop() else {
            return Ok(Some("not_found"));
        };
        let own = is_self_revoke(v);
        if own {
            if d.status == "revoked" {
                return Ok(Some("already_revoked"));
            }
            if v.get("expectedCredentialId").is_none() && v.get("deviceToken").is_none() {
                return Ok(Some("proof_required"));
            }
            // A proof mismatch is a successful API response. Undo the tentative
            // device write even when the caller commits the rest of its work.
            self.begin_item().await?;
        }
        let result = self.revoke_binding(owner, device, own.then_some(v)).await;
        if own {
            match self.end_item(result).await? {
                Ok(true) => (),
                Ok(false) => return Ok(Some("already_revoked")),
                Err(CoreError::Unauthorized) => return Ok(Some("credential_mismatch")),
                Err(error) => return Err(error),
            }
        } else if !result? {
            return Ok(Some("not_found"));
        }
        for table in ["device_credentials", "device_grants", "device_local_grants"] {
            sqlx::query(&format!(
                "UPDATE app.{table} SET status='revoked' WHERE wid=$1 AND device_id=$2 AND status<>'revoked'"
            ))
            .bind(w)
            .bind(device)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        self.queue_directory(device).await?;
        Ok(None)
    }
    async fn revoke_binding(
        &mut self,
        owner: &Owner,
        device: &str,
        proof: Option<&Value>,
    ) -> Result<bool> {
        let w = self.context().wid();
        let changed = sqlx::query(
            "UPDATE app.devices SET status='revoked',revoked_at=$3,connection=NULL,version=version+1
             WHERE wid=$1 AND id=$2 AND workspace_id=$4 AND owner_user_id=$5
               AND (NOT $6 OR status<>'revoked')",
        )
        .bind(w)
        .bind(device)
        .bind(now_ms())
        .bind(&owner.workspace)
        .bind(&owner.user)
        .bind(proof.is_some())
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if changed == 0 {
            return Ok(false);
        }
        let Some(proof) = proof else { return Ok(true) };
        // Pair, attach and revoke all write the device first. A separate
        // statement sees a re-pair or phone consumption we waited behind.
        let active = sqlx::query_as::<_, (String, String)>(
            "SELECT id,access_hash FROM app.device_credentials
             WHERE wid=$1 AND device_id=$2 AND status='active'",
        )
        .bind(w)
        .bind(device)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        let matched = active.is_some_and(|(id, digest)| {
            proof.get("expectedCredentialId").is_none_or(|v| {
                v.as_str()
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty() && s == id)
            }) && proof
                .get("deviceToken")
                .is_none_or(|v| equal_token(v.as_str().unwrap_or_default(), &digest))
        });
        if !matched {
            return Err(CoreError::Unauthorized);
        }
        Ok(true)
    }
    pub async fn rename_device(&mut self, device: &str, name: &str) -> Result<()> {
        let w = self.context().wid();
        let changed = sqlx::query("UPDATE app.devices SET name=$3,version=version+1 WHERE wid=$1 AND id=$2 AND status<>'revoked'").bind(w).bind(device).bind(name).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if changed == 0 {
            return Err(bad("设备不存在"));
        }
        self.queue_directory(device).await.map(|_| ())
    }
    pub async fn attach_device(&mut self, link: &Link) -> Result<()> {
        self.begin_item().await?;
        let result = self.attach_current_credential(link).await;
        self.end_item(result).await?
    }
    async fn attach_current_credential(&mut self, link: &Link) -> Result<()> {
        let w = self.context().wid();
        // Do not check credentials in an EXISTS on the device UPDATE. After a
        // concurrent writer commits, that subquery can still see the old ticket.
        let changed = sqlx::query(
            "UPDATE app.devices SET connection=$3
             WHERE wid=$1 AND id=$2 AND status='bound' AND (platform='android')=$4
               AND (NOT $4 OR session_id=$5)",
        )
        .bind(w)
        .bind(&link.device)
        .bind(link.socket)
        .bind(link.phone)
        .bind(&link.session)
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if changed != 1 {
            return Err(CoreError::Unauthorized);
        }
        if !link.phone {
            return self
                .check_device_connection(link)
                .await
                .map_err(|error| match error {
                    CoreError::Forbidden => CoreError::Unauthorized,
                    error => error,
                });
        }
        let consumed = sqlx::query(
            "UPDATE app.device_credentials SET status='rotated'
             WHERE wid=$1 AND device_id=$2 AND id=$3 AND generation=$4
               AND status='active' AND access_expires_at>$5",
        )
        .bind(w)
        .bind(&link.device)
        .bind(&link.credential)
        .bind(link.generation)
        .bind(now_ms())
        .execute(self.connection())
        .await
        .map_err(db_error)?
        .rows_affected();
        if consumed != 1 {
            return Err(CoreError::Unauthorized);
        }
        Ok(())
    }
    pub async fn guard_connection(&mut self, link: &Link) -> Result<()> {
        let w = self.context().wid();
        let current=sqlx::query("SELECT d.id FROM app.devices d JOIN app.device_credentials c ON c.wid=d.wid AND c.device_id=d.id
 WHERE d.wid=$1 AND d.id=$2 AND d.connection=$3 AND d.status='bound' AND c.id=$4 AND c.generation=$5 AND c.status=$6 AND ($7 OR c.access_expires_at>$8) FOR UPDATE OF d")
 .bind(w).bind(&link.device).bind(link.socket).bind(&link.credential).bind(link.generation).bind(if link.phone{"rotated"}else{"active"}).bind(link.phone).bind(now_ms()).fetch_optional(self.connection()).await.map_err(db_error)?;
        current.ok_or(CoreError::Forbidden)?;
        // A phone re-pair rotates the ticket but leaves the previous socket
        // for disconnect cleanup. Recheck its generation after any wait.
        if link.phone {
            self.check_device_connection(link).await?;
        }
        Ok(())
    }
    pub async fn device_hello(&mut self, link: &Link, h: &Hello) -> Result<()> {
        self.guard_connection(link).await?;
        let w = self.context().wid();
        let at = now_ms();
        sqlx::query("UPDATE app.devices SET platform=$3,last_seen_at=$4,capabilities_json=$5,
 machine_id=CASE WHEN platform<>'android' AND machine_id IS NULL AND NOT EXISTS(SELECT FROM app.devices WHERE wid=$1 AND machine_id=$6) THEN $6 ELSE machine_id END WHERE wid=$1 AND id=$2")
 .bind(w).bind(&link.device).bind(h.platform).bind(at).bind(json!(h.capabilities).to_string()).bind(&h.machine).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query("INSERT INTO app.device_local_grants SELECT wid,id,'shared',workspace_id,owner_user_id,$3,$4,'active',$5 FROM app.devices WHERE wid=$1 AND id=$2
 ON CONFLICT(wid,device_id,local_grant_id) DO UPDATE SET policy_version=$3,scope_json=$4,status='active',reported_at=$5")
 .bind(w).bind(&link.device).bind(h.policy).bind(h.scope.to_string()).bind(at).execute(self.connection()).await.map_err(db_error)?;
        sqlx::query(DEVICE_STALE_GRANTS)
            .bind(w)
            .bind(&link.device)
            .bind(h.policy)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
    pub async fn device_upgrade(&mut self, device: &str, state: Option<&Value>) -> Result<()> {
        let w = self.context().wid();
        sqlx::query("UPDATE app.devices SET upgrade=$3 WHERE wid=$1 AND id=$2 AND status='bound'")
            .bind(w)
            .bind(device)
            .bind(state)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        Ok(())
    }
}
fn equal_token(raw: &str, digest: &str) -> bool {
    !raw.trim().is_empty() && bool::from(hash(raw.trim()).as_bytes().ct_eq(digest.as_bytes()))
}
fn valid_device_token_for_mode(token: &str, mode: &core_domain::site::account::RouteMode) -> bool {
    if token.is_empty() || token.len() > 200 {
        return false;
    }
    if matches!(
        mode,
        core_domain::site::account::RouteMode::ForwardMigrated(_)
    ) {
        return core_domain::site::account::strip_routed_for_mode(token, mode).is_some_and(|raw| {
            raw.len() == 43
                && raw
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        });
    }
    true
}
impl PgWrite {
    pub async fn collector_identity(&mut self, link: &Link, scope: &Value) -> Result<()> {
        let w = self.context().wid();
        sqlx::query("UPDATE app.device_local_grants SET scope_json=$3,reported_at=$4 WHERE wid=$1 AND device_id=$2 AND local_grant_id='shared'").bind(w).bind(&link.device).bind(scope.to_string()).bind(now_ms()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}

impl<M: Send> PgTx<M> {
    pub async fn inspect_device_binding(
        &mut self,
        owner: &Owner,
        device: &str,
        token: Option<&str>,
        caller: &str,
        login: &Login,
    ) -> Result<(Value, bool)> {
        let mut relink = false;
        let w = self.context().wid();
        let row = self.devices(owner, Some(device)).await?.pop();
        let credential=sqlx::query_as::<_,(String,String)>("SELECT id,access_hash FROM app.device_credentials WHERE wid=$1 AND device_id=$2 AND status='active'")
 .bind(w).bind(device).fetch_optional(self.connection()).await.map_err(db_error)?;
        let matched = token
            .zip(credential.as_ref())
            .is_some_and(|(s, (_, d))| equal_token(s, d));
        if let Some(d) = &row
            && d.status == "bound"
            && d.platform != "android"
            && owner.host.as_deref() != Some(device)
            && login.client.is_some()
        {
            let machine = login.machine.as_deref();
            let fallback = d.machine.is_none()
                && machine.is_some()
                && login.platform.as_deref() == Some(&d.platform)
                && !login
                    .sessions
                    .iter()
                    .any(|s| Some(&s.0) == d.session.as_ref());
            relink =
                (matched || (machine.is_some() && machine == d.machine.as_deref()) || fallback)
                    && (d.session.as_deref() != Some(caller)
                        || d.machine.is_none() && machine.is_some());
        }
        let active = credential
            .filter(|_| row.is_some() && (token.is_none() || matched))
            .map(|(id, _)| id);
        let mut out = json!({"deviceId":device,"credentialId":active,"status":row.as_ref().map_or("not_found",|d|&d.status),"sessionId":row.and_then(|d|d.session)});
        if token.is_some() {
            out["tokenMatchesActive"] = json!(matched)
        }
        Ok((out, relink))
    }
}

impl crate::postgres::PgRead {
    pub async fn state_devices(&mut self) -> Result<Vec<Value>> {
        sqlx::query_scalar("SELECT jsonb_build_object('id',d.id,'name',d.name,'status',d.status,
            'capabilities_json',d.capabilities_json,'credential_id',(SELECT c.id FROM app.device_credentials c
            WHERE c.device_id=d.id AND c.status='active' ORDER BY c.generation DESC LIMIT 1))
            FROM app.devices d WHERE d.workspace_id='personal' AND d.owner_user_id='local-owner'
            ORDER BY d.created_at,d.id")
            .fetch_all(self.connection()).await.map_err(db_error)
    }
}

#[cfg(test)]
mod token_label_tests {
    use super::*;

    #[test]
    fn signup_slot_device_token_checks_full_routed_digest_and_bounds() {
        let raw = ticket().unwrap();
        assert_eq!(raw.len(), 43);
        let token =
            core_domain::site::account::routed_for(raw.clone(), true, Some("0001")).unwrap();
        assert_eq!(token, format!("nxc2_0001_{raw}"));
        assert!(token.len() <= 200);
        let digest = hash(&token);
        assert!(equal_token(&token, &digest));
        assert!(equal_token(&format!("  {token}  "), &digest));
        // Prefix is bound into the credential hash; stripping or swapping slots never matches.
        assert!(!equal_token(&raw, &digest));
        assert!(!equal_token(&format!("nxc1_{raw}"), &digest));
        assert!(!equal_token(&format!("nxc2_0002_{raw}"), &digest));

        // Forward-migrated account (`nxf1_`) strictly refuses unmarked legacy device tokens,
        // `nxc1_`, and `nxc2_` tokens, and binds the `nxf1_` prefix into the stored digest.
        let fwd = core_domain::site::account::RouteMode::ForwardMigrated("a".repeat(64));
        let fwd_token = core_domain::site::account::routed_for_mode(raw.clone(), &fwd).unwrap();
        assert_eq!(fwd_token, format!("nxf1_{raw}"));
        assert!(valid_device_token_for_mode(&fwd_token, &fwd));
        assert!(!valid_device_token_for_mode(&raw, &fwd));
        assert!(!valid_device_token_for_mode(&format!("nxc1_{raw}"), &fwd));
        assert!(!valid_device_token_for_mode(&token, &fwd));
        assert!(!valid_device_token_for_mode("nxf1_short", &fwd));
        let fwd_digest = hash(&fwd_token);
        assert!(equal_token(&fwd_token, &fwd_digest));
        assert!(!equal_token(&raw, &fwd_digest));
        assert!(!equal_token(&format!("nxc1_{raw}"), &fwd_digest));
    }
}

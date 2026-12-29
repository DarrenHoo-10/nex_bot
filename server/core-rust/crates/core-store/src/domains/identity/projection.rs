use super::*;
use core_domain::{access::Principal, domains::devices::Login};
use sqlx::Row;
impl<M: Send> PgTx<M> {
    /// Minimal facts for an already rechecked delegation. A local financial
    /// session cannot inherit native client metadata or internal privileges.
    pub async fn finance_facts(&mut self, session: &Session) -> Result<Facts> {
        let version = i64::try_from(session.version).map_err(|_| CoreError::Unauthorized)?;
        let expires = sqlx::query_scalar(
            "SELECT expires_at FROM control.user_sessions
            WHERE wid=app.current_wid() AND id=$1 AND version=$2 AND protocol='local'
              AND id<>'desktop-owner' AND workspace_id='personal' AND user_id='local-owner'
              AND revoked_at IS NULL AND expires_at>$3",
        )
        .bind(&session.id)
        .bind(version)
        .bind(now())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Unauthorized)?;
        Ok(Facts {
            session: session.id.clone(),
            version,
            expires,
            revoked: None,
            name: None,
            machine: None,
            internal: false,
        })
    }
    /// G only. Never transmit token hashes, upstream references or raw headers.
    pub async fn session_facts(&mut self, id: &str) -> Result<Option<Facts>> {
        let row=sqlx::query("SELECT s.version,s.expires_at,s.revoked_at,c.name,c.client_instance_hash,
            EXISTS(SELECT FROM control.account_flags WHERE wid=s.wid AND key='is_internal' AND value='1') AS internal
            FROM control.user_sessions s LEFT JOIN control.client_sessions c ON c.wid=s.wid AND c.session_id=s.id
            WHERE s.wid=app.current_wid() AND s.id=$1 AND s.workspace_id='personal' AND s.user_id='local-owner' AND s.protocol='native-v1'")
            .bind(id).fetch_optional(self.connection()).await.map_err(db_error)?;
        row.map(|r| {
            Ok(Facts {
                session: id.into(),
                version: r.try_get("version").map_err(db_error)?,
                expires: r.try_get("expires_at").map_err(db_error)?,
                revoked: r.try_get("revoked_at").map_err(db_error)?,
                name: r.try_get("name").map_err(db_error)?,
                machine: r.try_get("client_instance_hash").map_err(db_error)?,
                internal: r.try_get("internal").map_err(db_error)?,
            })
        })
        .transpose()
    }
    pub async fn projection_current(&mut self, f: &Facts) -> Result<bool> {
        sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.user_sessions s LEFT JOIN app.client_sessions c ON c.wid=s.wid AND c.session_id=s.id
           WHERE s.wid=app.current_wid() AND s.id=$1 AND s.version=$2 AND s.revoked_at IS NULL AND s.expires_at=$3
           AND c.name IS NOT DISTINCT FROM $4 AND c.client_instance_hash IS NOT DISTINCT FROM $5)")
            .bind(&f.session).bind(f.version).bind(f.expires).bind(&f.name).bind(&f.machine).fetch_one(self.connection()).await.map_err(db_error)
    }
    pub async fn projected_version(&mut self, id: &str) -> Result<Option<i64>> {
        sqlx::query_scalar("SELECT s.version FROM app.user_sessions s JOIN app.memberships m USING(wid,workspace_id,user_id)
            JOIN app.users u ON u.wid=m.wid AND u.id=m.user_id
            WHERE s.wid=app.current_wid() AND s.id=$1 AND s.workspace_id='personal' AND s.user_id='local-owner'
            AND s.protocol='native-v1' AND s.revoked_at IS NULL AND s.expires_at>$2 AND u.status='active' AND m.status='active'")
            .bind(id).bind(now()).fetch_optional(self.connection()).await.map_err(db_error)
    }
    pub async fn client_session_name(&mut self, id: &str) -> Result<Option<String>> {
        let name: Option<Option<String>> = sqlx::query_scalar(
            "SELECT nullif(btrim(name), '') FROM app.client_sessions WHERE wid=app.current_wid() AND session_id=$1",
        )
        .bind(id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        Ok(name.flatten())
    }
    pub async fn verified_login(
        &mut self,
        local_node: bool,
        platform: Option<String>,
    ) -> Result<Login> {
        let ctx = self.context();
        if !matches!(ctx.principal(),Principal::User(id) if id=="local-owner") {
            return Err(CoreError::Forbidden);
        }
        let session = ctx.session().ok_or(CoreError::Forbidden)?.clone();
        let phone = ctx.capabilities().contains("native-bearer");
        if self.projected_version(&session.id).await? != Some(session.version as i64) {
            return Err(CoreError::Busy);
        }
        let rows:Vec<(String,String,Option<String>)>=sqlx::query_as("SELECT s.id,c.name,c.client_instance_hash FROM app.user_sessions s
            JOIN app.client_sessions c ON c.wid=s.wid AND c.session_id=s.id WHERE s.wid=app.current_wid()
            AND s.workspace_id='personal' AND s.user_id='local-owner' AND s.revoked_at IS NULL AND s.expires_at>$1 ORDER BY s.id")
            .bind(now()).fetch_all(self.connection()).await.map_err(db_error)?;
        let current = rows.iter().find(|r| r.0 == session.id);
        Ok(Login {
            phone_grant_allowed: phone && current.is_some_and(|r| !r.1.is_empty()),
            client: current.map(|r| r.1.clone()),
            machine: current.and_then(|r| r.2.clone()),
            platform,
            local_node,
            sessions: rows
                .into_iter()
                .map(|(id, _, machine)| (id, machine))
                .collect(),
        })
    }
}
impl PgWrite {
    /// Login delivery may race the first authenticated request. Never allow
    /// a delayed grant to undo a newer version or an explicit revocation.
    pub async fn project_session(&mut self, f: &Facts) -> Result<bool> {
        let n=sqlx::query("INSERT INTO app.user_sessions AS s (wid,id,workspace_id,user_id,protocol,expires_at,revoked_at,version)
            VALUES(app.current_wid(),$1,'personal','local-owner','native-v1',$2,$3,$4)
            ON CONFLICT(wid,id) DO UPDATE SET expires_at=excluded.expires_at,revoked_at=excluded.revoked_at,version=excluded.version
            WHERE s.version<=excluded.version AND s.revoked_at IS NULL AND s.user_id='local-owner' AND s.workspace_id='personal' AND s.protocol='native-v1'")
            .bind(&f.session).bind(f.expires).bind(f.revoked).bind(f.version).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n == 0 {
            return Ok(false);
        }
        if let Some(name) = &f.name
            && f.revoked.is_none()
        {
            sqlx::query("INSERT INTO app.client_sessions(wid,session_id,name,client_instance_hash) VALUES(app.current_wid(),$1,$2,$3)
             ON CONFLICT(wid,session_id) DO UPDATE SET name=excluded.name,client_instance_hash=excluded.client_instance_hash")
             .bind(&f.session).bind(name).bind(&f.machine).execute(self.connection()).await.map_err(db_error)?;
        } else {
            sqlx::query(
                "DELETE FROM app.client_sessions WHERE wid=app.current_wid() AND session_id=$1",
            )
            .bind(&f.session)
            .execute(self.connection())
            .await
            .map_err(db_error)?;
        }
        Ok(true)
    }
}

impl crate::postgres::PgRead {
    pub async fn state_avatar(&mut self) -> Result<Option<(serde_json::Value, i64)>> {
        core_domain::domains::todos::owner(self.context())?;
        sqlx::query_as(
            "SELECT coalesce(value_json::jsonb->'appearance','null'::jsonb),version
            FROM app.user_preferences WHERE wid=app.current_wid() AND key='user.avatar'",
        )
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)
    }
}

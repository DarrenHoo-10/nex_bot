use super::*;
use core_domain::{
    access::Principal,
    domains::{
        connectors::RouteChange,
        models::{Account, network::Network},
    },
};
use sqlx::Row;

impl<M: Send> PgTx<M> {
    /// Same predicate for reads and writes. The writer locks the membership,
    /// user, session and optional bot until its mutation commits.
    pub(super) async fn account(
        &mut self,
        bot: Option<&str>,
        network: &Network,
        lock: bool,
    ) -> Result<Account> {
        let ctx = self.context();
        if !matches!(ctx.principal(),Principal::User(id) if id=="local-owner") {
            return Err(CoreError::Forbidden);
        }
        let session = ctx.session().ok_or(CoreError::Forbidden)?.clone();
        let internal = ctx.capabilities().contains("internal-account");
        if !self
            .check_projection(&session.id, session.version as i64, lock)
            .await?
        {
            // A stale projection alone cannot invalidate a browser login.
            return Err(CoreError::Busy);
        }
        if let Some(id) = bot {
            let mut sql="SELECT id FROM app.bots WHERE wid=app.current_wid() AND id=$1 AND workspace_id='personal' AND owner_user_id='local-owner' AND status='active'".to_owned();
            if lock {
                sql.push_str(" FOR SHARE")
            }
            if sqlx::query(&sql)
                .bind(id)
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?
                .is_none()
            {
                return Err(CoreError::NotFound);
            }
        }
        Ok(Account {
            owner: true,
            network: if internal {
                Network::Local
            } else {
                network.clone()
            },
        })
    }
    pub async fn check_projection(&mut self, id: &str, version: i64, lock: bool) -> Result<bool> {
        let mut sql="SELECT s.version FROM app.user_sessions s JOIN app.memberships m USING(wid,workspace_id,user_id)
            JOIN app.users u ON u.wid=m.wid AND u.id=m.user_id
            WHERE s.wid=app.current_wid() AND s.id=$1 AND s.workspace_id='personal' AND s.user_id='local-owner'
            AND s.protocol='native-v1' AND s.revoked_at IS NULL AND s.expires_at>$2 AND u.status='active' AND m.status='active'".to_string();
        if lock {
            sql.push_str(" FOR SHARE OF s,m,u")
        }
        let v: Option<i64> = sqlx::query_scalar(&sql)
            .bind(id)
            .bind(now())
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        Ok(v == Some(version))
    }
    pub async fn pending_callback(&mut self) -> Result<Option<CallbackRoute>> {
        let row = sqlx::query(
            "SELECT kind,digest,principal,expires,version FROM app.identity_callbacks
          WHERE wid=app.current_wid() AND pending AND failures<10 AND due_ms<=$1 ORDER BY queue_no LIMIT 1",
        ).bind(now())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        row.map(|r| {
            Ok(CallbackRoute {
                kind: r.try_get(0).map_err(db_error)?,
                digest: r.try_get(1).map_err(db_error)?,
                principal: r.try_get(2).map_err(db_error)?,
                expires: r.try_get(3).map_err(db_error)?,
                version: r.try_get(4).map_err(db_error)?,
            })
        })
        .transpose()
    }
}
impl PgWrite {
    pub async fn reassign_visible_models(
        &mut self,
        old: Option<&str>,
        new: Option<&str>,
    ) -> Result<()> {
        self.lock_workflow().await?;
        let external =
            sqlx::query_scalar("SELECT bot_id FROM app.external_bots WHERE wid=app.current_wid()")
                .fetch_all(self.connection())
                .await
                .map_err(db_error)?;
        self.reassign_models(old, new, &external).await
    }
    pub async fn queue_callback(&mut self, change: RouteChange<'_>) -> Result<()> {
        let (kind, digest, principal, expires) = match change {
            RouteChange::State {
                hash,
                session,
                expires,
            } => {
                let provider:String=sqlx::query_scalar("SELECT provider FROM app.connector_oauth WHERE wid=app.current_wid() AND state_hash=$1 AND session_id=$2 AND expires_at=$3 AND status='pending'")
                 .bind(hash).bind(session).bind(expires).fetch_one(self.connection()).await.map_err(db_error)?;
                let kind = match provider.as_str() {
                    "gmail" => "google_oauth",
                    "github" => "github_oauth",
                    _ => return Err(CoreError::Invalid),
                };
                (kind, hash.into(), format!("oauth.{provider}"), expires)
            }
            RouteChange::Monitor(id, enabled) => (
                "github",
                hash(id),
                format!("github.hook:{id}"),
                if enabled { 253402300799000 } else { 0 },
            ),
            RouteChange::Consumed(digest) => {
                sqlx::query("UPDATE app.identity_callbacks SET pending=true,failures=0,due_ms=0,rejection=NULL,queue_no=DEFAULT,version=version+1,expires=0
                 WHERE wid=app.current_wid() AND kind IN ('google_oauth','github_oauth') AND digest=$1 AND expires<>0")
                 .bind(digest).execute(self.connection()).await.map_err(db_error)?;
                self.notify_on_commit("identity.callbacks");
                return Ok(());
            }
        };
        sqlx::query("INSERT INTO app.identity_callbacks AS c(wid,kind,digest,principal,expires,version,pending)
          VALUES(app.current_wid(),$1,$2,$3,$4,2,true) ON CONFLICT(wid,kind,digest) DO UPDATE SET
          version=c.version+1,expires=excluded.expires,pending=true,failures=0,due_ms=0,rejection=NULL,queue_no=DEFAULT")
          .bind(kind).bind(digest).bind(principal).bind(expires).execute(self.connection()).await.map_err(db_error)?;
        self.notify_on_commit("identity.callbacks");
        Ok(())
    }
    pub async fn recover_callbacks(&mut self) -> Result<()> {
        sqlx::query(
            "UPDATE app.identity_callbacks SET failures=0,due_ms=0
          WHERE wid=app.current_wid() AND pending AND failures>0 AND rejection IS NULL",
        )
        .execute(self.connection())
        .await
        .map_err(db_error)?;
        Ok(())
    }
    pub async fn reject_callback(&mut self, r: &CallbackRoute, rejection: Rejection) -> Result<()> {
        sqlx::query("UPDATE app.identity_callbacks SET due_ms=$4+1000*(1 << least(failures,9)),failures=failures+1,rejection=$5
          WHERE wid=app.current_wid() AND kind=$1 AND digest=$2 AND version=$3 AND pending AND failures<10")
          .bind(&r.kind).bind(&r.digest).bind(r.version).bind(now()).bind(rejection.reason()).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
    pub async fn resume_callback(&mut self, kind: &str, digest: &str) -> Result<()> {
        let n=sqlx::query("UPDATE app.identity_callbacks SET due_ms=0,failures=0,rejection=NULL WHERE wid=app.current_wid() AND kind=$1
           AND digest=$2 AND pending AND failures>=10")
           .bind(kind).bind(digest).execute(self.connection()).await.map_err(db_error)?.rows_affected();
        if n != 1 {
            return Err(CoreError::Conflict);
        }
        self.notify_on_commit("identity.callbacks");
        Ok(())
    }
    pub async fn ack_callback(&mut self, r: &CallbackRoute) -> Result<()> {
        sqlx::query("UPDATE app.identity_callbacks SET pending=false WHERE wid=app.current_wid() AND kind=$1 AND digest=$2 AND version=$3")
         .bind(&r.kind).bind(&r.digest).bind(r.version).execute(self.connection()).await.map_err(db_error)?;
        Ok(())
    }
}

use super::*;
use core_domain::{
    access::Principal,
    domains::{
        connectors::RouteChange,
        models::{Account, ImageAuth, network::Network},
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
    /// Verifies that a task carrying a non-session `authorized_session_id`
    /// (`routine` or `external-bot`) genuinely originates from that source,
    /// walking `a2a_messages` and `agent_jobs` via `runtime::bridge::origin::lineage`.
    pub(crate) async fn verify_non_session_origin(
        &mut self,
        task_id: &str,
        session_id: &str,
    ) -> Result<bool> {
        if !matches!(session_id, "routine" | "external-bot") {
            return Ok(false);
        }
        let Some(conv_id): Option<String> = sqlx::query_scalar(
            "SELECT conversation_id FROM app.tasks WHERE wid = app.current_wid() AND id = $1",
        )
        .bind(task_id)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        else {
            return Ok(false);
        };
        let (trace, ids) =
            crate::domains::runtime::bridge::origin::lineage(self, Some(&conv_id), task_id, true)
                .await?;
        match session_id {
            "routine" => {
                if trace != crate::domains::runtime::bridge::origin::Origin::Local {
                    return Ok(false);
                }
                sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(
                        SELECT FROM app.tasks t
                        JOIN app.agent_task_links l
                          ON (l.wid, l.task_id, l.bot_id) = (t.wid, t.id, t.bot_id)
                        WHERE t.wid = app.current_wid()
                          AND t.id = ANY($1)
                          AND l.origin = 'routine'
                    )",
                )
                .bind(&ids)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)
            }
            "external-bot" => {
                if trace != crate::domains::runtime::bridge::origin::Origin::External {
                    return Ok(false);
                }
                sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(
                        SELECT FROM app.conversation_inputs
                        WHERE wid = app.current_wid()
                          AND task_id = ANY($1)
                          AND client_message_id LIKE 'ext-bot:%'
                    ) OR EXISTS(
                        SELECT FROM app.message
                        WHERE wid = app.current_wid()
                          AND task_id = ANY($1)
                          AND role = 'user'
                          AND sender_bot_id IS NOT NULL
                    )",
                )
                .bind(&ids)
                .fetch_one(self.connection())
                .await
                .map_err(db_error)
            }
            _ => Ok(false),
        }
    }

    /// Resolves the remote verification requirement for a workspace task, matching
    /// legacy `identity.ts:977-992`: bound WeCom tasks follow `wecom_authorization`;
    /// `native-v1` tasks bind to their exact session; `local`/`routine`/`external-bot`
    /// tasks must hold at least one live projected `native-v1` owner session (for G
    /// verification) or an explicit live managed Feishu channel authorization.
    pub async fn authorize_task_owner(
        &mut self,
        task_id: &str,
        session_id: &str,
        lock: bool,
    ) -> Result<ImageAuth> {
        if session_id.is_empty() {
            return Err(CoreError::Forbidden);
        }
        // Bound WeCom channel authorization takes precedence (legacy index.ts:375).
        if let Some(allowed) = self.wecom_authorization(task_id).await? {
            return if allowed {
                Ok(ImageAuth::Channel)
            } else {
                Err(CoreError::Forbidden)
            };
        }
        let mut session_sql = "SELECT protocol, version, revoked_at IS NULL AND expires_at > $2
            FROM app.user_sessions
            WHERE wid = app.current_wid() AND id = $1
              AND workspace_id = 'personal' AND user_id = 'local-owner'"
            .to_owned();
        if lock {
            session_sql.push_str(" FOR SHARE");
        }
        let projected: Option<(String, i64, bool)> = sqlx::query_as(&session_sql)
            .bind(session_id)
            .bind(now())
            .fetch_optional(self.connection())
            .await
            .map_err(db_error)?;
        match projected {
            Some((protocol, version, active)) => {
                if !active {
                    return Err(CoreError::Unauthorized);
                }
                match protocol.as_str() {
                    "native-v1" => {
                        return Ok(ImageAuth::Sessions(vec![(session_id.to_owned(), version)]));
                    }
                    "local" => {}
                    _ => return Err(CoreError::Forbidden),
                }
            }
            None => {
                if !self.verify_non_session_origin(task_id, session_id).await? {
                    return Err(CoreError::Forbidden);
                }
            }
        }
        // local / routine / external-bot tasks require a live owner native-v1 login
        // verified on G, or a live managed Feishu channel authorization.
        let mut native_sql = "SELECT s.id, s.version
            FROM app.user_sessions s
            JOIN app.memberships m USING (wid, workspace_id, user_id)
            JOIN app.users u ON (u.wid, u.id) = (m.wid, m.user_id)
            WHERE s.wid = app.current_wid()
              AND s.workspace_id = 'personal'
              AND s.user_id = 'local-owner'
              AND s.protocol = 'native-v1'
              AND s.revoked_at IS NULL
              AND s.expires_at > $1
              AND m.status = 'active'
              AND u.status = 'active'
            ORDER BY s.expires_at DESC, s.id
            LIMIT 16"
            .to_owned();
        if lock {
            native_sql.push_str(" FOR SHARE OF s, m, u");
        }
        let candidates: Vec<(String, i64)> = sqlx::query_as(&native_sql)
            .bind(now())
            .fetch_all(self.connection())
            .await
            .map_err(db_error)?;
        enum FeishuFallback {
            None,
            Personal,
            Shared {
                scope: serde_json::Value,
                private_chat: bool,
            },
        }
        let feishu = match self
            .feishu_authorize_tool(task_id, false, false, None)
            .await
        {
            Ok(Some(origin)) if !origin["binding"].is_null() => FeishuFallback::Shared {
                private_chat: origin["chat_type"] != "group",
                scope: origin["binding"].clone(),
            },
            Ok(Some(_)) => FeishuFallback::Personal,
            Ok(None) | Err(CoreError::Forbidden) => FeishuFallback::None,
            Err(e) => return Err(e),
        };
        match feishu {
            FeishuFallback::Shared {
                scope,
                private_chat,
            } => Ok(ImageAuth::SharedFeishu {
                sessions: candidates,
                scope,
                private_chat,
            }),
            FeishuFallback::Personal => Ok(if candidates.is_empty() {
                ImageAuth::Channel
            } else {
                ImageAuth::SessionsOrChannel(candidates)
            }),
            FeishuFallback::None => {
                if candidates.is_empty() {
                    Err(CoreError::Unauthorized)
                } else {
                    Ok(ImageAuth::Sessions(candidates))
                }
            }
        }
    }

    /// Authorizes an `image.generate` operation. Direct user callers use their
    /// request session; the D08 workspace job principal is bound strictly to the
    /// executing tool call's own authorized owner account and session (never
    /// loosening authorization to arbitrary principals).
    pub(super) async fn image_account(
        &mut self,
        operation: &str,
        bot: Option<&str>,
        network: &Network,
        lock: bool,
    ) -> Result<(Account, ImageAuth)> {
        let ctx = self.context();
        if matches!(ctx.principal(), Principal::User(id) if id == "local-owner") {
            return Ok((self.account(bot, network, lock).await?, ImageAuth::User));
        }
        if !matches!(ctx.principal(), Principal::Job(name) if name == "workspace") {
            return Err(CoreError::Forbidden);
        }
        let internal = ctx.capabilities().contains("internal-account");
        let mut sql = "SELECT c.task_id, t.authorized_session_id,
                EXISTS(SELECT FROM app.stock_finance_sessions z WHERE (z.wid, z.session_id) = (t.wid, t.authorized_session_id))
            FROM app.tool_calls c
            JOIN app.tasks t ON (t.wid, t.id) = (c.wid, c.task_id)
            JOIN app.bots b ON (b.wid, b.id) = (t.wid, t.bot_id)
            JOIN app.conversations v ON (v.wid, v.bot_id, v.id) = (t.wid, t.bot_id, t.conversation_id)
            JOIN app.memberships m ON (m.wid, m.workspace_id, m.user_id) = (t.wid, t.workspace_id, t.owner_user_id)
            JOIN app.users u ON (u.wid, u.id) = (m.wid, m.user_id)
            WHERE c.wid = app.current_wid()
              AND c.id = $1
              AND c.tool_name = 'image.generate'
              AND c.status = 'executing'
              AND t.status IN ('running', 'awaiting_approval', 'queued')
              AND t.ended_at IS NULL
              AND t.workspace_id = 'personal'
              AND t.owner_user_id = 'local-owner'
              AND b.status = 'active'
              AND b.workspace_id = 'personal'
              AND b.owner_user_id = 'local-owner'
              AND v.status <> 'deleted'
              AND ($2::text IS NULL OR b.id = $2)
              AND m.status = 'active'
              AND u.status = 'active'
              AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f WHERE (f.wid, f.task_id) = (t.wid, t.id))".to_owned();
        if lock {
            sql.push_str(" FOR SHARE OF t, b, m, u");
        }
        let Some((task_id, session_id, is_finance)): Option<(String, String, bool)> =
            sqlx::query_as(&sql)
                .bind(operation)
                .bind(bot)
                .fetch_optional(self.connection())
                .await
                .map_err(db_error)?
        else {
            return Err(CoreError::Forbidden);
        };
        if is_finance {
            return Err(CoreError::Forbidden);
        }
        let auth = self
            .authorize_task_owner(&task_id, &session_id, lock)
            .await?;
        Ok((
            Account {
                owner: true,
                network: if internal {
                    Network::Local
                } else {
                    network.clone()
                },
            },
            auth,
        ))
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

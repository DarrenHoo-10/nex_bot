use crate::{
    ReadTx,
    postgres::{PgTx, PgWrite, db_error},
};
use core_domain::{CoreError, Result, legacy_crypto::WorkspaceCipher};
use serde_json::{Value, json};
use uuid::Uuid;
macro_rules! run {($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query($sql).bind($tx.context().wid())$(.bind($v))*.execute($tx.connection()).await.map_err(db_error)?.rows_affected()}}
macro_rules! one {($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query_scalar::<_,Value>($sql).bind($tx.context().wid())$(.bind($v))*.fetch_optional($tx.connection()).await.map_err(db_error)?}}
macro_rules! all {($tx:expr,$sql:expr $(,$v:expr)* $(,)?)=>{sqlx::query_scalar::<_,Value>($sql).bind($tx.context().wid())$(.bind($v))*.fetch_all($tx.connection()).await.map_err(db_error)?}}

use crate::postgres::PgRead;
use core_domain::{
    domains::finance::*,
    legacy_digest::{canonical, hash},
};
mod assistant;
mod effects;
mod identity;
mod results;
pub use effects::{ChannelOutcome, PendingEffect};
pub use results::*;
mod history;
mod projection;
pub use history::*;

/// Inject into D04's device ports for the trusted phone pairing check.
pub struct FinanceSessions;
impl<M: Send> core_domain::domains::devices::FinanceSessions<PgTx<M>> for FinanceSessions {
    fn has_session<'a>(&'a self, tx: &'a mut PgTx<M>, id: &'a str) -> Reply<'a, bool> {
        Box::pin(async move { tx.is_finance_session(id).await })
    }
}

fn id() -> String {
    Uuid::new_v4().to_string()
}
fn table(feed: Feed) -> &'static str {
    match feed {
        Feed::Public => "app.stock_public_report_cursors",
        Feed::Private => "app.stock_report_cursors",
    }
}
// The local discovery check and the full provider must agree on which
// connectors count as active. Keep the instance filter on keyed lookups.
macro_rules! active_finance_bindings {
    () => {
        " FROM app.stock_finance_bindings b JOIN app.personal_connectors c
          ON c.wid=b.wid AND c.id=b.connector_id AND c.enabled=1 AND c.kind='stock-finance'
          AND c.owner_user_id='local-owner' AND c.workspace_id='personal' WHERE b.wid=$1"
    };
}
const BINDING: &str = concat!(
    "SELECT (to_jsonb(b)-'wid')||jsonb_build_object('version',c.version)",
    active_finance_bindings!(),
    " AND b.instance_id=$2"
);
impl<M: Send> PgTx<M> {
    /// D04 can use this on its own transaction. Old delegations remain restricted after rotation.
    pub async fn is_finance_session(&mut self, session: &str) -> Result<bool> {
        Ok(one!(self,"SELECT to_jsonb(session_id) FROM app.stock_finance_sessions WHERE wid=$1 AND session_id=$2",session).is_some())
    }
    /// A missing provider is distinguishable from a missing binding.
    /// Never infer "unbound" from missing configuration or an unavailable peer.
    pub async fn has_finance_binding(&mut self) -> Result<bool> {
        let w = self.context().wid();
        sqlx::query_scalar(concat!(
            "SELECT EXISTS(SELECT 1",
            active_finance_bindings!(),
            ")"
        ))
        .bind(w)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
    pub async fn finance_binding(&mut self, instance: &str) -> Result<Option<Value>> {
        Ok(one!(self, BINDING, instance))
    }
    pub async fn finance_session(&mut self, session: &str) -> Result<Value> {
        one!(self,"SELECT to_jsonb(b)-'wid'||jsonb_build_object('lease',f.lease) FROM app.stock_finance_sessions f JOIN app.stock_finance_bindings b ON b.wid=f.wid AND b.instance_id=f.instance_id AND b.grant_id=f.grant_id WHERE f.wid=$1 AND f.session_id=$2",session).ok_or(error(401,"历史委托已撤销"))
    }
    /// Returns true if `task` or any ancestor along its `a2a_messages` / `agent_jobs`
    /// lineage belongs to a public topic (`app.chat_external`), dangling topic child,
    /// native group, or group channel. Temporary bridge until `Caller` exposes `public`
    /// directly, preventing `Source::Finance` from masking public-topic audience.
    pub async fn finance_lineage_public(&mut self, task: &str) -> Result<bool> {
        let w = self.context().wid();
        sqlx::query_scalar(
            "WITH RECURSIVE chain(id) AS (
                SELECT $2::text
                UNION
                SELECT p.id FROM chain q
                JOIN app.tasks t ON (t.wid, t.id) = ($1, q.id)
                LEFT JOIN app.a2a_messages a ON (a.wid, a.child_task_id) = (t.wid, t.id)
                LEFT JOIN app.agent_jobs j ON (j.wid, j.conversation_id) = (t.wid, t.conversation_id)
                CROSS JOIN LATERAL unnest(ARRAY[a.parent_task_id, a.root_task_id, j.origin_task_id]) p(id)
                WHERE p.id IS NOT NULL
             )
             SELECT EXISTS(
                SELECT FROM chain q
                LEFT JOIN app.tasks t ON (t.wid, t.id) = ($1, q.id)
                LEFT JOIN app.agent_topic_children ch
                  ON (ch.wid, ch.conversation_id) = (t.wid, t.conversation_id)
                LEFT JOIN app.agent_topics p
                  ON (p.wid, p.conversation_id) = (t.wid, coalesce(ch.root_conversation_id, t.conversation_id))
                WHERE t.id IS NULL
                   OR (ch.conversation_id IS NOT NULL AND p.conversation_id IS NULL)
                   OR EXISTS(SELECT FROM app.chat_external h
                             WHERE h.conversation_id IN (t.conversation_id, ch.root_conversation_id))
                   OR EXISTS(SELECT FROM app.group_task_origins g
                             WHERE (g.wid, g.task_id) = (t.wid, t.id) AND g.execution = 1)
                   OR EXISTS(SELECT FROM app.group_conversations g
                             WHERE (g.wid, g.conversation_id) = (t.wid, t.conversation_id))
                   OR EXISTS(SELECT FROM app.personal_wecom_task_origins w
                             WHERE (w.wid, w.task_id) = (t.wid, t.id) AND w.chat_type = 'group')
                   OR EXISTS(SELECT FROM app.personal_feishu_messages m
                             WHERE (m.wid, m.task_id) = (t.wid, t.id) AND m.chat_type <> 'p2p')
             )",
        )
        .bind(w)
        .bind(task)
        .fetch_one(self.connection())
        .await
        .map_err(db_error)
    }
    /// Verifies that `task` is live under an active owner membership/user and
    /// resolves the session id for `identity.active` / `recheck`. Matches legacy
    /// `stock-finance.ts:261-271`: finance sessions require an unrevoked
    /// `app.user_sessions` row matching the active `(instance_id, grant_id)`
    /// binding; browser/local sessions require an active `app.user_sessions` row;
    /// verified non-session origins (`routine`, `external-bot`) return `Ok(None)`.
    pub async fn finance_task_session(
        &mut self,
        task: &str,
        instance: &str,
        grant_id: &str,
    ) -> Result<Option<String>> {
        let Some((session_id, is_finance)): Option<(String, bool)> = sqlx::query_as(
            "SELECT t.authorized_session_id,
                    EXISTS(SELECT FROM app.stock_finance_sessions f
                           WHERE (f.wid, f.session_id) = (t.wid, t.authorized_session_id))
             FROM app.tasks t
             JOIN app.bots b ON (b.wid, b.id) = (t.wid, t.bot_id)
             JOIN app.memberships m
               ON (m.wid, m.workspace_id, m.user_id) = (t.wid, t.workspace_id, t.owner_user_id)
             JOIN app.users u ON (u.wid, u.id) = (m.wid, m.user_id)
             WHERE t.wid = $1
               AND t.id = $2
               AND t.ended_at IS NULL
               AND t.workspace_id = 'personal'
               AND t.owner_user_id = 'local-owner'
               AND b.status = 'active'
               AND m.status = 'active'
               AND u.status = 'active'
               AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks f
                              WHERE (f.wid, f.task_id) = (t.wid, t.id))",
        )
        .bind(self.context().wid())
        .bind(task)
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        else {
            return Err(error(403, "金融任务已失效"));
        };
        if session_id.is_empty() {
            return Err(error(403, "金融任务已失效"));
        }
        if is_finance {
            let valid = one!(
                self,
                "SELECT to_jsonb(true)
                 FROM app.stock_finance_bindings b
                 JOIN app.stock_finance_sessions f
                   ON (f.wid, f.instance_id, f.grant_id) = (b.wid, b.instance_id, b.grant_id)
                 JOIN app.user_sessions s ON (s.wid, s.id) = (f.wid, f.session_id)
                 JOIN app.memberships m
                   ON (m.wid, m.workspace_id, m.user_id) = (s.wid, s.workspace_id, s.user_id)
                 JOIN app.users u ON (u.wid, u.id) = (m.wid, m.user_id)
                 WHERE b.wid = $1
                   AND b.instance_id = $2
                   AND b.grant_id = $3
                   AND s.id = $4
                   AND s.workspace_id = 'personal'
                   AND s.user_id = 'local-owner'
                   AND s.revoked_at IS NULL
                   AND m.status = 'active'
                   AND u.status = 'active'",
                instance,
                grant_id,
                &session_id
            );
            if valid.is_none() {
                return Err(error(401, "历史委托已撤销"));
            }
            return Ok(Some(session_id));
        }
        let projected: Option<(String, bool)> = sqlx::query_as(
            "SELECT s.protocol, s.revoked_at IS NULL AND s.expires_at > $3
             FROM app.user_sessions s
             WHERE s.wid = $1
               AND s.id = $2
               AND s.workspace_id = 'personal'
               AND s.user_id = 'local-owner'",
        )
        .bind(self.context().wid())
        .bind(&session_id)
        .bind(now())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?;
        match projected {
            Some((protocol, active)) => {
                if !active || !matches!(protocol.as_str(), "native-v1" | "local") {
                    return Err(error(401, "登录已失效，请重新登录"));
                }
                Ok(Some(session_id))
            }
            None => {
                let verified_non_session = match session_id.as_str() {
                    "routine" => sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(SELECT FROM app.agent_task_links
                                       WHERE wid = $1 AND task_id = $2 AND origin = 'routine')",
                    )
                    .bind(self.context().wid())
                    .bind(task)
                    .fetch_one(self.connection())
                    .await
                    .map_err(db_error)?,
                    "external-bot" => sqlx::query_scalar::<_, bool>(
                        "SELECT EXISTS(SELECT FROM app.conversation_inputs
                                       WHERE wid = $1 AND task_id = $2 AND client_message_id LIKE 'ext-bot:%')
                         OR EXISTS(SELECT FROM app.message
                                   WHERE wid = $1 AND task_id = $2 AND role = 'user' AND sender_bot_id IS NOT NULL)",
                    )
                    .bind(self.context().wid())
                    .bind(task)
                    .fetch_one(self.connection())
                    .await
                    .map_err(db_error)?,
                    _ => false,
                };
                if !verified_non_session {
                    return Err(error(401, "登录已失效，请重新登录"));
                }
                Ok(None)
            }
        }
    }
    pub async fn finance_sessions(&mut self, instance: &str, after: &str) -> Result<Vec<Value>> {
        Ok(all!(
            self,
            "SELECT to_jsonb(f.session_id) FROM app.stock_finance_sessions f JOIN app.stock_finance_bindings b USING(wid,instance_id,grant_id) WHERE f.wid=$1 AND f.instance_id=$2 AND f.history_active AND f.session_id>$3 ORDER BY f.session_id LIMIT 32",
            instance,
            after
        ))
    }
    pub async fn finance_cursor(&mut self, instance: &str, feed: Feed) -> Result<Option<i64>> {
        Ok(one!(
            self,
            &format!(
                "SELECT to_jsonb(cursor) FROM {} WHERE wid=$1 AND instance_id=$2",
                table(feed)
            ),
            instance
        )
        .and_then(|v| v.as_i64()))
    }
    /// G only. A signed return call contains an exact session and version,
    /// never the bearer. Never accept the local desktop bootstrap here.
    pub async fn finance_digest(
        &mut self,
        session: &core_domain::access::Session,
    ) -> Result<String> {
        let version = i64::try_from(session.version).map_err(|_| CoreError::Unauthorized)?;
        sqlx::query_scalar(
            "SELECT token_hash FROM control.user_sessions
               WHERE wid=$1 AND id=$2 AND version=$3 AND protocol='local' AND id<>'desktop-owner'
                 AND revoked_at IS NULL AND expires_at>$4",
        )
        .bind(self.context().wid())
        .bind(&session.id)
        .bind(version)
        .bind(now())
        .fetch_optional(self.connection())
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Unauthorized)
    }

    /// G handles protocol=local separately from D02 native sessions. W never receives the bearer.
    pub async fn finance_local(&mut self, digest: &str) -> Result<Value> {
        one!(self,"SELECT jsonb_build_object('id',s.id,'version',s.version,'issuer',e.issuer,'subject',e.subject) FROM control.user_sessions s JOIN control.memberships m USING(wid,workspace_id,user_id)
        JOIN control.users u ON u.wid=s.wid AND u.id=s.user_id JOIN control.workspaces w ON w.wid=s.wid AND w.id=s.workspace_id AND w.owner_user_id=u.id
        JOIN control.identity_provider p ON p.wid=s.wid AND p.id=1 AND p.connected JOIN control.external_identities e ON e.wid=s.wid AND e.id=p.external_identity_id AND e.user_id=u.id AND e.issuer=p.base_url
        WHERE s.wid=$1 AND s.token_hash=$2 AND s.protocol='local' AND s.id<>'desktop-owner' AND s.revoked_at IS NULL AND s.expires_at>$3 AND s.workspace_id='personal' AND s.user_id='local-owner'
        AND m.status='active' AND u.status='active' AND w.status='active' AND e.status='active'
        AND NOT EXISTS(SELECT FROM control.deleted_subjects d WHERE d.wid=s.wid AND d.issuer=e.issuer AND d.subject=e.subject)
        AND NOT EXISTS(SELECT FROM control.identity i WHERE i.wid=s.wid AND i.issuer=e.issuer AND i.subject=e.subject AND i.revoked_at IS NOT NULL)
        AND NOT EXISTS(SELECT FROM control.revocation r WHERE r.wid=s.wid AND r.kind='session' AND r.digest=decode(s.token_hash,'hex'))",digest,now()).ok_or(CoreError::Unauthorized)
    }
}
pub struct Accepted<'a> {
    pub grant: &'a Value,
    pub session: &'a str,
    pub origin: &'a str,
    pub tools: &'a Value,
    pub starts: Vec<(Feed, i64)>,
}
impl PgWrite {
    pub async fn finance_retire_history_session(&mut self, id: &str) -> Result<()> {
        run!(
            self,
            "UPDATE app.stock_finance_sessions SET history_active=false
            WHERE wid=$1 AND session_id=$2 AND history_active",
            id
        );
        Ok(())
    }
    pub async fn finance_begin(&mut self, digest: &str, session: &str) -> Result<()> {
        if run!(
            self,
            "INSERT INTO control.finance_exchange AS x(wid,digest,session_id,state,created_at,claim_epoch) VALUES($1,$2,$3,'sending',$4,$5)
             ON CONFLICT(wid,digest) DO UPDATE SET session_id=excluded.session_id,state='sending',created_at=excluded.created_at
             ,claim_epoch=excluded.claim_epoch WHERE x.state='unsent'",
            digest,
            session,
            now(),self.fence().epoch() as i64
        ) != 1
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    pub async fn finance_end(&mut self, session: &str, state: &str) -> Result<()> {
        if run!(
            self,
            "UPDATE control.finance_exchange SET state=$3 WHERE wid=$1 AND session_id=$2 AND state='sending' AND claim_epoch=$4",
            session,
            state,
            self.fence().epoch() as i64
        ) != 1
            && one!(
                self,
                "SELECT to_jsonb(session_id) FROM control.finance_exchange
                   WHERE wid=$1 AND session_id=$2 AND state=$3 AND claim_epoch=$4",
                session,
                state,
                self.fence().epoch() as i64
            )
            .is_none()
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    // Keep the row locks and physical tuple ids within one statement. Neither
    // sweep needs to join its batch against all past receipts.
    pub async fn finance_recover(&mut self, edge: bool) -> Result<bool> {
        let n = if edge {
            run!(
                self,
                "UPDATE control.finance_exchange SET state='unknown' WHERE wid=$1 AND ctid = ANY(ARRAY(SELECT ctid FROM control.finance_exchange WHERE wid=$1 AND state='sending' AND (created_at<$2 OR claim_epoch IS DISTINCT FROM $3) ORDER BY created_at LIMIT 128 FOR UPDATE SKIP LOCKED))",
                now() - 120000,
                self.fence().epoch() as i64
            )
        } else {
            run!(
                self,
                "UPDATE app.finance_receipts SET state='unknown' WHERE wid=$1 AND ctid = ANY(ARRAY(SELECT ctid FROM app.finance_receipts WHERE wid=$1 AND state='sending' AND (created_at<$2 OR claim_epoch<>$3) ORDER BY created_at LIMIT 128 FOR UPDATE SKIP LOCKED))",
                now() - 120000,
                self.fence().epoch() as i64
            )
        };
        Ok(n == 128 || (!edge && self.finance_clear_renewals().await?))
    }
    pub async fn finance_issue(
        &mut self,
        session: &str,
        digest: &str,
        grant: &Value,
        primary: Uuid,
    ) -> Result<()> {
        self.lock_owner().await?;
        let issuer = s(&grant["issuer"]);
        let subject = s(&grant["subject"]);
        if self.session_owner(issuer, subject, primary).await? != primary {
            return Err(CoreError::Forbidden);
        }
        // A successful exchange and its local session commit atomically.
        // Only the same still-authorized bearer can confirm a lost response.
        let existing = one!(
            self,
            "SELECT to_jsonb(state) FROM control.finance_exchange
            WHERE wid=$1 AND session_id=$2 AND claim_epoch=$3 FOR UPDATE",
            session,
            self.fence().epoch() as i64
        )
        .ok_or(CoreError::Conflict)?;
        if existing == "sent" {
            let local = self.finance_local(digest).await?;
            return if local["id"] == session
                && local["issuer"] == issuer
                && local["subject"] == subject
            {
                Ok(())
            } else {
                Err(CoreError::Conflict)
            };
        }
        if existing != "sending" {
            return Err(CoreError::Conflict);
        }
        let at = now();
        if run!(self,"INSERT INTO control.user_sessions(wid,id,workspace_id,user_id,token_hash,protocol,revocation_mode,created_at,expires_at)
        SELECT $1,$2,'personal','local-owner',$3,'local','local',$4,$5 FROM control.memberships m JOIN control.workspaces w ON w.wid=m.wid AND w.id=m.workspace_id AND w.owner_user_id=m.user_id JOIN control.users u ON u.wid=m.wid AND u.id=m.user_id JOIN control.identity_provider p ON p.wid=m.wid AND p.id=1 JOIN control.external_identities e ON e.wid=p.wid AND e.id=p.external_identity_id AND e.user_id=m.user_id WHERE m.wid=$1 AND m.workspace_id='personal' AND m.user_id='local-owner' AND m.status='active' AND w.status='active' AND u.status='active' AND e.status='active' AND e.issuer=$6 AND e.subject=$7 AND $5::bigint>$4",session,digest,at,number(&grant["expiresAt"]),issuer,subject)!=1{return Err(error(403,"Stock 用户与此工作区不匹配"))}
        self.finance_end(session, "sent").await
    }
    pub async fn finance_accept(
        &mut self,
        input: Accepted<'_>,
        key: &WorkspaceCipher,
    ) -> Result<()> {
        self.lock_workflow().await?;
        let grant = input.grant;
        let instance = field(&grant["instanceId"], 250)?;
        let old=one!(self,"SELECT to_jsonb(b)-'wid' FROM app.stock_finance_bindings b WHERE wid=$1 AND instance_id=$2 FOR UPDATE",instance).unwrap_or_default();
        if !old.is_null()
            && (old["issuer"] != grant["issuer"] || old["subject"] != grant["subject"])
        {
            return Err(error(403, "金融实例绑定了其他用户"));
        }
        if self.is_finance_session(input.session).await? {
            let stored = self.finance_session(input.session).await?;
            if stored["instance_id"] != instance || stored["grant_id"] != grant["delegationId"] {
                return Err(CoreError::InputMismatch);
            }
            return Ok(());
        }
        let cid = old["connector_id"].as_str().map_or_else(id, String::from);
        let connector = one!(
            self,
            "SELECT to_jsonb(enabled=1) FROM app.personal_connectors WHERE wid=$1 AND id=$2 AND kind='stock-finance' AND workspace_id='personal' AND owner_user_id='local-owner' FOR UPDATE",
            &cid
        );
        if connector.is_none() && old["grant_id"] != grant["delegationId"] {
            run!(
                self,
                "INSERT INTO app.personal_connectors(wid,id,workspace_id,owner_user_id,name,url,transport,kind,enabled,created_at) VALUES($1,$2,'personal','local-owner','nex_stock 金融服务',$3,'http','stock-finance',1,$4)",
                &cid,
                input.origin,
                now()
            );
        } else if connector != Some(Value::Bool(true)) {
            return Err(error(403, "请先连接并启用 nex_stock 连接器"));
        }
        let lease = key.encrypt(field(&grant["delegationToken"], 1024)?)?;
        let renewal = key.encrypt(field(&grant["refreshToken"], 1024)?)?;
        let expires = number(&grant["expiresAt"])
            .filter(|t| *t > now())
            .ok_or(error(401, "金融委托已过期"))?;
        run!(
            self,
            "INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id,renewal) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT(wid,instance_id) DO UPDATE SET grant_id=excluded.grant_id,lease=excluded.lease,expires_at=excluded.expires_at,renewal=excluded.renewal",
            instance,
            field(&grant["issuer"], 2048)?,
            field(&grant["subject"], 250)?,
            field(&grant["delegationId"], 250)?,
            &lease,
            expires,
            &cid,
            renewal
        );
        run!(
            self,
            "UPDATE app.personal_connectors SET tools_json=$3,checked_at=$4,version=version+1 WHERE wid=$1 AND id=$2 AND tools_json IS DISTINCT FROM $3",
            &cid,
            input.tools.to_string(),
            now()
        );
        for (feed, value) in input.starts {
            run!(
                self,
                &format!(
                    "INSERT INTO {}(wid,instance_id,cursor) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
                    table(feed)
                ),
                instance,
                value
            );
        }
        run!(
            self,
            "INSERT INTO app.stock_finance_sessions(wid,session_id,instance_id,grant_id,lease) VALUES($1,$2,$3,$4,$5)",
            input.session,
            instance,
            s(&grant["delegationId"]),
            lease
        );
        self.notify_on_commit("finance.history");
        Ok(())
    }
    pub async fn finance_current(&mut self, b: &Value) -> Result<()> {
        self.lock_workflow().await?;
        one!(self,&format!("{BINDING} AND b.grant_id=$3 AND b.lease=$4 AND b.issuer=$5 AND b.subject=$6 AND c.version=$7 FOR UPDATE OF b FOR SHARE OF c"),s(&b["instance_id"]),s(&b["grant_id"]),s(&b["lease"]),s(&b["issuer"]),s(&b["subject"]),number(&b["version"])).ok_or(error(409,"金融授权已变化，请刷新"))?;
        Ok(())
    }
    pub async fn finance_reserve(&mut self, key: &str) -> Result<Uuid> {
        self.lock_workflow().await?;
        let attempt = Uuid::new_v4();
        let epoch = self.fence().epoch() as i64;
        if run!(
            self,
            "INSERT INTO app.finance_receipts(wid,operation,attempt,claim_epoch,state,created_at) VALUES($1,$2,$3,$4,'sending',$5) ON CONFLICT DO NOTHING",
            key,
            attempt,
            epoch,
            now()
        ) != 1
        {
            let state = one!(
                self,
                "SELECT to_jsonb(state) FROM app.finance_receipts WHERE wid=$1 AND operation=$2",
                key
            );
            return Err(
                if matches!(
                    state.as_ref().and_then(Value::as_str),
                    Some("sending" | "unknown")
                ) {
                    CoreError::UnknownEffect
                } else {
                    CoreError::Conflict
                },
            );
        }
        Ok(attempt)
    }
    pub async fn finance_complete(&mut self, attempt: Uuid, state: &str) -> Result<()> {
        self.lock_workflow().await?;
        let epoch = self.fence().epoch() as i64;
        if run!(
            self,
            "UPDATE app.finance_receipts SET state=$3 WHERE wid=$1 AND attempt=$2 AND (state='sending' OR (state='unknown' AND $3='sent' AND (resume_reason IS NULL OR resume_reason='sent'))) AND claim_epoch=$4",
            attempt,
            state,
            epoch
        ) != 1
            && one!(
                self,
                "SELECT to_jsonb(attempt) FROM app.finance_receipts
            WHERE wid=$1 AND attempt=$2 AND state=$3 AND claim_epoch=$4",
                attempt,
                state,
                epoch
            )
            .is_none()
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    pub async fn finance_renew(&mut self, b: &Value, lease: &str, expires: i64) -> Result<()> {
        self.lock_workflow().await?;
        self.finance_current(b).await?;
        if run!(
            self,
            "UPDATE app.stock_finance_bindings SET lease=$5,expires_at=$6 WHERE wid=$1 AND instance_id=$2 AND grant_id=$3 AND lease=$4",
            s(&b["instance_id"]),
            s(&b["grant_id"]),
            s(&b["lease"]),
            lease,
            expires
        ) != 1
        {
            return Err(error(409, "金融授权已变化，请刷新"));
        }
        Ok(())
    }
    pub async fn finance_reports(
        &mut self,
        b: &Value,
        feed: Feed,
        after: i64,
        data: &Value,
        port: &dyn Reports<PgWrite>,
    ) -> Result<()> {
        self.lock_workflow().await?;
        self.finance_current(b).await?;
        let instance = s(&b["instance_id"]);
        let (next, reports) = feed.page(data, instance, after)?;
        let sql = table(feed);
        let current = one!(
            self,
            &format!(
                "SELECT to_jsonb(cursor) FROM {sql} WHERE wid=$1 AND instance_id=$2 FOR UPDATE"
            ),
            instance
        )
        .and_then(|v| v.as_i64())
        .ok_or(CoreError::NotFound)?;
        if current >= next {
            return Ok(());
        }
        if current != after {
            return Err(CoreError::Conflict);
        }
        for report in reports {
            let key = format!(
                "stock-report:{}",
                hash(&canonical(&json!([
                    instance,
                    feed.name(),
                    report["reportId"],
                    report["version"]
                ])))
            );
            let attempt = Uuid::new_v4();
            let epoch = self.fence().epoch() as i64;
            if run!(
                self,
                "INSERT INTO app.finance_receipts(wid,operation,attempt,claim_epoch,state,created_at) VALUES($1,$2,$3,$4,'sent',$5) ON CONFLICT DO NOTHING",
                &key,
                attempt,
                epoch,
                now()
            ) == 1
            {
                port.stage(self, &key, &report).await?;
            }
        }
        run!(
            self,
            &format!("UPDATE {sql} SET cursor=$3 WHERE wid=$1 AND instance_id=$2"),
            instance,
            next
        );
        Ok(())
    }
}

impl PgWrite {
    pub async fn finance_catalog(&mut self, b: &Value, tools: &Value) -> Result<()> {
        self.lock_workflow().await?;
        one!(self,&format!("{BINDING} AND b.grant_id=$3 AND b.lease=$4 AND b.issuer=$5 AND b.subject=$6 AND c.version=$7 FOR UPDATE OF b,c"),
             s(&b["instance_id"]),s(&b["grant_id"]),s(&b["lease"]),s(&b["issuer"]),s(&b["subject"]),number(&b["version"]))
             .ok_or(error(409,"金融连接器已变化"))?;
        if run!(
            self,
            "UPDATE app.personal_connectors SET tools_json=$4,checked_at=$5,error=NULL,version=version+CASE WHEN tools_json IS DISTINCT FROM $4 THEN 1 ELSE 0 END WHERE wid=$1 AND id=$2 AND version=$3 AND enabled=1 AND kind='stock-finance'",
            s(&b["connector_id"]),
            number(&b["version"]),
            tools.to_string(),
            now()
        ) != 1
        {
            return Err(error(409, "金融连接器已变化"));
        }
        Ok(())
    }
}

#[cfg(feature = "test-support")]
pub mod fixture;
#[cfg(all(test, feature = "test-support"))]
mod tests;

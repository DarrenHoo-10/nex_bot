//! Read-only identity and data checks for the active service generation.
//! Site roles may not read control.authority or acquire a second lease.
use super::*;
use crate::ReadTx;
use core_domain::site::config::ISSUER;
#[cfg(unix)]
use core_domain::site::{Role, config::Postgres as SitePostgres};
use std::collections::BTreeMap;

impl PgStore {
    pub async fn pin_site_owner(
        mut self,
        base: &std::path::Path,
        config: &core_domain::site::config::Edge,
    ) -> Result<Self> {
        use core_domain::site::{DRILL, LOCAL};
        use std::path::Path;
        if !self.edge
            || self.has_owner_pin()
            || config.wid != self.permit.wid
            || config.cut_id != self.permit.cut_id
            || config.cut_epoch != self.permit.cut_epoch
        {
            return Err(CoreError::Forbidden);
        }
        // Only the isolated drill uses persisted random IDs instead of first-cut IDs.
        if base == Path::new(DRILL) {
            return Ok(self);
        }
        if base != Path::new(LOCAL) {
            return Err(CoreError::Forbidden);
        }
        let owner = self.bound_owner(config.primary_wid).await?;
        if config.frozen.values().any(|key| owner.matches_key(key)) {
            return Err(CoreError::Forbidden);
        }
        self.site_owner = Some(owner);
        Ok(self)
    }

    pub async fn pin_canary(mut self, primary: Uuid, expected: &str) -> Result<Self> {
        if !self.edge || self.has_owner_pin() {
            return Err(CoreError::Forbidden);
        }
        let owner = self.bound_owner(primary).await?;
        if !owner.matches_key(expected) {
            return Err(CoreError::Forbidden);
        }
        self.site_owner = Some(owner);
        Ok(self)
    }

    /// Pin a formal forward-migrated edge (`G`) store to a single real imported
    /// `(issuer, subject)` -> `workspace_key` and claim its exact active
    /// `RUST_ACTIVE` lease for `(edge_wid, cut_id, cut_epoch)`.
    /// Mutually exclusive with `pin_site_owner`, `pin_canary`, and `pin_signup`.
    /// Refuses unsealed/non-active cuts, shadow DBs, signup slots, wrong account,
    /// or any legacy `N` fallback identity/route.
    pub async fn pin_forward(
        mut self,
        primary: Uuid,
        expected_key: &str,
        core_id: &str,
    ) -> Result<Self> {
        use core_domain::site::account::{ForwardOwner, valid_workspace_key};
        let edge = self.permit.wid;
        let cut_id = self.permit.cut_id;
        let cut_epoch = self.permit.cut_epoch;
        if !self.edge
            || self.has_owner_pin()
            || edge.is_nil()
            || primary.is_nil()
            || cut_id.is_nil()
            || cut_epoch == 0
            || edge == primary
            || edge == cut_id
            || primary == cut_id
            || !valid_workspace_key(expected_key)
            || core_id.trim().is_empty()
            || core_id != core_id.trim()
            || core_id == "personal"
            || core_id.chars().any(char::is_control)
        {
            return Err(CoreError::Forbidden);
        }
        // Atomically claims and proves `control.authority` is `RUST_ACTIVE` for
        // this exact `(edge_wid, cut_id, cut_epoch)` with an exclusive live lease.
        // 0992 blocks `RUST_ACTIVE` when any batch is loading or from another cut;
        // 1001 blocks `RUST_ACTIVE` on any shadow workspace with `forward_pin`.
        self.activate().await?;

        let expected_db = format!("nexbot_{}", cut_id.simple());
        let mut tx = self.scoped(true).await?;
        sqlx::query("SELECT control.check_read($1,$2,$3)")
            .bind(cut_id)
            .bind(number(cut_epoch)?)
            .bind(self.boot)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        let env_ok: bool = sqlx::query_scalar(
            "SELECT current_database()=$1
              AND current_user=session_user
              AND NOT pg_is_in_recovery()
              AND control.allowed($2,ARRAY['edge'::text])
              AND NOT control.import_open($2)
              AND NOT (CASE WHEN to_regclass('control.signup_slot') IS NOT NULL
                       THEN has_table_privilege(current_user,to_regclass('control.signup_slot'),'SELECT')
                       ELSE false END)
              AND NOT (CASE WHEN to_regclass('control.forward_stream') IS NOT NULL
                       THEN has_table_privilege(current_user,to_regclass('control.forward_stream'),'SELECT')
                       ELSE false END)",
        )
        .bind(&expected_db)
        .bind(edge)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;
        if !env_ok {
            return Err(CoreError::Forbidden);
        }

        let subject: String = sqlx::query_scalar(
            "SELECT e.subject FROM control.identity_provider p
             JOIN control.external_identities e ON e.wid=p.wid AND e.id=p.external_identity_id
             JOIN control.users u ON u.wid=e.wid AND u.id=e.user_id
             JOIN control.workspaces w ON w.wid=u.wid AND w.id='personal' AND w.owner_user_id=u.id
             JOIN control.memberships m ON m.wid=w.wid AND m.workspace_id=w.id AND m.user_id=u.id
             WHERE p.wid=$1 AND p.id=1 AND p.connected AND p.base_url=$2
               AND w.core_id=$3 AND w.status='active'
               AND e.issuer=$2 AND e.user_id='local-owner'
               AND e.status='active' AND e.revoked_at IS NULL
               AND u.status='active' AND m.status='active'
               AND (SELECT count(*) FROM control.users WHERE wid=$1)=1
               AND (SELECT count(*) FROM control.workspaces WHERE wid=$1)=1
               AND (SELECT count(*) FROM control.external_identities WHERE wid=$1 AND status='active')=1
               AND NOT EXISTS(SELECT FROM control.deleted_subjects WHERE wid=$1)
               AND EXISTS(SELECT FROM control.identity i WHERE i.wid=$1 AND i.target_wid=$4 AND (i.issuer,i.subject)=(e.issuer,e.subject) AND i.revoked_at IS NULL)
               AND NOT EXISTS(SELECT FROM control.identity i WHERE i.wid=$1
                   AND (i.target_wid<>$4 OR (i.issuer,i.subject)<>(e.issuer,e.subject) OR i.revoked_at IS NOT NULL))
               AND NOT EXISTS(SELECT FROM control.route r WHERE r.wid=$1
                   AND r.target='N' AND r.revoked_at IS NULL)",
        )
        .bind(edge)
        .bind(ISSUER)
        .bind(core_id)
        .bind(primary)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?
        .ok_or(CoreError::Forbidden)?;

        let owner = ForwardOwner::bind(
            edge,
            primary,
            cut_id,
            cut_epoch,
            ISSUER,
            &subject,
            expected_key,
        )?;
        tx.rollback().await.map_err(db_error)?;
        self.set_forward_owner(owner);
        Ok(self)
    }

    /// Verify and activate a formal forward-migrated workspace (`W`) store on
    /// its exact `RUST_ACTIVE` lease for `(app_wid, cut_id, cut_epoch)`.
    /// Refuses unsealed/non-active cuts, shadow DBs, missing imported owner
    /// projection, or enabled shared Feishu / Stock bindings.
    pub async fn pin_forward_workspace(
        self,
        expected_key: &str,
        workspace_core_id: &str,
    ) -> Result<Self> {
        use core_domain::site::account::valid_workspace_key;
        let wid = self.permit.wid;
        let cut_id = self.permit.cut_id;
        let cut_epoch = self.permit.cut_epoch;
        if self.edge
            || self.has_owner_pin()
            || wid.is_nil()
            || cut_id.is_nil()
            || cut_epoch == 0
            || wid == cut_id
            || !valid_workspace_key(expected_key)
            || workspace_core_id.trim().is_empty()
            || workspace_core_id != workspace_core_id.trim()
            || workspace_core_id == "personal"
            || workspace_core_id.chars().any(char::is_control)
        {
            return Err(CoreError::Forbidden);
        }
        // Claims and proves exact active `RUST_ACTIVE` lease for `(app_wid, cut_id, cut_epoch)`
        // and runs `bind_writer` + outbox recovery + `app.sync_head` boot registration.
        self.activate().await?;

        let expected_db = format!("nexbot_{}", cut_id.simple());
        let mut tx = self.scoped(true).await?;
        sqlx::query("SELECT control.check_read($1,$2,$3)")
            .bind(cut_id)
            .bind(number(cut_epoch)?)
            .bind(self.boot)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        let ok: bool = sqlx::query_scalar(
            "SELECT current_database()=$1
              AND current_user=session_user
              AND NOT pg_is_in_recovery()
              AND control.allowed($2,ARRAY['runtime'::text])
              AND NOT control.import_open($2)
              AND NOT (CASE WHEN to_regclass('control.forward_stream') IS NOT NULL
                       THEN has_table_privilege(current_user,to_regclass('control.forward_stream'),'SELECT')
                       ELSE false END)
              AND EXISTS(SELECT FROM app.sync_head WHERE wid=$2)
              AND (SELECT count(*) FROM app.users WHERE wid=$2)=1
              AND EXISTS(SELECT FROM app.users WHERE wid=$2 AND id='local-owner' AND status='active')
              AND EXISTS(SELECT FROM app.memberships WHERE wid=$2 AND workspace_id='personal' AND user_id='local-owner' AND status='active')
              AND NOT EXISTS(SELECT FROM app.feishu_shared_apps WHERE wid=$2)
              AND NOT EXISTS(SELECT FROM app.stock_finance_bindings WHERE wid=$2)",
        )
        .bind(&expected_db)
        .bind(wid)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;
        if !ok {
            return Err(CoreError::Forbidden);
        }
        tx.rollback().await.map_err(db_error)?;
        Ok(self)
    }

    /// Verify and activate a shared-database workspace (`W`) store on its exact
    /// `RUST_ACTIVE` lease for `(app_wid, cut_id, cut_epoch)`.
    /// Keeps every security check from `pin_forward_workspace` plus explicit
    /// non-superuser / non-bypassrls validation, omitting only the per-cut
    /// database name requirement because one shared database hosts multiple `cut_id`s.
    pub async fn pin_shared_workspace(
        self,
        expected_key: &str,
        workspace_core_id: &str,
    ) -> Result<Self> {
        use core_domain::site::account::valid_workspace_key;
        let wid = self.permit.wid;
        let cut_id = self.permit.cut_id;
        let cut_epoch = self.permit.cut_epoch;
        if self.edge
            || self.has_owner_pin()
            || wid.is_nil()
            || cut_id.is_nil()
            || cut_epoch == 0
            || wid == cut_id
            || !valid_workspace_key(expected_key)
            || workspace_core_id.trim().is_empty()
            || workspace_core_id != workspace_core_id.trim()
            || workspace_core_id == "personal"
            || workspace_core_id.chars().any(char::is_control)
        {
            return Err(CoreError::Forbidden);
        }
        // Claims and proves exact active `RUST_ACTIVE` lease for `(app_wid, cut_id, cut_epoch)`
        // and runs `bind_writer` + outbox recovery + `app.sync_head` boot registration.
        self.activate().await?;

        let mut tx = self.scoped(true).await?;
        sqlx::query("SELECT control.check_read($1,$2,$3)")
            .bind(cut_id)
            .bind(number(cut_epoch)?)
            .bind(self.boot)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        let ok: bool = sqlx::query_scalar(
            "SELECT current_user=session_user
              AND NOT pg_is_in_recovery()
              AND EXISTS(SELECT FROM pg_catalog.pg_roles r
                         WHERE r.rolname=session_user AND NOT r.rolsuper AND NOT r.rolbypassrls)
              AND control.allowed($1,ARRAY['runtime'::text])
              AND NOT control.import_open($1)
              AND NOT (CASE WHEN to_regclass('control.forward_stream') IS NOT NULL
                       THEN has_table_privilege(current_user,to_regclass('control.forward_stream'),'SELECT')
                       ELSE false END)
              AND EXISTS(SELECT FROM app.sync_head WHERE wid=$1)
              AND (SELECT count(*) FROM app.users WHERE wid=$1)=1
              AND EXISTS(SELECT FROM app.users WHERE wid=$1 AND id='local-owner' AND status='active')
              AND EXISTS(SELECT FROM app.memberships WHERE wid=$1 AND workspace_id='personal' AND user_id='local-owner' AND status='active')
              AND NOT EXISTS(SELECT FROM app.feishu_shared_apps WHERE wid=$1)
              AND NOT EXISTS(SELECT FROM app.stock_finance_bindings WHERE wid=$1)",
        )
        .bind(wid)
        .fetch_one(&mut *tx)
        .await
        .map_err(db_error)?;
        if !ok {
            return Err(CoreError::Forbidden);
        }
        tx.rollback().await.map_err(db_error)?;
        Ok(self)
    }

    async fn bound_owner(&self, primary: Uuid) -> Result<core_domain::site::account::SiteOwner> {
        use core_domain::site::account::SiteOwner;
        let edge = self.permit.wid;
        let mut tx = self.scoped(true).await?;
        let subject: String = sqlx::query_scalar(
            "SELECT e.subject FROM control.identity_provider p
             JOIN control.external_identities e ON e.wid=p.wid AND e.id=p.external_identity_id
             JOIN control.users u ON u.wid=e.wid AND u.id=e.user_id
             JOIN control.memberships m ON m.wid=u.wid AND m.user_id=u.id
             WHERE p.wid=$1 AND p.id=1 AND p.connected AND p.base_url=$2 AND e.issuer=$2
             AND e.user_id='local-owner' AND e.status='active' AND e.revoked_at IS NULL
             AND u.status='active' AND m.workspace_id='personal' AND m.status='active'
             AND NOT EXISTS (SELECT FROM control.deleted_subjects d
                 WHERE d.wid=e.wid AND d.issuer=e.issuer AND d.subject=e.subject)
             AND NOT EXISTS (SELECT FROM control.identity i WHERE i.wid=e.wid
                 AND ((i.target_wid=$3 AND (i.issuer,i.subject)<>(e.issuer,e.subject))
                   OR ((i.issuer,i.subject)=(e.issuer,e.subject) AND (i.target_wid<>$3 OR i.revoked_at IS NOT NULL))))"
        ).bind(edge).bind(ISSUER).bind(primary).fetch_optional(&mut *tx).await
            .map_err(db_error)?.ok_or(CoreError::Forbidden)?;
        let owner = SiteOwner::bind(edge, primary, ISSUER, &subject)?;
        tx.rollback().await.map_err(db_error)?;
        Ok(owner)
    }

    /// The caller has already pinned the mode, PG socket and cut-specific file.
    #[cfg(unix)]
    pub async fn connect_site(
        cfg: &SitePostgres,
        role: Role,
        permit: Permit,
        core: &str,
    ) -> Result<Self> {
        use sqlx::postgres::{PgConnectOptions, PgSslMode};
        if std::env::vars_os()
            .any(|(k, _)| k.to_string_lossy().to_ascii_uppercase().starts_with("PG"))
            || cfg.role != format!("nex_{}", role.name())
            || cfg.database != format!("nexbot_{}", permit.cut_id.simple())
            || !cfg.socket.is_absolute()
            || cfg.port == 0
        {
            return Err(CoreError::Forbidden);
        }
        let opts = PgConnectOptions::new()
            .socket(&cfg.socket)
            .port(cfg.port)
            .username(&cfg.role)
            .database(&cfg.database)
            .ssl_mode(PgSslMode::Disable)
            .options([
                ("statement_timeout", "5000"),
                ("lock_timeout", "1000"),
                ("jit", "off"),
            ]);
        let pool = PgPoolOptions::new()
            .max_connections(role.pool())
            .acquire_timeout(Duration::from_secs(2))
            .connect_with(opts)
            .await
            .map_err(db_error)?;
        let mut tx = pool.begin().await.map_err(db_error)?;
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        let ok:bool=sqlx::query_scalar("SELECT inet_server_addr() IS NULL AND current_database()=$1 AND current_user=$2 AND session_user=$2 AND control.allowed($3,ARRAY[$4::text])")
            .bind(&cfg.database).bind(&cfg.role).bind(permit.wid).bind(if role==Role::Edge{"edge"}else{"runtime"}).fetch_one(&mut *tx).await.map_err(db_error)?;
        if !ok {
            return Err(CoreError::Forbidden);
        }
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(permit.wid.to_string())
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        let ready=match role{
            Role::Edge=>sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM control.workspaces w JOIN control.identity_provider p USING(wid)
                WHERE w.wid=$1 AND w.id='personal' AND w.core_id=$2 AND w.owner_user_id='local-owner' AND w.status='active'
                AND p.id=1 AND p.base_url=$3 AND p.connected)")
                .bind(permit.wid).bind(core).bind(ISSUER).fetch_one(&mut *tx).await,
            Role::Workspace=>sqlx::query_scalar::<_,bool>(WORKSPACE).bind(permit.wid).fetch_one(&mut *tx).await,
        }.map_err(db_error)?;
        if !ready {
            return Err(CoreError::Forbidden);
        }
        tx.rollback().await.map_err(db_error)?;
        Self::from_pool(pool, permit).await
    }
}
const WORKSPACE:&str="SELECT EXISTS(SELECT FROM app.sync_head h JOIN app.memberships m USING(wid)
 JOIN app.users u ON (u.wid,u.id)=(m.wid,m.user_id)
 WHERE h.wid=$1 AND m.workspace_id='personal' AND m.user_id='local-owner' AND u.status='active' AND m.status='active')";
#[derive(Clone, Eq, PartialEq)]
pub struct LegacyStatus {
    pub directory: String,
    pub imported: u64,
    pub enrolled: bool,
    pub retired: bool,
    pub held: bool,
}
impl PgRead {
    pub async fn primary_online(&mut self) -> Result<()> {
        let wid = self.context().wid();
        if sqlx::query_scalar::<_, bool>(WORKSPACE)
            .bind(wid)
            .fetch_one(self.connection())
            .await
            .map_err(db_error)?
        {
            Ok(())
        } else {
            Err(CoreError::Forbidden)
        }
    }
    pub async fn wrong_site_routes(&mut self, primary: Uuid) -> Result<u64> {
        let wid = self.context().wid();
        let bad:i64=sqlx::query_scalar(
             "SELECT count(*) FROM control.route r LEFT JOIN control.legacy_session l USING(wid,kind,digest)
              LEFT JOIN control.identity i ON (i.wid,i.issuer,i.subject)=(r.wid,l.issuer,l.subject)
              WHERE r.wid=$1 AND r.kind='session' AND (
                (l.imported AND (r.target<>'N' OR r.target_wid IN ($1,$2) OR i.target_wid IS DISTINCT FROM r.target_wid))
                OR (r.revoked_at IS NULL AND r.expires_at>clock_timestamp() AND
                    (r.target_wid=r.wid OR (r.target='W')<>(r.target_wid=$2) OR
                    (r.target='W' AND l.digest IS NOT NULL) OR
                    (r.target='N' AND (i.target_wid IS DISTINCT FROM r.target_wid OR
                     (i.revoked_at IS NULL AND i.version<>r.route_version) OR r.session_version<1)))))")
              .bind(wid).bind(primary).fetch_one(self.connection()).await.map_err(db_error)?;
        bad.try_into().map_err(|_| CoreError::Internal)
    }
    pub async fn site_accounts(
        &mut self,
        primary: Uuid,
        core: &str,
    ) -> Result<BTreeMap<Uuid, LegacyStatus>> {
        use core_domain::domains::identity::hash;
        let w = self.context().wid();
        if let Some(pin) = self.signup_slot.clone()
            && (primary != pin.primary || self.signup_state().await? != "bound")
        {
            return Err(CoreError::Forbidden);
        }
        if let Some(pin) = self.forward_owner
            && primary != pin.workspace()
        {
            return Err(CoreError::Forbidden);
        }
        let ok=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM control.workspaces w JOIN control.identity_provider p USING(wid)
          WHERE w.wid=$1 AND w.id='personal' AND w.owner_user_id='local-owner' AND w.status='active' AND w.core_id=$2 AND p.id=1 AND p.base_url=$3 AND p.connected)")
          .bind(w).bind(core).bind(ISSUER).fetch_one(self.connection()).await.map_err(db_error)?;
        if !ok {
            return Err(CoreError::Forbidden);
        }
        type DirectoryRow = (Uuid, String, String, bool, bool, bool, bool, i64);
        let rows:Vec<DirectoryRow>=sqlx::query_as(
          "WITH imported AS (
              SELECT r.target_wid,l.issuer,l.subject,count(*) AS n FROM control.route r
              JOIN control.legacy_session l USING(wid,kind,digest)
              WHERE r.wid=$1 AND r.kind='session' AND r.target='N' AND l.imported
              GROUP BY r.target_wid,l.issuer,l.subject
           ) SELECT i.target_wid,i.issuer,i.subject,i.revoked_at IS NOT NULL,d.subject IS NOT NULL,
             EXISTS(SELECT FROM control.identity_effect e WHERE e.wid=i.wid AND e.kind='delete' AND e.ref=i.target_wid::text AND e.state IN ('sending','unknown')),
             EXISTS(SELECT FROM control.identity_effect e WHERE e.wid=i.wid AND e.kind='enroll' AND e.id='enroll:'||i.target_wid::text AND e.state='done'),
             coalesce(m.n,0) FROM control.identity i LEFT JOIN control.deleted_subjects d USING(wid,issuer,subject)
             LEFT JOIN imported m ON (m.target_wid,m.issuer,m.subject)=(i.target_wid,i.issuer,i.subject)
             WHERE i.wid=$1 AND i.target_wid<>$2 ORDER BY i.target_wid")
             .bind(w).bind(primary).fetch_all(self.connection()).await.map_err(db_error)?;
        if (self.signup_slot.is_some() || self.forward_owner.is_some()) && !rows.is_empty() {
            return Err(CoreError::Forbidden);
        }
        let mut accounts = BTreeMap::new();
        for (wid, issuer, subject, revoked, retired, held, enrolled, count) in rows {
            if issuer != ISSUER
                || subject.is_empty()
                || wid == w
                || wid.is_nil()
                || revoked != retired
                || held && retired
            {
                return Err(CoreError::Conflict);
            }
            let directory = hash(
                &serde_json::to_string(&(&issuer, &subject)).map_err(|_| CoreError::Internal)?,
            );
            if let Some(owner) = self.site_owner {
                owner.check(&issuer, &subject, wid, false)?;
            }
            let data = LegacyStatus {
                directory,
                retired,
                held,
                enrolled,
                imported: count.try_into().map_err(|_| CoreError::Internal)?,
            };
            if accounts.insert(wid, data).is_some() {
                return Err(CoreError::Conflict);
            }
        }
        Ok(accounts)
    }
}

impl PgRead {
    pub async fn site_feishu_workspace(
        &mut self,
        binding: &core_domain::site::config::Shared,
    ) -> Result<()> {
        if self.finance_bot().await?.as_deref() != Some(binding.bot.as_str())
            || !self.feishu_bound(&binding.app, Some(&binding.bot)).await?
        {
            return Err(CoreError::Forbidden);
        }
        let wid = self.context().wid();
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM app.feishu_shared_apps f WHERE f.wid=$1
             AND f.app_id=$2 AND f.bot_id=$3 AND f.bot_open_id=$4 AND f.connector_id<>''
             AND NOT EXISTS(SELECT FROM app.external_bots e WHERE (e.wid,e.bot_id)=(f.wid,f.bot_id))
             AND NOT EXISTS(SELECT FROM app.personal_feishu_apps p WHERE (p.wid,p.app_id)=(f.wid,f.app_id)))")
           .bind(wid).bind(&binding.app).bind(&binding.bot).bind(&binding.open_id)
           .fetch_one(self.connection()).await.map_err(db_error)?;
        if !valid {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
    pub async fn site_feishu_edge(
        &mut self,
        primary: Uuid,
        h: &core_domain::site::config::Handoff,
    ) -> Result<()> {
        let owner = self.feishu_account(primary).await?;
        self.finance_active(primary, None, &owner.issuer, &owner.subject)
            .await?;
        let wid = self.context().wid();
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM control.shared_feishu_apps a WHERE a.wid=$1
          AND a.app_id=$2 AND a.connector_id<>'' AND a.bot_id<>'' AND a.bot_open_id<>'' AND a.app_secret<>'' AND a.connection<>'disabled')")
          .bind(wid).bind(&h.app).fetch_one(self.connection()).await.map_err(db_error)?;
        if !valid {
            return Err(CoreError::Forbidden);
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::postgres::fixture::{call, isolated};
    #[tokio::test]
    async fn site_shared_robot_needs_the_live_finance_role_and_bot_open_id() {
        isolated(|db|async move{
            let store=db.store().await;
            let ctx=crate::test_support::workspace(db.wid,1).0;
            let fence=ctx.claim(&store,&call()).await.unwrap();
            db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                INSERT INTO app.memberships VALUES(app.current_wid(),'personal','local-owner','active');
                INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');
                INSERT INTO app.agent_roles VALUES(app.current_wid(),'personal','local-owner','finance_assistant','b');
                INSERT INTO app.feishu_shared_apps VALUES(app.current_wid(),'source','id','feishu','b','robot',1)").await;
            let mut binding=core_domain::site::config::Shared{app:"id".into(),bot:"b".into(),open_id:"robot".into()};
            store.read(&ctx).await.unwrap().site_feishu_workspace(&binding).await.unwrap();
            binding.open_id="owner".into();
            assert!(store.read(&ctx).await.unwrap().site_feishu_workspace(&binding).await.is_err());
            binding.open_id="robot".into();
            db.seed(&store,&ctx,&fence,"DELETE FROM app.agent_roles WHERE role='finance_assistant'").await;
            assert!(store.read(&ctx).await.unwrap().site_feishu_workspace(&binding).await.is_err());
        }).await;
    }

    #[tokio::test]
    async fn site_roster_counts_import_origin_even_after_expiry_but_never_a_new_login() {
        isolated(|db| imported_roster(db, false)).await;
    }

    #[tokio::test]
    async fn expired_imported_routes_still_have_to_match_the_right_account_and_n() {
        isolated(|db| imported_roster(db, true)).await;
    }

    async fn imported_roster(db: crate::postgres::fixture::Database, crossed: bool) {
        use crate::{WriteTx, domains::identity::Locator};
        use core_domain::{
            access::Session,
            domains::identity::{MONTH, now},
        };
        use sqlx::Executor;

        let legacy: Uuid = sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        let [primary, zero, multiple, fresh] = std::array::from_fn(|_| Uuid::new_v4());
        for id in [primary, zero, multiple, fresh] {
            sqlx::query("INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id) VALUES ($1,$1::uuid::text,'personal','public')")
                   .bind(id).execute(&db.admin).await.unwrap();
        }
        db.phase("IMPORTING").await;
        let mut import = db.import.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(db.wid.to_string())
            .execute(&mut *import)
            .await
            .unwrap();
        let batch: Uuid =
            sqlx::query_scalar("SELECT control.start_batch(decode(repeat('ef',32),'hex'),'site')")
                .fetch_one(&mut *import)
                .await
                .unwrap();
        sqlx::query("SELECT control.bind_batch($1)")
            .bind(batch)
            .execute(&mut *import)
            .await
            .unwrap();
        let source=format!("
                INSERT INTO control.users VALUES('{0}','local-owner','owner','active',1,1,NULL,'name@example.org');
                INSERT INTO control.workspaces VALUES('{0}','personal','old-core',1,'local-owner','test','active',1,1);
                INSERT INTO control.memberships VALUES('{0}','personal','local-owner','active',1,1);
                INSERT INTO control.external_identities VALUES('{0}','ext','local-owner','native-v1','{ISSUER}','one','active',1,NULL);
                INSERT INTO control.identity_provider VALUES('{0}',1,'nex-user','{ISSUER}','Test','ext',TRUE,1);
                INSERT INTO control.identity VALUES
                    ('{0}','{ISSUER}','old','{legacy}',clock_timestamp(),NULL,1),
                    ('{0}','{ISSUER}','zero','{zero}',clock_timestamp(),NULL,1),
                    ('{0}','{ISSUER}','multiple','{multiple}',clock_timestamp(),NULL,1);
                INSERT INTO control.route(wid,kind,digest,target_wid,target,route_version,session_version,expires_at)
                  VALUES('{0}','session',decode(repeat('01',32),'hex'),'{legacy}','N',1,1,clock_timestamp()-interval '1 hour'),
                     ('{0}','session',decode(repeat('03',32),'hex'),'{multiple}','N',1,1,clock_timestamp()+interval '1 hour'),
                     ('{0}','session',decode(repeat('04',32),'hex'),'{multiple}','N',1,1,clock_timestamp()-interval '1 hour');
                INSERT INTO control.legacy_session(wid,kind,digest,session_id,issuer,subject)
                  VALUES('{0}','session',decode(repeat('01',32),'hex'),'old-login','{ISSUER}','old'),
                     ('{0}','session',decode(repeat('03',32),'hex'),'three','{ISSUER}','multiple'),
                     ('{0}','session',decode(repeat('04',32),'hex'),'four','{ISSUER}','multiple')",db.wid);
        import.execute(source.as_str()).await.unwrap();
        if crossed {
            // Structurally valid foreign keys. Neither bad route can count for a tenant.
            let wrong=format!("INSERT INTO control.route(wid,kind,digest,target_wid,target,route_version,session_version,expires_at)
                    VALUES ('{0}','session',decode(repeat('05',32),'hex'),'{legacy}','N',1,1,clock_timestamp()-interval '1 hour'),
                           ('{0}','session',decode(repeat('06',32),'hex'),'{multiple}','W',1,1,clock_timestamp()-interval '1 hour');
                    INSERT INTO control.legacy_session(wid,digest,session_id,issuer,subject)
                    VALUES ('{0}',decode(repeat('05',32),'hex'),'five','{ISSUER}','zero'),
                           ('{0}',decode(repeat('06',32),'hex'),'six','{ISSUER}','multiple')",db.wid);
            import.execute(wrong.as_str()).await.unwrap();
        }
        import.commit().await.unwrap();
        let mut seal = db.import.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(db.wid.to_string())
            .execute(&mut *seal)
            .await
            .unwrap();
        sqlx::query("SELECT control.finish_batch($1)")
            .bind(batch)
            .execute(&mut *seal)
            .await
            .unwrap();
        seal.commit().await.unwrap();
        db.phase("RUST_ACTIVE").await;
        let store = db.edge_store().await;
        let ctx = crate::test_support::workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let rows = store
            .read(&ctx)
            .await
            .unwrap()
            .site_accounts(primary, "old-core")
            .await
            .unwrap();
        assert_eq!(rows[&legacy].imported, 1);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[&multiple].imported, 2);
        assert_eq!(rows[&zero].imported, 0);
        if crossed {
            assert_eq!(
                store
                    .read(&ctx)
                    .await
                    .unwrap()
                    .wrong_site_routes(primary)
                    .await
                    .unwrap(),
                2
            );
            return;
        }
        db.seed(&store,&ctx,&fence,&format!("INSERT INTO control.identity VALUES(app.current_wid(),'{ISSUER}','fresh','{fresh}',clock_timestamp(),NULL,1)")).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let l = Locator {
            wid: legacy,
            session: Session {
                id: "new-login".to_owned(),
                version: 1,
            },
            issuer: ISSUER.into(),
            subject: "old".into(),
        };
        tx.record_legacy(&l, &[2; 32], now() + MONTH).await.unwrap();
        let new_account = Locator {
            wid: fresh,
            session: Session {
                id: "first".into(),
                version: 1,
            },
            issuer: ISSUER.into(),
            subject: "fresh".into(),
        };
        tx.record_legacy(&new_account, &[8; 32], now() + MONTH)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        for sql in [
                "UPDATE control.legacy_session SET imported=true WHERE NOT imported",
                "UPDATE control.legacy_session SET imported=false WHERE imported",
                "INSERT INTO control.legacy_session(wid,digest,session_id,issuer,subject,imported)
                   SELECT wid,digest,session_id,issuer,subject,true FROM control.legacy_session WHERE NOT imported ON CONFLICT DO NOTHING",
                "UPDATE control.route SET target='W' WHERE digest=decode(repeat('01',32),'hex')",
                "UPDATE control.identity SET target_wid=app.current_wid() WHERE subject='old'",
            ]{
                let mut attempt=store.write(&ctx,&fence).await.unwrap();
                let err=sqlx::query(sql).execute(attempt.connection()).await.unwrap_err();
                assert_eq!(err.as_database_error().and_then(|e|e.code()).as_deref(),Some("42501"));
            }
        db.seed(&store,&ctx,&fence,"UPDATE control.route SET revoked_at=clock_timestamp() WHERE digest=decode(repeat('01',32),'hex')").await;
        let rows = store
            .read(&ctx)
            .await
            .unwrap()
            .site_accounts(primary, "old-core")
            .await
            .unwrap();
        assert_eq!(rows[&legacy].imported, 1);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[&fresh].imported, 0);
        assert_eq!(rows[&multiple].imported, 2);
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wrong_site_routes(primary)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wrong_site_routes(legacy)
                .await
                .unwrap(),
            2
        );
    }
}

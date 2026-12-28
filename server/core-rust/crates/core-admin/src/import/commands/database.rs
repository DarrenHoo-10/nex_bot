//! The control login performs read-only checks. Only the pinned import
//! login runs the data plan. Statistics are a separate controller step.
use super::*;
use sqlx::{
    Connection, PgConnection,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::time::Duration;

pub(super) struct Destination {
    pub control: PgPool,
    pub importer: PgPool,
}

fn name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 63 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
pub(super) trait Connector: Sync {
    fn open(
        &self,
        cluster: &contract::Cluster,
        role: &str,
        database_oid: i64,
    ) -> impl Future<Output = Result<PgPool>> + Send;
}
pub(super) struct Peer;
impl Connector for Peer {
    async fn open(
        &self,
        cluster: &contract::Cluster,
        role: &str,
        database_oid: i64,
    ) -> Result<PgPool> {
        if !name(role)
            || !name(&cluster.database)
            || !cluster.socket.is_absolute()
            || cluster.port == 0
        {
            return Err(Error::Invalid);
        }
        let options = PgConnectOptions::new()
            .socket(&cluster.socket)
            .port(cluster.port)
            .username(role)
            .database(&cluster.database)
            .options([("lock_timeout", "2000"), ("statement_timeout", "300000")]);
        let controller = role == cluster.role;
        Ok(PgPoolOptions::new()
        .after_connect(move |conn, _| {
            Box::pin(async move {
                let oid:i64=sqlx::query_scalar("SELECT oid::bigint FROM pg_catalog.pg_database WHERE datname=current_database()").fetch_one(&mut *conn).await?;
                if oid!=database_oid{return Err(sqlx::Error::Protocol("unexpected target database".into()));}
                if controller {
                    verify_control_role(conn)
                        .await
                        .map_err(|_| sqlx::Error::Protocol("invalid controller role".into()))?;
                }
                Ok(())
            })
        })
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(options)
        .await?)
    }
}

/// Called on the actual controller connection by both the importer and
/// the site doctor, including after PostgreSQL retires a sealed importer.
pub async fn verify_control_role(conn: &mut PgConnection) -> Result<()> {
    // Use the production inventory even in a partial build. Missing domain
    // registration is diagnosed independently by Registry::production.
    let registry = Registry::registered()?;
    let mut public = registry.public.all_targets()?;
    // Non-source bookkeeping granted to import by control.provision.
    public.extend(
        [
            "control.identity_nonce",
            "control.identity_effect",
            "control.revocation",
            "control.shared_receipt",
            "control.edge_head",
            "control.import_chunk",
            "control.import_watermark",
        ]
        .map(String::from),
    );
    let primary = registry.primary.all_targets()?;
    let shared = registry
        .public
        .core
        .iter()
        .filter(|m| m.domain == Some("D18") && !m.omitted())
        .map(Mapping::table)
        .collect::<Result<Vec<_>>>()?;
    let valid: bool = sqlx::query_scalar(include_str!("role_check.sql"))
        .bind(public.into_iter().collect::<Vec<_>>())
        .bind(primary.into_iter().collect::<Vec<_>>())
        .bind(shared)
        .fetch_one(&mut *conn)
        .await?;
    if !valid {
        return Err(Error::Database);
    }
    stock::verify_grants(conn).await
}

impl Destination {
    pub(super) async fn open(
        control: &PgPool,
        cluster: &contract::Cluster,
        database_oid: i64,
        wid: Uuid,
        connect: &impl Connector,
    ) -> Result<Self> {
        let logins:Vec<String>=sqlx::query_scalar(
            "SELECT p.login::text FROM control.principal p JOIN pg_roles r
             ON p.role_oid=r.oid AND p.login=r.rolname
             WHERE p.wid=$1 AND p.purpose='import' AND r.rolcanlogin
             AND NOT (r.rolsuper OR r.rolbypassrls OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication)
             AND NOT EXISTS (SELECT FROM pg_auth_members WHERE member=r.oid)")
            .bind(wid).fetch_all(control).await?;
        let [role] = &logins[..] else {
            return Err(Error::Database);
        };
        if role == &cluster.role {
            return Err(Error::Database);
        }
        let importer = connect.open(cluster, role, database_oid).await?;
        Ok(Self {
            control: control.clone(),
            importer,
        })
    }

    pub(super) async fn permissions(&self, wid: Uuid, layout: &Layout) -> Result<()> {
        verify_control_role(&mut *self.control.acquire().await?).await?;
        let authorized: bool = sqlx::query_scalar(
            "SELECT control.allowed($1,ARRAY['import'])
            AND session_user=current_user AND NOT pg_is_in_recovery()
            AND NOT has_any_column_privilege(current_user,'control.workspace','INSERT')",
        )
        .bind(wid)
        .fetch_one(&self.importer)
        .await?;
        if !authorized {
            return Err(Error::Database);
        }
        core_store::postgres::migrate(
            &self.importer,
            core_store::postgres::Migration::VerifyImport,
        )
        .await
        .map_err(|_| Error::Integrity)?;
        let names: Vec<_> = layout.all_targets()?.into_iter().collect();
        if names.is_empty() {
            return Err(Error::Mapping);
        }
        let access: bool = sqlx::query_scalar(
            "SELECT bool_and(
            has_table_privilege(current_user,t::regclass,'SELECT') AND
            has_table_privilege(current_user,t::regclass,'INSERT'))
            FROM unnest($1::text[]) t",
        )
        .bind(&names)
        .fetch_one(&self.importer)
        .await?;
        if !access {
            return Err(Error::Database);
        }
        let mut conn = self.importer.acquire().await?;
        let rebuildable = layout
            .core
            .iter()
            .chain(&layout.companion)
            .filter(|m| m.rebuildable.is_some())
            .map(Mapping::table)
            .collect::<Result<BTreeSet<_>>>()?;
        // Plan orders mapped tables only. Session rebuild follows their verification.
        target::Destination::order(
            &mut conn,
            layout.targets()?.into_iter().collect(),
            &rebuildable,
        )
        .await?;
        let mut tx = conn.begin().await?;
        sqlx::query("SET TRANSACTION READ ONLY")
            .execute(&mut *tx)
            .await?;
        for m in layout
            .core
            .iter()
            .chain(&layout.companion)
            .filter(|m| !m.omitted())
        {
            target::Table::new(0).prepare(&mut tx, m).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub(super) enum Batch {
    Empty,
    Loading(Uuid, String),
    Sealed(Uuid, String),
}

/// A scoped role cannot detect another workspace's data. This check must
/// run with the controller's read access and fail if RLS would hide rows.
async fn empty_outside(conn: &mut PgConnection, allowed: &[Uuid], primary: Uuid) -> Result<()> {
    // This is a dedicated first-cut database. Check the catalog rather
    // than asking for SELECT on unrelated user schemas or foreign tables.
    let unrelated: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
            WHERE n.nspname !~ '^pg_' AND n.nspname<>'information_schema'
              AND c.relpersistence<>'t' AND c.relkind IN ('r','p','m','f')
              AND (n.nspname NOT IN ('app','control') OR c.relkind IN ('m','f'))
              AND NOT (n.nspname='public' AND c.relname='_sqlx_migrations' AND c.relkind='r'))",
    )
    .fetch_one(&mut *conn)
    .await?;
    if unrelated {
        return Err(Error::BatchConflict);
    }
    let tables:Vec<(String,bool,bool)>=sqlx::query_as(
        "SELECT format('%I.%I',n.nspname,c.relname), EXISTS(
            SELECT FROM pg_attribute WHERE attrelid=c.oid AND attname='wid' AND NOT attisdropped), n.nspname='app'
         FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
         WHERE n.nspname IN ('app','control') AND c.relkind IN ('r','p') AND NOT c.relispartition
           AND NOT(n.nspname='control' AND c.relname IN
            ('workspace','authority','principal','legacy_binding','bot_table_policy','import_batch'))")
        .fetch_all(&mut *conn).await?;
    // The gateway never owns application data. Even an existing sealed
    // gateway batch cannot make an edge wid valid in app.*.
    let app: Vec<_> = allowed
        .iter()
        .copied()
        .filter(|wid| *wid == primary)
        .collect();
    for application in [true, false] {
        let allowed = if application { app.as_slice() } else { allowed };
        let scoped_tables = tables
            .iter()
            .filter(|t| t.2 == application)
            .collect::<Vec<_>>();
        for group in scoped_tables.chunks(32) {
            let mut uses_scope = false;
            let checks = group
                .iter()
                .map(|(table, scoped, _)| {
                    if !allowed.is_empty() && *scoped {
                        uses_scope = true;
                        format!("EXISTS(SELECT FROM {table} WHERE wid IS NULL OR NOT wid=ANY($1))")
                    } else {
                        format!("EXISTS(SELECT FROM {table})")
                    }
                })
                .collect::<Vec<_>>()
                .join(" OR ");
            let sql = format!("SELECT {checks}");
            let mut query = sqlx::query_scalar::<_, bool>(&sql);
            if uses_scope {
                query = query.bind(allowed);
            }
            if query.fetch_one(&mut *conn).await? {
                return Err(Error::BatchConflict);
            }
        }
    }
    Ok(())
}

pub(super) async fn independent(pool: &PgPool, registry: &Registry) -> Result<()> {
    let public: Vec<_> = registry.public.all_targets()?.into_iter().collect();
    let primary: Vec<_> = registry.primary.all_targets()?.into_iter().collect();
    let invalid:bool=sqlx::query_scalar("WITH g AS (SELECT t::regclass id FROM unnest($1::text[]) t),
        w AS (SELECT t::regclass id FROM unnest($2::text[]) t)
        SELECT EXISTS(SELECT FROM pg_constraint c WHERE c.contype='f' AND
            ((c.conrelid IN (SELECT id FROM g) AND c.confrelid IN (SELECT id FROM w))
            OR (c.conrelid IN (SELECT id FROM w) AND c.confrelid IN (SELECT id FROM g))
            OR (NOT c.convalidated AND c.conrelid IN (SELECT id FROM g UNION ALL SELECT id FROM w))))")
        .bind(public).bind(primary).fetch_one(pool).await?;
    if invalid {
        return Err(Error::Integrity);
    }
    Ok(())
}

/// Validate the entire control inventory in the same read snapshot as the
/// batch ledger. A new N workspace is legitimate only after G is live. It
/// can be a routing target, never a PostgreSQL principal or a writer.
async fn inventory(
    conn: &mut PgConnection,
    r: &Request,
    action: Action,
    sealed: bool,
) -> Result<()> {
    let base = [r.edge, r.wid];
    let complete: bool = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM control.workspace WHERE wid=ANY($1))=2
            AND EXISTS(SELECT FROM control.workspace e JOIN control.workspace m ON m.wid=$3
                WHERE e.wid=$2 AND e.legacy_key='edge' AND e.public_core_id=m.public_core_id)
            AND NOT EXISTS (SELECT FROM control.workspace WHERE status<>'active')
            AND NOT EXISTS (
                SELECT FROM control.principal p LEFT JOIN pg_roles r ON p.role_oid=r.oid AND p.login=r.rolname
                WHERE NOT p.wid=ANY($1) OR r.oid IS NULL)")
        .bind(base.as_slice()).bind(r.edge).bind(r.wid).fetch_one(&mut *conn).await?;
    if !complete {
        return Err(Error::Integrity);
    }
    // The controller owns the frozen rows. Match them by wid and directory
    // key only. Only registrations made after activation have to follow
    // allocate_legacy's convention of storing their UUID as legacy_core_id.
    type LegacyRow = (Uuid, String, String, bool, Option<String>, Option<String>);
    let extras: Vec<LegacyRow> = sqlx::query_as(
        "SELECT w.wid,w.legacy_key,w.legacy_core_id,w.public_core_id=e.public_core_id,
                i.issuer,i.subject
         FROM control.workspace w JOIN control.workspace e ON e.wid=$2
         LEFT JOIN control.identity i ON i.wid=e.wid AND i.target_wid=w.wid
         WHERE NOT w.wid=ANY($1)",
    )
    .bind(base.as_slice())
    .bind(r.edge)
    .fetch_all(&mut *conn)
    .await?;
    // Sealed public replay can occur after G has admitted a new account.
    // A loading public batch must still match the original roster exactly.
    let after_activation =
        match action {
            Action::Public if sealed => sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM control.authority WHERE wid=$1 AND phase='RUST_ACTIVE'
                  AND cut_id=$2 AND cut_epoch=$3)",
            )
            .bind(r.edge)
            .bind(r.cut_id)
            .bind(r.cut_epoch)
            .fetch_one(&mut *conn)
            .await?,
            Action::Primary => sealed,
            _ => false,
        };
    let mut frozen = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for (wid, key, legacy_core, same_public, issuer, subject) in extras {
        if !same_public || !seen.insert(wid) {
            return Err(Error::Integrity);
        }
        if let Some(expected) = r.accounts.get(&wid) {
            if expected != &key {
                return Err(Error::Integrity);
            }
            frozen.insert(wid);
            if issuer.is_none() && !sealed {
                continue;
            }
        } else if !after_activation || legacy_core != wid.to_string() {
            return Err(Error::Integrity);
        }
        // A revoked identity still proves allocation, never permission to log in.
        let (Some(issuer), Some(subject)) = (issuer, subject) else {
            return Err(Error::Integrity);
        };
        let encoded = serde_json::to_string(&(&issuer, &subject)).map_err(|_| Error::Integrity)?;
        if issuer.is_empty()
            || subject.is_empty()
            || core_domain::domains::identity::hash(&encoded) != key
        {
            return Err(Error::Integrity);
        }
    }
    if frozen.len() != r.accounts.len() {
        return Err(Error::Integrity);
    }
    Ok(())
}

pub(super) async fn check(
    pool: &PgPool,
    r: &Request,
    action: Action,
    accounts: &BTreeMap<Uuid, String>,
) -> Result<Batch> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    verify_control_role(&mut tx).await?;
    sqlx::query("SET LOCAL row_security=off")
        .execute(&mut *tx)
        .await?;
    let (system,oid): (i64,i64) = sqlx::query_as("SELECT system_identifier,oid::bigint FROM pg_catalog.pg_control_system(),pg_catalog.pg_database WHERE datname=current_database()")
        .fetch_one(&mut *tx)
        .await?;
    if system != r.pg_system_id || oid != r.database_oid {
        return Err(Error::Integrity);
    }
    if accounts
        .iter()
        .filter(|(wid, _)| **wid != r.wid)
        .ne(r.accounts.iter())
    {
        return Err(Error::Integrity);
    }
    let target = r.target(action);
    let mut batch = Batch::Empty;
    let mut allowed = Vec::new();
    let mut public_sealed = false;
    let rows:Vec<(Uuid,Uuid,String,String,String,bool)>=sqlx::query_as(
        "SELECT wid,batch_id,state,encode(snapshot,'hex'),mapping,cut_id=$1 AND cut_epoch=$2 FROM control.import_batch")
        .bind(r.cut_id).bind(r.cut_epoch).fetch_all(&mut *tx).await?;
    for (wid, id, state, digest, version, same_cut) in rows {
        if !same_cut || id.is_nil() || action == Action::Preflight || allowed.contains(&wid) {
            return Err(Error::BatchConflict);
        }
        let scope = if wid == r.edge {
            Action::Public
        } else if wid == r.wid {
            Action::Primary
        } else {
            return Err(Error::BatchConflict);
        };
        if version != format!("{}:{CHUNK}", r.mapping(scope)?) {
            return Err(Error::BatchConflict);
        }
        allowed.push(wid);
        if scope == Action::Public {
            public_sealed = state == "sealed";
        }
        if wid == target {
            if action == Action::Public && r.source_hash.as_ref() != Some(&digest) {
                return Err(Error::BatchConflict);
            }
            batch = match state.as_str() {
                "loading" => Batch::Loading(id, digest),
                "sealed" => Batch::Sealed(id, digest),
                _ => return Err(Error::BatchConflict),
            }
        }
    }
    if action == Action::Primary && !public_sealed
        || action == Action::Public && allowed.contains(&r.wid) && !public_sealed
    {
        return Err(Error::BatchConflict);
    }
    inventory(&mut tx, r, action, public_sealed).await?;
    let phases:Vec<(Uuid,String,bool,bool,bool)>=sqlx::query_as(
        "SELECT wid,phase,cut_id=$1 AND cut_epoch=$2,epoch=0 AND first_write_at IS NULL AND owner_boot IS NULL,cut_epoch<$2
         FROM control.authority")
        .bind(r.cut_id).bind(r.cut_epoch).fetch_all(&mut *tx).await?;
    if ![r.edge, r.wid]
        .iter()
        .all(|id| phases.iter().any(|row| row.0 == *id))
    {
        return Err(Error::Integrity);
    }
    for (wid, phase, matches_cut, unused, older) in phases {
        let initial = unused && matches!(phase.as_str(), "HOLD" | "NODE_ACTIVE");
        let valid = if wid != r.wid && wid != r.edge {
            false
        } else if action == Action::Preflight {
            initial && older
        } else if action == Action::Primary && wid == r.edge {
            matches_cut && phase == "RUST_ACTIVE"
        } else if wid == target && matches!(batch, Batch::Sealed(..)) {
            matches_cut
        } else {
            matches_cut && unused && phase == "IMPORTING"
        };
        if !valid {
            return Err(Error::BatchConflict);
        }
    }
    empty_outside(&mut tx, &allowed, r.wid).await?;
    tx.commit().await?;
    Ok(batch)
}

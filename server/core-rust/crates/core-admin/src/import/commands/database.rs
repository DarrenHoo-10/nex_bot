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
async fn peer(cluster: &contract::Cluster, role: &str) -> Result<PgPool> {
    if !name(role) || !name(&cluster.database) || !cluster.socket.is_absolute() || cluster.port == 0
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

/// Shared by first-cut commands and the site doctor. Check effective
/// privileges (including PUBLIC and column grants) on the actual session.
/// Statistics and freeze permissions are checked by their own operations.
pub async fn verify_control_role(conn: &mut PgConnection) -> Result<()> {
    let valid: bool = sqlx::query_scalar(
        "WITH objects AS (
            SELECT c.oid,c.relkind FROM pg_catalog.pg_class c
            JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
            WHERE n.nspname IN ('app','control')
        )
        SELECT EXISTS(
            SELECT FROM pg_catalog.pg_roles r
            WHERE r.rolname=current_user AND session_user=current_user AND NOT pg_is_in_recovery()
              AND r.rolcanlogin AND r.rolbypassrls
              AND NOT (r.rolsuper OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication)
              AND NOT EXISTS(SELECT FROM pg_catalog.pg_auth_members WHERE member=r.oid)
              AND NOT EXISTS(SELECT FROM pg_catalog.pg_database WHERE datdba=r.oid)
              AND NOT has_database_privilege(r.oid,current_database(),'CREATE')
              AND NOT EXISTS(SELECT FROM pg_catalog.pg_namespace n WHERE n.nspowner=r.oid
                             OR has_schema_privilege(r.oid,n.oid,'CREATE'))
              AND NOT EXISTS(SELECT FROM pg_catalog.pg_proc WHERE proowner=r.oid)
              AND NOT EXISTS(SELECT FROM pg_catalog.pg_class WHERE relowner=r.oid)
              AND NOT EXISTS(
                 SELECT FROM objects c WHERE (
                    (c.relkind='S' AND has_sequence_privilege(r.oid,c.oid,'USAGE,UPDATE'))
                    OR (c.relkind IN ('r','p','v','f') AND (
                        has_table_privilege(r.oid,c.oid,'INSERT,DELETE,TRUNCATE,TRIGGER')
                        OR has_any_column_privilege(r.oid,c.oid,'INSERT')
                        OR (c.oid<>'control.authority'::regclass AND (
                            has_table_privilege(r.oid,c.oid,'UPDATE')
                            OR has_any_column_privilege(r.oid,c.oid,'UPDATE')))
                    ))
                 ))
        ) AND NOT EXISTS (
            SELECT FROM control.principal p CROSS JOIN objects c
            WHERE p.purpose='import' AND c.relkind IN ('r','p','v','f')
            AND (has_table_privilege(p.role_oid,c.oid,'UPDATE,DELETE,TRUNCATE')
                OR has_any_column_privilege(p.role_oid,c.oid,'UPDATE'))
        )",
    )
    .fetch_one(conn)
    .await?;
    if !valid {
        return Err(Error::Database);
    }
    Ok(())
}

pub(super) async fn control(cluster: &contract::Cluster) -> Result<PgPool> {
    peer(cluster, &cluster.role).await
}

impl Destination {
    pub(super) async fn open(
        control: &PgPool,
        cluster: &contract::Cluster,
        wid: Uuid,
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
        let importer = peer(cluster, role).await?;
        Ok(Self {
            control: control.clone(),
            importer,
        })
    }

    pub(super) async fn permissions(&self, wid: Uuid, layout: &Layout) -> Result<()> {
        verify_control_role(&mut *self.control.acquire().await?).await?;
        let authorized: bool = sqlx::query_scalar(
            "SELECT control.allowed($1,ARRAY['import'])
            AND session_user=current_user AND NOT pg_is_in_recovery()",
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
    expected: &[Uuid],
) -> Result<()> {
    let complete:bool=sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM control.workspace WHERE wid=ANY($1))=cardinality($1)
            AND NOT EXISTS (SELECT FROM control.workspace WHERE status<>'active')
            AND NOT EXISTS (
                SELECT FROM control.principal p LEFT JOIN pg_roles r ON p.role_oid=r.oid AND p.login=r.rolname
                WHERE NOT p.wid=ANY($1) OR r.oid IS NULL)")
        .bind(expected).fetch_one(&mut *conn).await?;
    if !complete {
        return Err(Error::Integrity);
    }
    let extras: Vec<(Uuid, String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT w.wid,w.legacy_key,i.issuer,i.subject
         FROM control.workspace w LEFT JOIN control.identity i
           ON i.wid=$2 AND i.target_wid=w.wid AND i.revoked_at IS NULL
         WHERE NOT w.wid=ANY($1)",
    )
    .bind(expected)
    .bind(r.edge)
    .fetch_all(conn)
    .await?;
    let mut seen = BTreeSet::new();
    for (wid, key, issuer, subject) in extras {
        let (Some(issuer), Some(subject)) = (issuer, subject) else {
            return Err(Error::Integrity);
        };
        let encoded = serde_json::to_string(&(&issuer, &subject)).map_err(|_| Error::Integrity)?;
        if action != Action::Primary
            || !seen.insert(wid)
            || issuer.is_empty()
            || subject.is_empty()
            || core_domain::domains::identity::hash(&encoded) != key
        {
            return Err(Error::Integrity);
        }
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
    let system: i64 = sqlx::query_scalar("SELECT system_identifier FROM pg_control_system()")
        .fetch_one(&mut *tx)
        .await?;
    if system != r.pg_system_id {
        return Err(Error::Integrity);
    }
    let mut expected = accounts.keys().copied().collect::<BTreeSet<_>>();
    expected.extend([r.edge, r.wid]);
    inventory(
        &mut tx,
        r,
        action,
        &expected.iter().copied().collect::<Vec<_>>(),
    )
    .await?;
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
            expected.contains(&wid) && initial
        } else if action == Action::Preflight {
            initial && older
        } else if action == Action::Primary && wid == r.edge {
            matches_cut && phase == "RUST_ACTIVE"
        } else if matches!(batch, Batch::Sealed(..)) {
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

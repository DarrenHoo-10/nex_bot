//! Separate peer connections: the control login inspects the whole database
//! and updates statistics. Only the pinned import login runs the data plan.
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
    Ok(PgPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(options)
        .await?)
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
        let names: Vec<_> = layout.targets()?.into_iter().collect();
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
        Self::statistics_targets(&self.control, layout).await?;
        let mut conn = self.importer.acquire().await?;
        let rebuildable = layout
            .core
            .iter()
            .chain(&layout.companion)
            .filter(|m| m.rebuildable.is_some())
            .map(Mapping::table)
            .collect::<Result<BTreeSet<_>>>()?;
        target::Destination::order(&mut conn, names, &rebuildable).await?;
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

    async fn statistics_targets(control: &PgPool, layout: &Layout) -> Result<Vec<String>> {
        let mut names = layout.targets()?;
        if layout.sessions() {
            for table in [
                "session_event",
                "session_branch",
                "session_checkpoint",
                "chat_provenance",
                "pending_tool",
                "runtime_handover_proof",
            ] {
                names.insert(format!("app.{}", quote(table)));
            }
        }
        // PostgreSQL can return success with only a warning on a privilege
        // failure. Check every target before accepting that result.
        let names: Vec<_> = names.into_iter().collect();
        let ok: bool = sqlx::query_scalar(
            "SELECT bool_and(has_table_privilege(current_user,t::regclass,'MAINTAIN'))
            FROM unnest($1::text[]) t",
        )
        .bind(&names)
        .fetch_one(control)
        .await?;
        if !ok || names.is_empty() {
            return Err(Error::Database);
        }
        Ok(names)
    }

    pub(super) async fn analyze(control: &PgPool, layout: &Layout) -> Result<()> {
        let names = Self::statistics_targets(control, layout).await?;
        sqlx::query(&format!("ANALYZE {}", names.join(",")))
            .execute(control)
            .await?;
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) enum Batch {
    Empty,
    Loading(Uuid),
    Sealed(Uuid),
}

/// A scoped role cannot detect another workspace's data. This check must
/// run with the controller's read access and fail if RLS would hide rows.
async fn empty_outside(conn: &mut PgConnection, allowed: &[Uuid]) -> Result<()> {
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
    let tables:Vec<(String,bool)>=sqlx::query_as(
        "SELECT format('%I.%I',n.nspname,c.relname), EXISTS(
            SELECT FROM pg_attribute WHERE attrelid=c.oid AND attname='wid' AND NOT attisdropped)
         FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
         WHERE n.nspname IN ('app','control') AND c.relkind IN ('r','p') AND NOT c.relispartition
           AND NOT(n.nspname='control' AND c.relname IN
            ('workspace','authority','principal','legacy_binding','bot_table_policy','import_batch'))")
        .fetch_all(&mut *conn).await?;
    for group in tables.chunks(32) {
        let mut uses_scope = false;
        let checks = group
            .iter()
            .map(|(table, scoped)| {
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
    Ok(())
}

pub(super) async fn independent(pool: &PgPool, registry: &Registry) -> Result<()> {
    let public: Vec<_> = registry.public.targets()?.into_iter().collect();
    let primary: Vec<_> = registry.primary.targets()?.into_iter().collect();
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
    let active: Vec<Uuid> =
        sqlx::query_scalar("SELECT wid FROM control.workspace WHERE status='active' ORDER BY wid")
            .fetch_all(&mut *tx)
            .await?;
    if expected.into_iter().ne(active) {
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
            if r.source_hash.as_ref() != Some(&digest) {
                return Err(Error::BatchConflict);
            }
            batch = match state.as_str() {
                "loading" => Batch::Loading(id),
                "sealed" => Batch::Sealed(id),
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
         FROM control.authority WHERE wid IN ($3,$4)")
        .bind(r.cut_id).bind(r.cut_epoch).bind(r.edge).bind(r.wid).fetch_all(&mut *tx).await?;
    if phases.len() != 2 {
        return Err(Error::Integrity);
    }
    for (wid, phase, matches_cut, unused, older) in phases {
        let valid = if action == Action::Preflight {
            unused && older && matches!(phase.as_str(), "HOLD" | "NODE_ACTIVE")
        } else if matches!(batch, Batch::Sealed(_)) {
            matches_cut
        } else if action == Action::Primary && wid == r.edge {
            matches_cut && phase == "RUST_ACTIVE"
        } else {
            matches_cut && unused && phase == "IMPORTING"
        };
        if !valid {
            return Err(Error::BatchConflict);
        }
    }
    if !matches!(batch, Batch::Sealed(_)) {
        empty_outside(&mut tx, &allowed).await?;
    }
    tx.commit().await?;
    Ok(batch)
}

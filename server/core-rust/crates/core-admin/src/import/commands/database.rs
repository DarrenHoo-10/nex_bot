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
    // edge_head is retained only for restoring existing snapshots. Neither
    // sync_outbox nor the subject/role bindings are import write targets.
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
    verify_memory_schema(conn).await?;
    stock::verify_grants(conn).await
}

// An empty snapshot cannot exercise the triggers or the stored expressions.
// The controller can check the catalogs without executing any app function.
pub(super) async fn verify_memory_schema(conn: &mut PgConnection) -> Result<()> {
    let ready: bool = sqlx::query_scalar(
        "SELECT
           (SELECT count(*)=2 FROM pg_catalog.pg_attribute
            WHERE attrelid IN ('app.message'::regclass,'app.conversation_episodes'::regclass)
              AND attname='content_hash' AND attgenerated='s' AND attnotnull AND NOT attisdropped)
           AND (SELECT count(*)=6 FROM pg_catalog.pg_trigger
                WHERE tgrelid IN ('app.assistant_memories'::regclass,'app.assistant_memory_versions'::regclass)
                  AND tgname IN ('memory_refs_insert','memory_refs_update','memory_refs_delete')
                  AND tgfoid='app.index_assistant_memory_refs()'::regprocedure AND tgenabled IN ('O','A'))
           AND (SELECT bool_and(c.relrowsecurity AND c.relforcerowsecurity)
                FROM pg_catalog.pg_partition_tree('app.assistant_memory_refs') t
                JOIN pg_catalog.pg_class c ON c.oid=t.relid) IS TRUE",
    )
    .fetch_one(conn)
    .await?;
    if !ready {
        return Err(Error::Database);
    }
    Ok(())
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
async fn check_no_unrelated_relations(conn: &mut PgConnection) -> Result<()> {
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
    Ok(())
}

async fn empty_outside(conn: &mut PgConnection, allowed: &[Uuid], primary: Uuid) -> Result<()> {
    check_no_unrelated_relations(conn).await?;
    let tables:Vec<(String,bool,bool)>=sqlx::query_as(
        "SELECT format('%I.%I',n.nspname,c.relname), EXISTS(
            SELECT FROM pg_attribute WHERE attrelid=c.oid AND attname='wid' AND NOT attisdropped), n.nspname='app'
         FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
         WHERE n.nspname IN ('app','control') AND c.relkind IN ('r','p') AND NOT c.relispartition
           AND NOT(n.nspname='control' AND c.relname IN
            ('workspace','authority','principal','principal_binding','legacy_binding','bot_table_policy','import_batch'))")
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

/// 1035 is not a SQLite input or an importer write target. Check each JSON
/// position, even nulls and repeated references, and reject surplus rows
/// (including orphans) without materializing the workspace's JSON in Rust.
pub(super) async fn verify_memory_refs(pool: &PgPool, wid: Uuid) -> Result<()> {
    let mut expected = 0_i64;
    for (parent, version) in [
        ("app.assistant_memories", "r.history_version IS NULL"),
        (
            "app.assistant_memory_versions",
            "r.history_version=p.version",
        ),
    ] {
        let sql = format!(
            "WITH page AS MATERIALIZED (
               SELECT id,version,legacy_seq,refs_json::jsonb AS refs FROM {parent}
               WHERE wid=$1 AND legacy_seq >= $2 ORDER BY legacy_seq LIMIT $3
             )
             SELECT max(p.legacy_seq),count(x.ord),count(hit.ord)
             FROM page p
             LEFT JOIN LATERAL jsonb_array_elements(p.refs) WITH ORDINALITY x(item,ord) ON true
             LEFT JOIN LATERAL (
               SELECT r.ord FROM app.assistant_memory_refs r
               WHERE r.wid=$1 AND r.memory_id=p.id AND {version} AND r.ord=x.ord
                 AND r.ref_id IS NOT DISTINCT FROM (x.item->>'id')
                 AND r.ref_hash IS NOT DISTINCT FROM (x.item->>'hash')
                 AND r.ref_bot_id IS NOT DISTINCT FROM (x.item->>'botId')
               LIMIT 1
             ) hit ON true"
        );
        let mut start = i64::MIN;
        loop {
            let (last, rows, matched): (Option<i64>, i64, i64) = sqlx::query_as(&sql)
                .bind(wid)
                .bind(start)
                .bind(i64::from(CHUNK))
                .fetch_one(pool)
                .await?;
            if rows != matched {
                return Err(Error::Integrity);
            }
            expected = expected.checked_add(rows).ok_or(Error::Integrity)?;
            let Some(next) = last.and_then(|n| n.checked_add(1)) else {
                break;
            };
            start = next;
        }
    }
    let actual: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app.assistant_memory_refs WHERE wid=$1")
            .bind(wid)
            .fetch_one(pool)
            .await?;
    if actual != expected {
        return Err(Error::Integrity);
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ForwardCheckMode {
    /// Target DB is fresh/loading for G, or G is already sealed (matching exact
    /// cut/mapping/source_hash) while W is still unsealed (resuming after a
    /// post-G-seal / pre-W-seal crash). Refuses an already-sealed W.
    MaterializePublicOrResumeSealed,
    /// G must already be sealed (retired `import_edge`), W unsealed; both still in `IMPORTING`.
    MaterializePrimary,
    /// Read-only verification immediately after G seals (before W runs); both in `IMPORTING`.
    ReadSealedPublic,
    /// Read-only verification after both G and W seal; both still unactivated in `IMPORTING`.
    ReadSealedBoth,
}

pub(super) struct BusinessTargetCheck<'a> {
    pub database: &'a str,
    pub database_oid: i64,
    pub pg_system_id: i64,
    pub controller_role: &'a str,
    pub edge_wid: Uuid,
    pub app_wid: Uuid,
    pub shadow_wid: Uuid,
    pub shadow_database_oid: Option<i64>,
    pub workspace_key: &'a str,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
}

const RESERVED_FINALIZE_DBS: &[&str] = &[
    "postgres",
    "template0",
    "template1",
    "nex_core",
    "nex_drill",
];

async fn table_has_rows(tx: &mut PgConnection, qualified: &str) -> Result<bool> {
    let exists: bool = sqlx::query_scalar("SELECT pg_catalog.to_regclass($1) IS NOT NULL")
        .bind(qualified)
        .fetch_one(&mut *tx)
        .await?;
    if !exists {
        return Ok(false);
    }
    let sql = format!("SELECT EXISTS(SELECT 1 FROM {qualified})");
    Ok(sqlx::query_scalar::<_, bool>(&sql)
        .fetch_one(&mut *tx)
        .await?)
}

type RegistryRow = (String, String, String, Uuid, bool, bool);

// Migration 1000 also registers identities inserted by the offline importer.
// A partial G batch may have either origin; a sealed one must have both.
pub(crate) async fn check_forward_registry(
    conn: &mut PgConnection,
    edge: Uuid,
    app: Uuid,
    workspace_key: &str,
    sealed: bool,
) -> Result<()> {
    let rows: Vec<RegistryRow> = sqlx::query_as(
        "WITH expected AS (
             SELECT DISTINCT issuer COLLATE \"C\" AS issuer, subject COLLATE \"C\" AS subject, 'external_identity'::text AS origin, wid
             FROM control.external_identities WHERE user_id='local-owner'
             UNION ALL
             SELECT issuer COLLATE \"C\" AS issuer, subject COLLATE \"C\" AS subject, 'legacy_identity'::text, wid
             FROM control.identity WHERE target_wid=$1 AND revoked_at IS NULL
         )
         SELECT issuer, subject, origin, wid, e.wid IS NOT NULL, r.wid IS NOT NULL
         FROM expected e FULL JOIN control.signup_subject_registry r USING (issuer,subject,origin,wid)
         LIMIT 3",
    ).bind(app).fetch_all(&mut *conn).await?;
    validate_forward_registry(rows, edge, workspace_key, sealed)
}

fn validate_forward_registry(
    rows: Vec<RegistryRow>,
    edge: Uuid,
    workspace_key: &str,
    sealed: bool,
) -> Result<()> {
    let mut origins = BTreeSet::new();
    if rows.len() > 2 || (sealed && rows.len() != 2) {
        return Err(Error::Integrity);
    }
    for (issuer, subject, origin, wid, source, registered) in rows {
        if !matches!(origin.as_str(), "legacy_identity" | "external_identity")
            || !origins.insert(origin)
            || !source
            || !registered
            || wid != edge
            || issuer != core_domain::site::config::ISSUER
            || crate::forward::progress::derive_workspace_key(&issuer, &subject).as_deref()
                != Ok(workspace_key)
        {
            return Err(Error::Integrity);
        }
    }
    Ok(())
}

async fn check_business_principals_and_triggers(
    tx: &mut PgConnection,
    edge_wid: Uuid,
    app_wid: Uuid,
) -> Result<()> {
    let principals_ok: bool = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM control.principal) = 5
            AND (SELECT count(DISTINCT login) FROM control.principal) = 5
            AND NOT EXISTS (SELECT 1 FROM control.principal WHERE login::text = session_user::text)
            AND (SELECT count(*) FROM control.principal p
                 JOIN pg_catalog.pg_roles r ON r.oid = p.role_oid AND r.rolname = p.login
                 WHERE p.wid = $1 AND p.purpose = 'edge'
                   AND r.rolcanlogin
                   AND NOT (r.rolsuper OR r.rolbypassrls OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication)
                   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_auth_members m WHERE m.member = r.oid)) = 1
            AND (SELECT count(*) FROM control.principal p
                 JOIN pg_catalog.pg_roles r ON r.oid = p.role_oid AND r.rolname = p.login
                 WHERE p.wid = $1 AND p.purpose = 'import'
                   AND NOT (r.rolsuper OR r.rolbypassrls OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication)
                   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_auth_members m WHERE m.member = r.oid)) = 1
            AND (SELECT count(*) FROM control.principal p
                 JOIN pg_catalog.pg_roles r ON r.oid = p.role_oid AND r.rolname = p.login
                 WHERE p.wid = $2 AND p.purpose = 'runtime'
                   AND r.rolcanlogin
                   AND NOT (r.rolsuper OR r.rolbypassrls OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication)
                   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_auth_members m WHERE m.member = r.oid)) = 1
            AND (SELECT count(*) FROM control.principal p
                 JOIN pg_catalog.pg_roles r ON r.oid = p.role_oid AND r.rolname = p.login
                 WHERE p.wid = $2 AND p.purpose = 'shadow'
                   AND r.rolcanlogin
                   AND NOT (r.rolsuper OR r.rolbypassrls OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication)
                   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_auth_members m WHERE m.member = r.oid)) = 1
            AND (SELECT count(*) FROM control.principal p
                 JOIN pg_catalog.pg_roles r ON r.oid = p.role_oid AND r.rolname = p.login
                 WHERE p.wid = $2 AND p.purpose = 'import'
                   AND NOT (r.rolsuper OR r.rolbypassrls OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication)
                   AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_auth_members m WHERE m.member = r.oid)) = 1",
    )
    .bind(edge_wid)
    .bind(app_wid)
    .fetch_one(&mut *tx)
    .await?;
    if !principals_ok {
        return Err(Error::Database);
    }

    let triggers_ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pg_catalog.pg_trigger
                       WHERE tgname = 'retire_site_import' AND tgenabled = 'O'
                         AND tgrelid = 'control.import_batch'::regclass)
            AND EXISTS(SELECT 1 FROM pg_catalog.pg_trigger
                       WHERE tgname = 'guard_authority_activation' AND tgenabled = 'O'
                         AND tgrelid = 'control.authority'::regclass)",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !triggers_ok {
        return Err(Error::Integrity);
    }
    Ok(())
}

/// Validates a business PostgreSQL controller connection across post-provision
/// stages (`require_pre_freeze_empty = false`, allowing populated/sealed batches
/// and `IMPORTING`/`SHADOW`/`RUST_ACTIVE` phases for the exact cut) OR as a
/// strict pre-freeze empty-target check (`require_pre_freeze_empty = true`).
pub(super) async fn verify_business_controller(
    pool: &PgPool,
    spec: &BusinessTargetCheck<'_>,
    require_pre_freeze_empty: bool,
) -> Result<()> {
    if spec.edge_wid.is_nil()
        || spec.app_wid.is_nil()
        || spec.shadow_wid.is_nil()
        || spec.cut_id.is_nil()
        || spec.cut_epoch <= 0
        || spec.edge_wid == spec.app_wid
        || spec.edge_wid == spec.shadow_wid
        || spec.app_wid == spec.shadow_wid
        || !name(spec.database)
        || !name(spec.controller_role)
        || spec.pg_system_id == 0
        || !(1..=i64::from(u32::MAX)).contains(&spec.database_oid)
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    verify_control_role(&mut tx).await?;
    sqlx::query("SET LOCAL row_security=off")
        .execute(&mut *tx)
        .await?;

    let (system, oid, dbname, local_peer, same_user, session_role, not_recovery): (
        i64,
        i64,
        String,
        bool,
        bool,
        String,
        bool,
    ) = sqlx::query_as(
        "SELECT system_identifier,
                oid::bigint,
                current_database()::text,
                inet_server_addr() IS NULL,
                session_user = current_user,
                session_user::text,
                NOT pg_is_in_recovery()
         FROM pg_catalog.pg_control_system(), pg_catalog.pg_database
         WHERE datname = current_database()",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !local_peer
        || !same_user
        || !not_recovery
        || session_role != spec.controller_role
        || dbname != spec.database
        || system != spec.pg_system_id
        || oid != spec.database_oid
    {
        return Err(Error::Integrity);
    }
    if spec.shadow_database_oid == Some(oid)
        || dbname.starts_with("nex_forward_")
        || dbname.starts_with("test_canary_")
        || RESERVED_FINALIZE_DBS.contains(&dbname.as_str())
    {
        return Err(Error::BatchConflict);
    }

    // Refuse any shadow DB or multi-user canary/signup DB.
    for forbidden in [
        "control.forward_pin",
        "control.forward_stream",
        "control.forward_block",
        "control.forward_receipt",
        "control.signup_slot",
    ] {
        if table_has_rows(&mut tx, forbidden).await? {
            return Err(Error::BatchConflict);
        }
    }

    // Shadow wid must never appear in the target business database.
    let shadow_present: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM control.workspace WHERE wid=$1)
             OR EXISTS(SELECT 1 FROM control.authority WHERE wid=$1)
             OR EXISTS(SELECT 1 FROM control.principal WHERE wid=$1)",
    )
    .bind(spec.shadow_wid)
    .fetch_one(&mut *tx)
    .await?;
    if shadow_present {
        return Err(Error::BatchConflict);
    }

    check_no_unrelated_relations(&mut tx).await?;

    // Target business DB must contain strictly the single target account + edge.
    let exact_workspaces: bool = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM control.workspace) = 2
            AND EXISTS(SELECT 1 FROM control.workspace e
                       JOIN control.workspace m ON m.wid=$2
                       WHERE e.wid=$1 AND e.legacy_key='edge' AND e.status='active'
                         AND m.legacy_key=$3 AND m.status='active'
                         AND e.public_core_id = m.public_core_id)",
    )
    .bind(spec.edge_wid)
    .bind(spec.app_wid)
    .bind(spec.workspace_key)
    .fetch_one(&mut *tx)
    .await?;
    if !exact_workspaces {
        return Err(Error::Integrity);
    }

    check_business_principals_and_triggers(&mut tx, spec.edge_wid, spec.app_wid).await?;

    let phases: Vec<(Uuid, String, bool, bool)> = sqlx::query_as(
        "SELECT wid, phase, cut_id=$1 AND cut_epoch=$2,
                epoch=0 AND first_write_at IS NULL AND owner_boot IS NULL
         FROM control.authority",
    )
    .bind(spec.cut_id)
    .bind(spec.cut_epoch)
    .fetch_all(&mut *tx)
    .await?;
    if phases.len() != 2
        || ![spec.edge_wid, spec.app_wid]
            .iter()
            .all(|id| phases.iter().any(|row| row.0 == *id))
    {
        return Err(Error::Integrity);
    }
    for (_, phase, matches_cut, unused) in &phases {
        if !*matches_cut {
            return Err(Error::BatchConflict);
        }
        if require_pre_freeze_empty {
            if !*unused || phase != "IMPORTING" {
                return Err(Error::BatchConflict);
            }
        } else if !matches!(phase.as_str(), "IMPORTING" | "SHADOW" | "RUST_ACTIVE") {
            return Err(Error::BatchConflict);
        }
    }

    let batch_rows: Vec<(Uuid, Uuid, String, bool)> = sqlx::query_as(
        "SELECT wid, batch_id, state, cut_id=$1 AND cut_epoch=$2 FROM control.import_batch",
    )
    .bind(spec.cut_id)
    .bind(spec.cut_epoch)
    .fetch_all(&mut *tx)
    .await?;

    if require_pre_freeze_empty {
        if !batch_rows.is_empty() {
            return Err(if batch_rows.iter().any(|(_, _, s, _)| s == "sealed") {
                Error::AlreadySealed
            } else {
                Error::BatchConflict
            });
        }
        for empty_table in [
            "control.signup_subject_registry",
            "control.lease",
            "control.import_chunk",
            "control.import_watermark",
        ] {
            if table_has_rows(&mut tx, empty_table).await? {
                return Err(Error::BatchConflict);
            }
        }
        empty_outside(&mut tx, &[], spec.app_wid).await?;
    } else {
        let sealed = batch_rows
            .iter()
            .any(|(wid, _, state, _)| *wid == spec.edge_wid && state == "sealed");
        check_forward_registry(
            &mut tx,
            spec.edge_wid,
            spec.app_wid,
            spec.workspace_key,
            sealed,
        )
        .await?;
        let mut seen = BTreeSet::new();
        for (wid, batch_id, state, same_cut) in batch_rows {
            if !same_cut {
                return Err(Error::NewDatabaseRequired);
            }
            if batch_id.is_nil()
                || (wid != spec.edge_wid && wid != spec.app_wid)
                || !seen.insert(wid)
                || !matches!(state.as_str(), "loading" | "sealed")
            {
                return Err(Error::BatchConflict);
            }
        }
    }

    tx.commit().await?;
    Ok(())
}

/// Strictly validates a fresh, non-shadow, unactivated single-account target
/// PostgreSQL database for forward finalization (D2) inside a single
/// `REPEATABLE READ READ ONLY` controller transaction.
#[allow(clippy::too_many_arguments)]
pub(super) async fn check_forward_finalize(
    pool: &PgPool,
    r: &Request,
    action: Action,
    accounts: &BTreeMap<Uuid, String>,
    shadow_wid: Uuid,
    shadow_database_oid: Option<i64>,
    workspace_key: &str,
    mode: ForwardCheckMode,
) -> Result<Batch> {
    if !matches!(action, Action::Public | Action::Primary)
        || shadow_wid.is_nil()
        || shadow_wid == r.edge
        || shadow_wid == r.wid
        || r.edge == r.wid
        || !r.accounts.is_empty()
    {
        return Err(Error::Invalid);
    }
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    verify_control_role(&mut tx).await?;
    sqlx::query("SET LOCAL row_security=off")
        .execute(&mut *tx)
        .await?;

    let (system, oid, dbname, local_peer): (i64, i64, String, bool) = sqlx::query_as(
        "SELECT system_identifier, oid::bigint, current_database()::text, inet_server_addr() IS NULL
         FROM pg_catalog.pg_control_system(), pg_catalog.pg_database
         WHERE datname = current_database()",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !local_peer || system != r.pg_system_id || oid != r.database_oid {
        return Err(Error::Integrity);
    }
    if shadow_database_oid == Some(oid)
        || dbname.starts_with("nex_forward_")
        || dbname.starts_with("test_canary_")
        || RESERVED_FINALIZE_DBS.contains(&dbname.as_str())
    {
        return Err(Error::BatchConflict);
    }

    // Refuse any shadow DB, active lease, or multi-user canary/signup DB.
    for forbidden in [
        "control.forward_pin",
        "control.forward_stream",
        "control.forward_block",
        "control.forward_receipt",
        "control.lease",
        "control.signup_slot",
    ] {
        if table_has_rows(&mut tx, forbidden).await? {
            return Err(Error::BatchConflict);
        }
    }

    // Shadow wid must never appear in the target business database.
    let shadow_present: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM control.workspace WHERE wid=$1)
             OR EXISTS(SELECT 1 FROM control.authority WHERE wid=$1)
             OR EXISTS(SELECT 1 FROM control.principal WHERE wid=$1)",
    )
    .bind(shadow_wid)
    .fetch_one(&mut *tx)
    .await?;
    if shadow_present {
        return Err(Error::BatchConflict);
    }

    // Target business DB must contain strictly the single target account + edge.
    let exact_workspaces: bool = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM control.workspace) = 2
            AND EXISTS(SELECT 1 FROM control.workspace WHERE wid=$1 AND legacy_key='edge' AND status='active')
            AND EXISTS(SELECT 1 FROM control.workspace WHERE wid=$2 AND legacy_key=$3 AND status='active')",
    )
    .bind(r.edge)
    .bind(r.wid)
    .bind(workspace_key)
    .fetch_one(&mut *tx)
    .await?;
    if !exact_workspaces {
        return Err(Error::Integrity);
    }

    check_business_principals_and_triggers(&mut tx, r.edge, r.wid).await?;

    if accounts.len() != 1 || accounts.get(&r.wid).map(String::as_str) != Some(workspace_key) {
        return Err(Error::Integrity);
    }

    let target = r.target(action);
    let mut batch = Batch::Empty;
    let mut allowed = Vec::new();
    let mut public_sealed = false;
    let mut primary_sealed = false;
    let rows: Vec<(Uuid, Uuid, String, String, String, bool)> = sqlx::query_as(
        "SELECT wid,batch_id,state,encode(snapshot,'hex'),mapping,cut_id=$1 AND cut_epoch=$2
         FROM control.import_batch",
    )
    .bind(r.cut_id)
    .bind(r.cut_epoch)
    .fetch_all(&mut *tx)
    .await?;
    for (wid, id, state, digest, version, same_cut) in rows {
        if !same_cut {
            return Err(Error::NewDatabaseRequired);
        }
        if id.is_nil() || allowed.contains(&wid) {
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
        if scope == Action::Primary {
            primary_sealed = state == "sealed";
        }
        if wid == target {
            if action == Action::Public && r.source_hash.as_ref() != Some(&digest) {
                return Err(Error::BatchConflict);
            }
            batch = match state.as_str() {
                "loading" => Batch::Loading(id, digest),
                "sealed" => Batch::Sealed(id, digest),
                _ => return Err(Error::BatchConflict),
            };
        }
    }

    check_forward_registry(&mut tx, r.edge, r.wid, workspace_key, public_sealed).await?;
    match mode {
        ForwardCheckMode::MaterializePublicOrResumeSealed => {
            if action != Action::Public {
                return Err(Error::BatchConflict);
            }
            if primary_sealed {
                return Err(Error::AlreadySealed);
            }
            if !public_sealed && allowed.contains(&r.wid) {
                return Err(Error::BatchConflict);
            }
        }
        ForwardCheckMode::MaterializePrimary => {
            if action != Action::Primary || !public_sealed {
                return Err(Error::BatchConflict);
            }
            if primary_sealed {
                return Err(Error::AlreadySealed);
            }
        }
        ForwardCheckMode::ReadSealedPublic => {
            if action != Action::Public || !public_sealed || primary_sealed {
                return Err(Error::Integrity);
            }
        }
        ForwardCheckMode::ReadSealedBoth => {
            if !public_sealed || !primary_sealed {
                return Err(Error::Integrity);
            }
        }
    }

    inventory(&mut tx, r, action, public_sealed).await?;

    // Both G and W must remain strictly unactivated in `IMPORTING` (epoch=0,
    // first_write_at IS NULL, owner_boot IS NULL) matching exact cut_id/cut_epoch.
    let phases: Vec<(Uuid, String, bool, bool)> = sqlx::query_as(
        "SELECT wid, phase, cut_id=$1 AND cut_epoch=$2,
                epoch=0 AND first_write_at IS NULL AND owner_boot IS NULL
         FROM control.authority",
    )
    .bind(r.cut_id)
    .bind(r.cut_epoch)
    .fetch_all(&mut *tx)
    .await?;
    if phases.len() != 2
        || ![r.edge, r.wid]
            .iter()
            .all(|id| phases.iter().any(|row| row.0 == *id))
    {
        return Err(Error::Integrity);
    }
    for (_, phase, matches_cut, unused) in phases {
        if !matches_cut || !unused || phase != "IMPORTING" {
            return Err(Error::BatchConflict);
        }
    }

    empty_outside(&mut tx, &allowed, r.wid).await?;
    tx.commit().await?;
    Ok(batch)
}

#[cfg(test)]
mod forward_registry_tests {
    use super::*;
    use core_domain::site::config::ISSUER;

    #[test]
    fn only_the_imported_account_can_populate_the_registry() {
        let edge = Uuid::new_v4();
        let key = crate::forward::progress::derive_workspace_key(ISSUER, "owner").unwrap();
        let row = |subject: &str, origin: &str| {
            (
                ISSUER.to_string(),
                subject.to_owned(),
                origin.to_owned(),
                edge,
                true,
                true,
            )
        };
        let external = row("owner", "external_identity");
        let legacy = row("owner", "legacy_identity");
        let check = |rows, sealed| validate_forward_registry(rows, edge, &key, sealed).is_ok();
        assert!(check(vec![external.clone()], false));
        assert!(!check(vec![external.clone()], true));
        assert!(check(vec![external.clone(), legacy.clone()], true));
        let mut unregistered = legacy.clone();
        unregistered.5 = false;
        for wrong in [
            unregistered,
            external.clone(),
            row("owner", "signup_slot"),
            row("other", "legacy_identity"),
        ] {
            assert!(!check(vec![external.clone(), wrong], true));
        }
    }
}

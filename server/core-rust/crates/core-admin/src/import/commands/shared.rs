//! Single-account primary (`app_wid`) import, read-only verification, and
//! authority activation against a shared multi-workspace PostgreSQL database.
//!
//! Strictly separate from first-cut `database::check` / `role_check.sql` /
//! `verify_business_controller`: never weakens single-DB guards and never
//! inspects, blocks, or mutates other live workspaces (`edge` or already-cut
//! accounts) sharing the same PostgreSQL database.

use super::{
    Action, Batch, CHUNK, Cut, Inputs, Layout, Prepared, Progress, Registry, Request,
    contract::{self, Cluster},
    forward::SealedScopeProof,
    preparation, receipts,
};
use crate::import::{Error, Mapping, Plan, Result, preflight, source, target};
use sqlx::{
    Connection, PgConnection, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

const RESERVED_SHARED_DBS: &[&str] = &[
    "postgres",
    "template0",
    "template1",
    "nex_core",
    "nex_drill",
];

const FORBIDDEN_SHARED_TABLES: &[&str] = &[
    "control.forward_pin",
    "control.forward_stream",
    "control.forward_block",
    "control.forward_receipt",
    "control.signup_slot",
];

#[derive(Clone)]
pub(crate) struct SharedCluster {
    pub socket: PathBuf,
    pub port: u16,
    pub database: String,
    pub role: String,
}

#[derive(Clone)]
pub(crate) struct SharedCut {
    pub root: PathBuf,
    pub batch_root: PathBuf,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub app_wid: Uuid,
    pub workspace_key: String,
    pub derived_key: bool,
    pub issuer: String,
    pub release: String,
    pub pg_system_id: i64,
    pub database_oid: i64,
    pub shadow_database_oid: Option<i64>,
    pub snapshot: String,
    pub primary_source_hash: String,
    pub vault_root_key_path: PathBuf,
    pub shared_feishu_app_id: Option<String>,
    pub cluster: SharedCluster,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SharedCheckMode {
    Import,
    Verify,
    Activate,
}

pub(crate) struct SharedTargetCheck<'a> {
    pub database: &'a str,
    pub database_oid: i64,
    pub pg_system_id: i64,
    pub controller_role: &'a str,
    pub app_wid: Uuid,
    pub workspace_key: &'a str,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub shadow_database_oid: Option<i64>,
    pub expected_mapping: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SharedControllerSnapshot {
    pub(super) batch: Batch,
    pub authority_phase: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SharedImportRoleInfo {
    pub role: String,
    pub retired: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SharedVerifyOutcome {
    pub proof: SealedScopeProof,
    pub authority_phase: String,
    pub import_role: String,
    pub import_role_retired: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SharedActivateOutcome {
    pub proof: SealedScopeProof,
    pub authority_phase: String,
    pub import_role: String,
    pub import_role_retired: bool,
    pub shared_runtime_role: String,
}

pub(crate) fn valid_pg_ident(s: &str) -> bool {
    !s.is_empty() && s.len() <= 63 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub(crate) fn is_forbidden_shared_database(name: &str) -> bool {
    name.starts_with("nex_forward_")
        || name.starts_with("test_canary_")
        || RESERVED_SHARED_DBS.contains(&name)
}

pub(crate) fn source_pair_digest(paths: &[PathBuf; 2]) -> Result<(String, [String; 2])> {
    contract::source_digest(paths)
}

#[cfg(test)]
pub(crate) fn primary_targets(registry: &Registry) -> Result<Vec<String>> {
    Ok(registry.primary.all_targets()?.into_iter().collect())
}

fn reject_pg_env() -> Result<()> {
    if std::env::vars_os().any(|(k, _)| k.to_string_lossy().to_ascii_uppercase().starts_with("PG"))
    {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn check_unix_peer_socket(socket_dir: &Path, port: u16) -> Result<()> {
    if !cfg!(unix) || port == 0 || !socket_dir.is_absolute() {
        return Err(Error::Invalid);
    }
    for ancestor in socket_dir.ancestors() {
        let meta = std::fs::symlink_metadata(ancestor).map_err(|_| Error::Source)?;
        if meta.file_type().is_symlink() {
            return Err(Error::Source);
        }
    }
    let dir_meta = std::fs::symlink_metadata(socket_dir).map_err(|_| Error::Source)?;
    if !dir_meta.is_dir() {
        return Err(Error::Source);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        if dir_meta.mode() & 0o022 != 0 {
            return Err(Error::Source);
        }
        let sock_meta = std::fs::symlink_metadata(socket_dir.join(format!(".s.PGSQL.{port}")))
            .map_err(|_| Error::Source)?;
        if !sock_meta.file_type().is_socket() || dir_meta.uid() != sock_meta.uid() {
            return Err(Error::Source);
        }
    }
    Ok(())
}

async fn open_shared_peer_pool(cluster: &Cluster, role: &str, database_oid: i64) -> Result<PgPool> {
    if !valid_pg_ident(role)
        || !valid_pg_ident(&cluster.database)
        || !cluster.socket.is_absolute()
        || cluster.port == 0
    {
        return Err(Error::Invalid);
    }
    check_unix_peer_socket(&cluster.socket, cluster.port)?;
    let options = PgConnectOptions::new()
        .socket(&cluster.socket)
        .port(cluster.port)
        .username(role)
        .database(&cluster.database)
        .options([("lock_timeout", "2000"), ("statement_timeout", "300000")]);
    Ok(PgPoolOptions::new()
        .after_connect(move |conn, _| {
            Box::pin(async move {
                let oid: i64 = sqlx::query_scalar(
                    "SELECT oid::bigint FROM pg_catalog.pg_database WHERE datname = current_database()",
                )
                .fetch_one(&mut *conn)
                .await?;
                if oid != database_oid {
                    return Err(sqlx::Error::Protocol("unexpected target database".into()));
                }
                Ok(())
            })
        })
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(options)
        .await?)
}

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

async fn check_no_unrelated_relations(conn: &mut PgConnection) -> Result<()> {
    let unrelated: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM pg_catalog.pg_class c
            JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'
              AND c.relpersistence <> 't' AND c.relkind IN ('r','p','m','f')
              AND (n.nspname NOT IN ('app','control') OR c.relkind IN ('m','f'))
              AND NOT (n.nspname = 'public' AND c.relname = '_sqlx_migrations' AND c.relkind = 'r'))",
    )
    .fetch_one(&mut *conn)
    .await?;
    if unrelated {
        return Err(Error::BatchConflict);
    }
    Ok(())
}

/// Checks that the connected controller role has strictly the read-only +
/// authority/lease control grants expected on a shared PostgreSQL database,
/// without relying on the 2-workspace `role_check.sql`.
pub(crate) async fn verify_shared_controller_role(
    conn: &mut PgConnection,
    expected_role: &str,
) -> Result<()> {
    if !valid_pg_ident(expected_role) {
        return Err(Error::Invalid);
    }
    let ok: bool = sqlx::query_scalar(
        "WITH objects AS MATERIALIZED (
            SELECT c.oid, c.relkind, n.nspname
            FROM pg_catalog.pg_class c
            JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname IN ('app', 'control', 'public')
        ),
        me AS (
            SELECT r.oid, r.rolname, r.rolcanlogin, r.rolbypassrls,
                   r.rolsuper OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication
                       OR r.rolconfig IS NOT NULL AS privileged
            FROM pg_catalog.pg_roles r
            WHERE r.rolname = current_user
        )
        SELECT session_user = current_user
          AND session_user::text = $1
          AND NOT pg_is_in_recovery()
          AND EXISTS (
            SELECT 1 FROM me r
            WHERE r.rolcanlogin
              AND r.rolbypassrls
              AND NOT r.privileged
              AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_db_role_setting WHERE setrole = r.oid)
              AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_database WHERE datdba = r.oid)
              AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_proc WHERE proowner = r.oid)
              AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_class WHERE relowner = r.oid)
              AND NOT EXISTS (
                SELECT 1 FROM pg_catalog.pg_namespace n
                WHERE n.nspowner = r.oid OR has_schema_privilege(r.oid, n.oid, 'CREATE')
              )
              AND NOT EXISTS (
                SELECT 1 FROM pg_catalog.pg_auth_members m
                WHERE m.member = r.oid
                  AND (m.roleid <> 'pg_signal_backend'::regrole OR m.admin_option)
              )
              AND NOT EXISTS (
                SELECT 1 FROM control.principal p WHERE p.login = r.rolname OR p.role_oid = r.oid
              )
              AND NOT EXISTS (
                SELECT 1 FROM control.shared_principal sp
                WHERE sp.login = r.rolname OR sp.role_oid = r.oid
              )
              AND has_database_privilege(r.oid, current_database(), 'CONNECT')
              AND NOT has_database_privilege(r.oid, current_database(), 'CREATE')
              AND has_schema_privilege(r.oid, 'app', 'USAGE')
              AND has_schema_privilege(r.oid, 'control', 'USAGE')
              AND has_function_privilege(r.oid, 'pg_catalog.pg_control_system()', 'EXECUTE')
              AND NOT has_function_privilege(r.oid, 'app.memory_source_hash(text)', 'EXECUTE')
              AND NOT EXISTS (
                SELECT 1 FROM objects o
                WHERE o.relkind IN ('r','p','v','f','m') AND (
                  has_table_privilege(r.oid, o.oid, 'TRUNCATE,TRIGGER')
                  OR has_any_column_privilege(r.oid, o.oid, 'INSERT')
                  OR (o.oid <> 'control.lease'::regclass
                      AND has_table_privilege(r.oid, o.oid, 'DELETE'))
                  OR (o.oid <> 'control.authority'::regclass
                      AND has_any_column_privilege(r.oid, o.oid, 'UPDATE'))
                )
              )
              AND NOT EXISTS (
                SELECT 1 FROM objects o
                WHERE o.relkind = 'S' AND has_sequence_privilege(r.oid, o.oid, 'USAGE,UPDATE')
              )
              AND NOT EXISTS (
                SELECT 1 FROM pg_catalog.pg_attribute a
                WHERE a.attrelid = 'control.authority'::regclass
                  AND a.attnum > 0 AND NOT a.attisdropped
                  AND has_column_privilege(r.oid, a.attrelid, a.attnum, 'UPDATE')
                      AND a.attname NOT IN ('phase', 'cut_id', 'cut_epoch', 'owner_boot')
              )
              AND NOT EXISTS (
                SELECT 1 FROM objects o
                WHERE o.nspname IN ('app', 'control') AND (
                  (o.relkind = 'S' AND NOT has_sequence_privilege(r.oid, o.oid, 'SELECT'))
                  OR (o.relkind IN ('r','p','v','f','m')
                      AND NOT has_table_privilege(r.oid, o.oid, 'SELECT'))
                )
              )
          )",
    )
    .bind(expected_role)
    .fetch_one(&mut *conn)
    .await?;
    if !ok {
        return Err(Error::Database);
    }
    super::database::verify_memory_schema(conn).await
}

/// Verifies that `app_wid` has ZERO rows across every `app.*` table plus
/// `control.import_chunk` and `control.import_watermark`, without checking or
/// blocking any other `wid`'s live rows in the same shared database.
pub(crate) async fn empty_for_wid(conn: &mut PgConnection, app_wid: Uuid) -> Result<()> {
    if app_wid.is_nil() {
        return Err(Error::Invalid);
    }
    let app_tables: Vec<(String, bool)> = sqlx::query_as(
        "SELECT format('%I.%I', n.nspname, c.relname),
                EXISTS(
                    SELECT 1 FROM pg_catalog.pg_attribute a
                    WHERE a.attrelid = c.oid
                      AND a.attname = 'wid'
                      AND NOT a.attisdropped
                )
         FROM pg_catalog.pg_class c
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'app'
           AND c.relkind IN ('r', 'p')
           AND NOT c.relispartition
         ORDER BY c.relname",
    )
    .fetch_all(&mut *conn)
    .await?;
    if app_tables.is_empty() {
        return Err(Error::Database);
    }
    if app_tables.iter().any(|(_, has_wid)| !*has_wid) {
        return Err(Error::Integrity);
    }
    let mut tables: Vec<String> = app_tables.into_iter().map(|(t, _)| t).collect();
    tables.push("control.import_chunk".to_owned());
    tables.push("control.import_watermark".to_owned());
    for group in tables.chunks(32) {
        let checks = group
            .iter()
            .map(|table| format!("EXISTS(SELECT 1 FROM {table} WHERE wid = $1)"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let sql = format!("SELECT {checks}");
        let non_empty: bool = sqlx::query_scalar(&sql)
            .bind(app_wid)
            .fetch_one(&mut *conn)
            .await?;
        if non_empty {
            return Err(Error::BatchConflict);
        }
    }
    Ok(())
}

/// Validates a shared multi-workspace PostgreSQL database through the
/// controller connection inside a `REPEATABLE READ READ ONLY` transaction with
/// `SET LOCAL row_security=off`.
pub(crate) async fn verify_shared_target_controller(
    pool: &PgPool,
    spec: &SharedTargetCheck<'_>,
    mode: SharedCheckMode,
) -> Result<SharedControllerSnapshot> {
    verify_shared_target_controller_inner(pool, spec, mode, true).await
}

pub(crate) async fn verify_shared_target_controller_inner(
    pool: &PgPool,
    spec: &SharedTargetCheck<'_>,
    mode: SharedCheckMode,
    require_local_peer: bool,
) -> Result<SharedControllerSnapshot> {
    if spec.app_wid.is_nil()
        || spec.cut_id.is_nil()
        || spec.cut_epoch <= 0
        || spec.workspace_key.is_empty()
        || spec.workspace_key == "edge"
        || !valid_pg_ident(spec.database)
        || !valid_pg_ident(spec.controller_role)
        || spec.pg_system_id == 0
        || !(1..=i64::from(u32::MAX)).contains(&spec.database_oid)
        || is_forbidden_shared_database(spec.database)
    {
        return Err(Error::Invalid);
    }

    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    verify_shared_controller_role(&mut tx, spec.controller_role).await?;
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
    if (require_local_peer && !local_peer)
        || !same_user
        || !not_recovery
        || session_role != spec.controller_role
        || dbname != spec.database
        || system != spec.pg_system_id
        || oid != spec.database_oid
    {
        return Err(Error::Integrity);
    }
    if spec.shadow_database_oid == Some(oid) || is_forbidden_shared_database(&dbname) {
        return Err(Error::BatchConflict);
    }

    for forbidden in FORBIDDEN_SHARED_TABLES {
        if table_has_rows(&mut tx, forbidden).await? {
            return Err(Error::BatchConflict);
        }
    }

    check_no_unrelated_relations(&mut tx).await?;

    // Target workspace must exist, be active, match workspace_key, and never be 'edge'.
    // Other online workspaces (including 'edge') are allowed to coexist.
    let workspace_ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM control.workspace
            WHERE wid = $1
              AND status = 'active'
              AND legacy_key = $2
              AND legacy_key <> 'edge'
        )",
    )
    .bind(spec.app_wid)
    .bind(spec.workspace_key)
    .fetch_one(&mut *tx)
    .await?;
    if !workspace_ok {
        return Err(Error::Integrity);
    }

    // Activation guard trigger must be enabled on control.authority.
    let guard_ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM pg_catalog.pg_trigger
            WHERE tgname = 'guard_authority_activation'
              AND tgenabled = 'O'
              AND tgrelid = 'control.authority'::regclass
        )",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !guard_ok {
        return Err(Error::Integrity);
    }

    // Fail-fast if the legacy 2-UUID hardcoded `retire_site_import` trigger is
    // still installed and does not recognize `app_wid`: otherwise `finish_batch`
    // would roll back with `unbound import` after importing all rows.
    if mode == SharedCheckMode::Import {
        let retire_defs: Vec<String> = sqlx::query_scalar(
            "SELECT pg_catalog.pg_get_functiondef(t.tgfoid)
             FROM pg_catalog.pg_trigger t
             WHERE t.tgrelid = 'control.import_batch'::regclass
               AND t.tgname = 'retire_site_import'
               AND NOT t.tgisinternal
               AND t.tgenabled <> 'D'",
        )
        .fetch_all(&mut *tx)
        .await?;
        let wid_str = spec.app_wid.to_string();
        for def in retire_defs {
            if def.contains("unbound import") && !def.contains(&wid_str) {
                eprintln!(
                    "shared-import refused: legacy hardcoded retire_site_import trigger rejects this workspace on seal"
                );
                return Err(Error::Database);
            }
        }
    }

    // Verify control.authority strictly for `wid = app_wid`.
    let authority: Option<(String, bool, bool)> = sqlx::query_as(
        "SELECT phase,
                cut_id = $2 AND cut_epoch = $3,
                epoch = 0 AND first_write_at IS NULL AND owner_boot IS NULL
         FROM control.authority
         WHERE wid = $1",
    )
    .bind(spec.app_wid)
    .bind(spec.cut_id)
    .bind(spec.cut_epoch)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((phase, matches_cut, unused)) = authority else {
        return Err(Error::Integrity);
    };
    if !matches_cut {
        return Err(Error::BatchConflict);
    }
    let has_app_lease: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM control.lease WHERE wid = $1)")
            .bind(spec.app_wid)
            .fetch_one(&mut *tx)
            .await?;

    match mode {
        SharedCheckMode::Import => {
            if phase != "IMPORTING" || !unused || has_app_lease {
                return Err(Error::BatchConflict);
            }
        }
        SharedCheckMode::Verify => {
            if !matches!(phase.as_str(), "IMPORTING" | "SHADOW" | "RUST_ACTIVE") {
                return Err(Error::BatchConflict);
            }
        }
        SharedCheckMode::Activate => {
            if !matches!(phase.as_str(), "IMPORTING" | "SHADOW" | "RUST_ACTIVE") {
                return Err(Error::BatchConflict);
            }
            if phase != "RUST_ACTIVE" && (!unused || has_app_lease) {
                return Err(Error::BatchConflict);
            }
        }
    }

    // Inspect control.import_batch strictly for `wid = app_wid`.
    let batch_rows: Vec<(Uuid, String, String, String, bool)> = sqlx::query_as(
        "SELECT batch_id, state, encode(snapshot, 'hex'), mapping,
                cut_id = $2 AND cut_epoch = $3
         FROM control.import_batch
         WHERE wid = $1",
    )
    .bind(spec.app_wid)
    .bind(spec.cut_id)
    .bind(spec.cut_epoch)
    .fetch_all(&mut *tx)
    .await?;

    if batch_rows.len() > 1 {
        return Err(Error::BatchConflict);
    }
    let batch = match batch_rows.into_iter().next() {
        None => Batch::Empty,
        Some((id, state, digest, mapping, same_cut)) => {
            if !same_cut {
                return Err(Error::NewDatabaseRequired);
            }
            if id.is_nil()
                || spec
                    .expected_mapping
                    .is_some_and(|expected| mapping != expected)
            {
                return Err(Error::BatchConflict);
            }
            match state.as_str() {
                "loading" => Batch::Loading(id, digest),
                "sealed" => Batch::Sealed(id, digest),
                _ => return Err(Error::BatchConflict),
            }
        }
    };

    match mode {
        SharedCheckMode::Import => match &batch {
            Batch::Empty => {
                empty_for_wid(&mut tx, spec.app_wid).await?;
            }
            Batch::Loading(..) => {}
            Batch::Sealed(..) => return Err(Error::AlreadySealed),
        },
        SharedCheckMode::Verify | SharedCheckMode::Activate => {
            if !matches!(batch, Batch::Sealed(..)) {
                return Err(Error::Integrity);
            }
            let stock_rows: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM app.stock_import_origin WHERE wid = $1)",
            )
            .bind(spec.app_wid)
            .fetch_one(&mut *tx)
            .await?;
            if stock_rows {
                return Err(Error::Integrity);
            }
        }
    }

    tx.commit().await?;
    Ok(SharedControllerSnapshot {
        batch,
        authority_phase: phase,
    })
}

/// Verifies from the controller connection that `app_wid` has exactly one
/// unprivileged, isolated `import` role in `control.principal` (never in
/// `control.shared_principal`) with strict `SELECT,INSERT` grants on primary
/// targets + `control.import_chunk`/`control.import_watermark`, zero
/// `UPDATE`/`DELETE`/`TRUNCATE`/`TRIGGER` privileges on any `app`/`control`
/// table, and zero `INSERT` privileges on `control.account_route` and
/// `control.account_sessions`.
pub(crate) async fn verify_shared_import_role_from_controller(
    conn: &mut PgConnection,
    app_wid: Uuid,
    controller_role: &str,
    primary_targets: &[String],
    expect_login_active: bool,
) -> Result<SharedImportRoleInfo> {
    if app_wid.is_nil() || primary_targets.is_empty() || !valid_pg_ident(controller_role) {
        return Err(Error::Invalid);
    }

    let rows: Vec<(String, bool, bool)> = sqlx::query_as(
        "SELECT p.login::text,
                r.rolcanlogin,
                has_database_privilege(r.oid, current_database(), 'CONNECT')
         FROM control.principal p
         JOIN pg_catalog.pg_roles r ON r.oid = p.role_oid AND r.rolname = p.login
         WHERE p.wid = $1 AND p.purpose = 'import'",
    )
    .bind(app_wid)
    .fetch_all(&mut *conn)
    .await?;

    let [(role, can_login, can_connect)] = rows.as_slice() else {
        return Err(Error::Database);
    };
    if role == controller_role {
        return Err(Error::Database);
    }
    let can_login = *can_login;
    let can_connect = *can_connect;

    if expect_login_active && (!can_login || !can_connect) {
        return Err(Error::Database);
    }

    let mut required_targets: Vec<String> = primary_targets.to_vec();
    required_targets.push("control.import_chunk".to_owned());
    required_targets.push("control.import_watermark".to_owned());

    // Exact set of control.* tables granted INSERT by `control.provision(..., 'import')`
    // (mirrors `database::verify_control_role` + `role_check.sql`). Every other
    // control.* table (workspace, authority, principal, shared_principal,
    // account_route, account_sessions, lease, import_batch, etc.) MUST reject INSERT.
    let registry = Registry::registered()?;
    let mut allowed_control_inserts: Vec<String> =
        registry.public.all_targets()?.into_iter().collect();
    allowed_control_inserts.extend(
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

    let role_ok: bool = sqlx::query_scalar(
        "WITH objects AS MATERIALIZED (
            SELECT c.oid, c.relkind, n.nspname
            FROM pg_catalog.pg_class c
            JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname IN ('app', 'control', 'public')
        ),
        required_functions AS (
            SELECT unnest(ARRAY[
                'control.allowed(uuid,text[])'::regprocedure,
                'control.check_read(uuid,bigint,uuid)'::regprocedure,
                'control.check_writer(uuid)'::regprocedure,
                'control.import_open(uuid)'::regprocedure,
                'control.start_batch(bytea,text)'::regprocedure,
                'control.bind_batch(uuid)'::regprocedure,
                'control.finish_batch(uuid)'::regprocedure,
                'control.attach_bot_scope()'::regprocedure,
                'app.current_wid()'::regprocedure,
                'app.importing(uuid)'::regprocedure
            ]) AS oid
        ),
        allowed_control_targets AS (
            SELECT t::regclass::oid AS oid FROM unnest($5::text[]) t
        ),
        actor AS (
            SELECT r.oid, r.rolname
            FROM control.principal p
            JOIN pg_catalog.pg_roles r ON r.oid = p.role_oid AND r.rolname = p.login
            WHERE p.wid = $1
              AND p.purpose = 'import'
              AND p.login::text = $2
              AND (SELECT count(*) FROM control.principal p2
                   WHERE p2.login = p.login OR p2.role_oid = p.role_oid) = 1
              AND NOT EXISTS (
                SELECT 1 FROM control.shared_principal sp
                WHERE sp.login = p.login OR sp.role_oid = p.role_oid
              )
              AND NOT (r.rolsuper OR r.rolbypassrls OR r.rolcreatedb
                       OR r.rolcreaterole OR r.rolreplication OR r.rolconfig IS NOT NULL)
              AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_db_role_setting WHERE setrole = r.oid)
              AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_database WHERE datdba = r.oid)
              AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_auth_members WHERE member = r.oid)
              AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_proc WHERE proowner = r.oid)
              AND NOT EXISTS (
                SELECT 1 FROM pg_catalog.pg_class
                WHERE relowner = r.oid AND relpersistence <> 't'
              )
              AND NOT EXISTS (
                SELECT 1 FROM pg_catalog.pg_namespace n
                WHERE n.nspowner = r.oid OR has_schema_privilege(r.oid, n.oid, 'CREATE')
              )
              AND NOT has_database_privilege(r.oid, current_database(), 'CREATE')
              AND has_schema_privilege(r.oid, 'app', 'USAGE')
              AND has_schema_privilege(r.oid, 'control', 'USAGE')
        )
        SELECT EXISTS (
            SELECT 1 FROM actor a
            WHERE (NOT $4 OR has_database_privilege(a.oid, current_database(), 'TEMP'))
              AND has_table_privilege(a.oid, 'control.bot_table_policy', 'SELECT')
              AND has_function_privilege(a.oid, 'app.memory_source_hash(text)', 'EXECUTE')
              AND NOT EXISTS (
                SELECT FROM pg_catalog.pg_partition_tree('app.assistant_memory_refs')
                WHERE has_any_column_privilege(a.oid, relid, 'INSERT')
              )
              AND (
                pg_catalog.to_regprocedure('app.session_metadata(text,jsonb)') IS NULL
                OR has_function_privilege(a.oid, 'app.session_metadata(text,jsonb)', 'EXECUTE')
              )
              AND (
                pg_catalog.to_regprocedure('app.library_retire_matters(uuid,text[],boolean)') IS NULL
                OR NOT has_function_privilege(a.oid, 'app.library_retire_matters(uuid,text[],boolean)', 'EXECUTE')
              )
              AND (
                pg_catalog.to_regprocedure('app.library_automatic_content(uuid,text)') IS NULL
                OR NOT has_function_privilege(a.oid, 'app.library_automatic_content(uuid,text)', 'EXECUTE')
              )
              AND (
                pg_catalog.to_regprocedure('app.chat_group_execution(text)') IS NULL
                OR NOT has_function_privilege(a.oid, 'app.chat_group_execution(text)', 'EXECUTE')
              )
              AND NOT EXISTS (
                SELECT 1 FROM required_functions f
                WHERE NOT has_function_privilege(a.oid, f.oid, 'EXECUTE')
              )
              AND NOT EXISTS (
                SELECT 1 FROM unnest($3::text[]) t
                WHERE NOT has_table_privilege(a.oid, t::regclass, 'SELECT')
                   OR NOT has_table_privilege(a.oid, t::regclass, 'INSERT')
              )
              AND NOT EXISTS (
                SELECT 1 FROM objects o
                WHERE (o.relkind = 'S' AND has_sequence_privilege(a.oid, o.oid, 'USAGE,UPDATE'))
                   OR (o.relkind IN ('r','p','v','f','m') AND (
                        has_table_privilege(a.oid, o.oid, 'UPDATE,DELETE,TRUNCATE,TRIGGER')
                        OR has_any_column_privilege(a.oid, o.oid, 'UPDATE')
                        OR (
                            o.nspname <> 'app'
                            AND o.oid NOT IN (SELECT oid FROM allowed_control_targets)
                            AND has_any_column_privilege(a.oid, o.oid, 'INSERT')
                        )
                      ))
              )
              AND NOT EXISTS (
                SELECT 1 FROM pg_catalog.pg_proc p
                WHERE p.pronamespace = 'control'::regnamespace
                  AND has_function_privilege(a.oid, p.oid, 'EXECUTE')
                  AND p.oid NOT IN (SELECT oid FROM required_functions)
              )
              AND (
                pg_catalog.to_regclass('control.account_route') IS NULL
                OR NOT has_any_column_privilege(a.oid, 'control.account_route'::regclass, 'INSERT')
              )
              AND (
                pg_catalog.to_regclass('control.account_sessions') IS NULL
                OR NOT has_any_column_privilege(a.oid, 'control.account_sessions'::regclass, 'INSERT')
              )
        )",
    )
    .bind(app_wid)
    .bind(role)
    .bind(&required_targets)
    .bind(expect_login_active)
    .bind(&allowed_control_inserts)
    .fetch_one(&mut *conn)
    .await?;

    if !role_ok {
        return Err(Error::Database);
    }

    // After sealing (verify / activate), confirm from the controller's own
    // read-only catalog/table grants (controller does NOT have EXECUTE on
    // `control.import_open`) that `app_wid` has a sealed batch and no active
    // `loading` batch.
    if !expect_login_active {
        let import_still_open: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM control.import_batch WHERE wid = $1 AND state = 'loading')
                OR NOT EXISTS(SELECT 1 FROM control.import_batch WHERE wid = $1 AND state = 'sealed')",
        )
        .bind(app_wid)
        .fetch_one(&mut *conn)
        .await?;
        if import_still_open {
            return Err(Error::Integrity);
        }
    }

    Ok(SharedImportRoleInfo {
        role: role.clone(),
        retired: !can_login && !can_connect,
    })
}

/// Validates the one-shot isolated `import` role both from the controller and
/// on an opened importer connection (including `Migration::VerifyImport` and
/// read-only table preparation).
pub(super) async fn verify_shared_import_role(
    control: &PgPool,
    cluster: &Cluster,
    database_oid: i64,
    app_wid: Uuid,
    registry: &Registry,
) -> Result<(PgPool, SharedImportRoleInfo)> {
    let layout = registry.scope(Action::Primary)?;
    let primary_targets: Vec<String> = layout.all_targets()?.into_iter().collect();
    if primary_targets.is_empty() {
        return Err(Error::Mapping);
    }

    let info = {
        let mut tx = control.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
        verify_shared_controller_role(&mut tx, &cluster.role).await?;
        sqlx::query("SET LOCAL row_security=off")
            .execute(&mut *tx)
            .await?;
        let info = verify_shared_import_role_from_controller(
            &mut tx,
            app_wid,
            &cluster.role,
            &primary_targets,
            true,
        )
        .await?;
        tx.commit().await?;
        info
    };

    let importer = open_shared_peer_pool(cluster, &info.role, database_oid).await?;
    let verified = verify_shared_importer_session(&importer, app_wid, layout, true).await;
    if let Err(err) = verified {
        importer.close().await;
        return Err(err);
    }
    Ok((importer, info))
}

pub(super) async fn verify_shared_importer_session(
    importer: &PgPool,
    app_wid: Uuid,
    layout: &Layout,
    require_local_peer: bool,
) -> Result<()> {
    let authorized: bool = sqlx::query_scalar(
        "SELECT control.allowed($1, ARRAY['import'])
            AND (NOT $2 OR inet_server_addr() IS NULL)
            AND session_user = current_user
            AND NOT pg_is_in_recovery()
            AND NOT has_any_column_privilege(current_user, 'control.workspace', 'INSERT')",
    )
    .bind(app_wid)
    .bind(require_local_peer)
    .fetch_one(importer)
    .await?;
    if !authorized {
        return Err(Error::Database);
    }

    core_store::postgres::migrate(importer, core_store::postgres::Migration::VerifyImport)
        .await
        .map_err(|_| Error::Integrity)?;

    let names: Vec<String> = layout.all_targets()?.into_iter().collect();
    if names.is_empty() {
        return Err(Error::Mapping);
    }
    let access: bool = sqlx::query_scalar(
        "SELECT bool_and(
            has_table_privilege(current_user, t::regclass, 'SELECT')
            AND has_table_privilege(current_user, t::regclass, 'INSERT')
         ) FROM unnest($1::text[]) t",
    )
    .bind(&names)
    .fetch_one(importer)
    .await?;
    if !access {
        return Err(Error::Database);
    }

    let mut conn = importer.acquire().await?;
    let rebuildable = layout
        .core
        .iter()
        .chain(&layout.companion)
        .filter(|m| m.rebuildable.is_some())
        .map(Mapping::table)
        .collect::<Result<BTreeSet<_>>>()?;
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

/// Offline preflight for a single-account shared-DB primary snapshot:
/// verifies offline blockers, catalog completeness, drained channels, device
/// receipt summary, single-account owner binding, and zero Stock rows.
fn preflight_shared_primary(
    req: &Request,
    inputs: &Inputs,
    registry: &Registry,
    workspace_key: &str,
) -> Result<()> {
    let journal_path = inputs
        .journal
        .as_ref()
        .map(|_| req.batch_root.join("primary/forget-journal.json"));
    preflight::verify_offline_blockers(
        &inputs.paths[0],
        &inputs.paths[1],
        journal_path.as_deref(),
        &inputs.secrets,
    )?;

    let db = source::Source::reader(&inputs.paths[0])?;
    registry.check_catalog(&db.0)?;
    inputs.check_feishu(&db.0)?;
    receipts::report(preflight::receipt_summary(&db.0)?);
    preflight::channels::require_drained(&db.0)?;

    // Verify single-account owner matches `(inputs.issuer, workspace_key)` while
    // safely supporting sub-accounts with or without a `deleted_subjects` table.
    let has_deleted_subjects =
        db.0.prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='deleted_subjects'")?
            .exists([])?;
    let owner_sql = if has_deleted_subjects {
        "SELECT e.subject
         FROM identity_provider p
         JOIN external_identities e ON e.id = p.external_identity_id
         JOIN workspaces w ON w.owner_user_id = e.user_id
         JOIN memberships m ON m.workspace_id = w.id AND m.user_id = e.user_id
         JOIN users u ON u.id = e.user_id
         WHERE p.connected = 1 AND p.base_url = e.issuer AND e.issuer = ?1
           AND e.status = 'active' AND e.revoked_at IS NULL
           AND u.status = 'active' AND m.status = 'active' AND w.status = 'active'
           AND u.id = 'local-owner' AND w.id = 'personal'
           AND NOT EXISTS(SELECT 1 FROM deleted_subjects d WHERE d.issuer = e.issuer AND d.subject = e.subject)"
    } else {
        "SELECT e.subject
         FROM identity_provider p
         JOIN external_identities e ON e.id = p.external_identity_id
         JOIN workspaces w ON w.owner_user_id = e.user_id
         JOIN memberships m ON m.workspace_id = w.id AND m.user_id = e.user_id
         JOIN users u ON u.id = e.user_id
         WHERE p.connected = 1 AND p.base_url = e.issuer AND e.issuer = ?1
           AND e.status = 'active' AND e.revoked_at IS NULL
           AND u.status = 'active' AND m.status = 'active' AND w.status = 'active'
           AND u.id = 'local-owner' AND w.id = 'personal'"
    };
    let mut stmt = db.0.prepare(owner_sql)?;
    let mut rows = stmt.query_map([&inputs.issuer], |r| r.get::<_, String>(0))?;
    let subject = rows.next().transpose()?.ok_or(Error::Integrity)?;
    if rows.next().transpose()?.is_some() || subject.trim().is_empty() {
        return Err(Error::Integrity);
    }
    let encoded = serde_json::to_string(&(&inputs.issuer, &subject)).map_err(|_| Error::Invalid)?;
    if core_domain::domains::identity::hash(&encoded) != workspace_key {
        return Err(Error::Integrity);
    }

    // Shared-workspace primary import forbids Stock finance state (which relies
    // on a per-cut edge batch in single-DB mode).
    let stock_rows: i64 = db.0.query_row(
        "SELECT (SELECT count(*) FROM stock_finance_sessions)
              + (SELECT count(*) FROM stock_finance_bindings)
              + (SELECT count(*) FROM personal_connectors
                 WHERE kind = 'stock-finance' AND enabled = 1)",
        [],
        |r| r.get(0),
    )?;
    if stock_rows != 0 {
        return Err(Error::Unmapped);
    }

    Ok(())
}

/// Imports and seals `Action::Primary` (`app_wid`) into a shared multi-workspace
/// PostgreSQL database, then immediately runs read-only verification of the
/// sealed batch and local HMAC receipt.
pub(crate) async fn import_shared_primary(cut: &SharedCut) -> Result<SharedVerifyOutcome> {
    reject_pg_env()?;
    let registry = Registry::production()?;
    let _hooks = preparation::require(preparation::RELEASE)?;
    let (req, inputs) = Request::for_shared_primary(cut)?;
    preflight_shared_primary(&req, &inputs, &registry, &cut.workspace_key)?;

    let expected_mapping = format!("{}:{CHUNK}", req.mapping(Action::Primary)?);
    let check = SharedTargetCheck {
        database: &cut.cluster.database,
        database_oid: cut.database_oid,
        pg_system_id: cut.pg_system_id,
        controller_role: &cut.cluster.role,
        app_wid: cut.app_wid,
        workspace_key: &cut.workspace_key,
        cut_id: cut.cut_id,
        cut_epoch: cut.cut_epoch,
        shadow_database_oid: cut.shadow_database_oid,
        expected_mapping: Some(&expected_mapping),
    };

    let control =
        open_shared_peer_pool(&inputs.cluster, &inputs.cluster.role, cut.database_oid).await?;

    let result = async {
        super::database::independent(&control, &registry).await?;
        let state = verify_shared_target_controller(&control, &check, SharedCheckMode::Import)
            .await?
            .batch;

        let (importer, _role_info) = verify_shared_import_role(
            &control,
            &inputs.cluster,
            cut.database_oid,
            cut.app_wid,
            &registry,
        )
        .await?;

        let imported = async {
            let layout = registry.scope(Action::Primary)?;
            req.configure_feishu(Action::Primary)?;

            let version = req.mapping(Action::Primary)?;
            let plan = Plan {
                wid: cut.app_wid,
                version: &version,
                chunk_size: CHUNK,
                secrets: Some(&inputs.secrets),
                seal: true,
            };
            let mut progress = Progress::new_shared_primary(&req, layout, &inputs)?;
            let prepared = Prepared::open(&req, Action::Primary, &inputs, preparation::RELEASE)?;
            registry.check_names(&prepared.paths[0])?;
            if matches!(&state, Batch::Loading(_, digest) if *digest != prepared.hash) {
                return Err(Error::BatchConflict);
            }
            let files = layout.files(&prepared.paths);
            let cut_ctx = Cut {
                prepared: &prepared,
                progress: &mut progress,
                control: &control,
            };
            let report = plan
                .run_checked(&importer, &files, 300, Some(cut_ctx), |_| true)
                .await?;
            if !report.sealed
                || progress.saved != Some(report.batch)
                || matches!(state, Batch::Loading(id, _) if id != report.batch)
            {
                return Err(Error::Integrity);
            }
            Ok(report.batch)
        }
        .await;

        importer.close().await;
        let sealed_batch = imported?;

        let verified = verify_shared_primary_with_control(
            &control,
            &req,
            &inputs,
            &registry,
            cut,
            SharedCheckMode::Verify,
        )
        .await?;
        if verified.proof.batch != sealed_batch {
            return Err(Error::Integrity);
        }
        Ok(verified)
    }
    .await;

    control.close().await;
    result
}

/// Read-only verification of an already-sealed `app_wid` batch in a shared
/// multi-workspace PostgreSQL database. Never opens the importer login or
/// mutates PostgreSQL.
pub(crate) async fn verify_shared_primary(cut: &SharedCut) -> Result<SharedVerifyOutcome> {
    reject_pg_env()?;
    let registry = Registry::production()?;
    let (req, inputs) = Request::for_shared_primary(cut)?;
    let control =
        open_shared_peer_pool(&inputs.cluster, &inputs.cluster.role, cut.database_oid).await?;
    let result = verify_shared_primary_with_control(
        &control,
        &req,
        &inputs,
        &registry,
        cut,
        SharedCheckMode::Verify,
    )
    .await;
    control.close().await;
    result
}

async fn verify_shared_primary_with_control(
    control: &PgPool,
    req: &Request,
    inputs: &Inputs,
    registry: &Registry,
    cut: &SharedCut,
    mode: SharedCheckMode,
) -> Result<SharedVerifyOutcome> {
    super::database::independent(control, registry).await?;
    let expected_mapping = format!("{}:{CHUNK}", req.mapping(Action::Primary)?);
    let check = SharedTargetCheck {
        database: &cut.cluster.database,
        database_oid: cut.database_oid,
        pg_system_id: cut.pg_system_id,
        controller_role: &cut.cluster.role,
        app_wid: cut.app_wid,
        workspace_key: &cut.workspace_key,
        cut_id: cut.cut_id,
        cut_epoch: cut.cut_epoch,
        shadow_database_oid: cut.shadow_database_oid,
        expected_mapping: Some(&expected_mapping),
    };
    let snapshot = verify_shared_target_controller(control, &check, mode).await?;
    let Batch::Sealed(batch, digest) = snapshot.batch else {
        return Err(Error::Integrity);
    };

    let layout = registry.scope(Action::Primary)?;
    let primary_targets: Vec<String> = layout.all_targets()?.into_iter().collect();
    let role_info = {
        let mut tx = control.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;
        verify_shared_controller_role(&mut tx, &cut.cluster.role).await?;
        sqlx::query("SET LOCAL row_security=off")
            .execute(&mut *tx)
            .await?;
        let info = verify_shared_import_role_from_controller(
            &mut tx,
            cut.app_wid,
            &cut.cluster.role,
            &primary_targets,
            false,
        )
        .await?;
        tx.commit().await?;
        info
    };

    let progress = Progress::new_shared_primary(req, layout, inputs)?;
    let proof: SealedScopeProof = progress.proof(batch, &digest)?.into();
    if !proof.sealed
        || proof.mismatches != 0
        || proof.tables == 0
        || proof.verified_tables != proof.tables
        || !proof.ciphertext
        || !proof.objects
        || !proof.projections
        || !proof.chains
        || proof.wid != cut.app_wid
        || proof.cut_id != cut.cut_id
        || proof.cut_epoch != cut.cut_epoch
        || proof.batch != batch
        || proof.prepared_hash.as_deref() != Some(digest.as_str())
    {
        return Err(Error::Integrity);
    }

    Ok(SharedVerifyOutcome {
        proof,
        authority_phase: snapshot.authority_phase,
        import_role: role_info.role,
        import_role_retired: role_info.retired,
    })
}

/// Activates an already-sealed workspace in a shared multi-workspace PostgreSQL
/// database: verifies the sealed batch and proof, verifies `control.shared_principal`
/// grants `(shared_runtime_role, app_wid)`, verifies zero unsettled tasks/outbox
/// for `app_wid`, and advances `control.authority` strictly along
/// `IMPORTING -> SHADOW -> RUST_ACTIVE` (guarded by `guard_authority_activation`).
pub(crate) async fn activate_shared_primary(
    cut: &SharedCut,
    expected_proof: &SealedScopeProof,
    shared_runtime_role: &str,
) -> Result<SharedActivateOutcome> {
    if !valid_pg_ident(shared_runtime_role) || shared_runtime_role == cut.cluster.role {
        return Err(Error::Invalid);
    }
    reject_pg_env()?;
    let registry = Registry::production()?;
    let (req, inputs) = Request::for_shared_primary(cut)?;
    let control =
        open_shared_peer_pool(&inputs.cluster, &inputs.cluster.role, cut.database_oid).await?;

    let result = async {
        // 1. Full read-only verification before any state transition.
        let verified = verify_shared_primary_with_control(
            &control,
            &req,
            &inputs,
            &registry,
            cut,
            SharedCheckMode::Activate,
        )
        .await?;
        if &verified.proof != expected_proof {
            return Err(Error::Integrity);
        }

        // 2. Controller write transaction: verify shared_principal, check
        //    zero unsettled tasks/outbox for app_wid, and advance authority
        //    IMPORTING -> SHADOW -> RUST_ACTIVE (idempotent if already RUST_ACTIVE).
        let mut tx = control.begin().await?;
        sqlx::query("SET LOCAL lock_timeout = '2000ms'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout = '10000ms'")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL synchronous_commit = 'on'")
            .execute(&mut *tx)
            .await?;
        verify_shared_controller_role(&mut tx, &cut.cluster.role).await?;
        sqlx::query("SET LOCAL row_security=off")
            .execute(&mut *tx)
            .await?;

        let shared_runtime_ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1
                FROM control.shared_principal sp
                JOIN pg_catalog.pg_roles r ON r.oid = sp.role_oid AND r.rolname = sp.login
                JOIN control.workspace w ON w.wid = sp.wid
                WHERE sp.login::text = $1
                  AND has_function_privilege(r.oid, 'app.memory_source_hash(text)', 'EXECUTE')
                  AND has_table_privilege(r.oid, 'app.assistant_memory_refs', 'SELECT')
                  AND NOT EXISTS (
                    SELECT FROM pg_catalog.pg_partition_tree('app.assistant_memory_refs')
                    WHERE has_any_column_privilege(r.oid, relid, 'INSERT,UPDATE')
                       OR has_table_privilege(r.oid, relid, 'DELETE,TRUNCATE,TRIGGER')
                  )
                  AND sp.wid = $2
                  AND sp.purpose = 'runtime'
                  AND w.status = 'active'
                  AND w.legacy_key <> 'edge'
                  AND r.rolcanlogin
                  AND has_database_privilege(r.oid, current_database(), 'CONNECT')
                  AND NOT (r.rolsuper OR r.rolbypassrls OR r.rolcreatedb
                           OR r.rolcreaterole OR r.rolreplication OR r.rolconfig IS NOT NULL)
                  AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_auth_members m WHERE m.member = r.oid)
            )",
        )
        .bind(shared_runtime_role)
        .bind(cut.app_wid)
        .fetch_one(&mut *tx)
        .await?;
        if !shared_runtime_ok {
            return Err(Error::Database);
        }

        let batch_sealed: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM control.import_batch
                WHERE wid = $1 AND batch_id = $2
                  AND cut_id = $3 AND cut_epoch = $4
                  AND state = 'sealed'
             ) AND NOT EXISTS(
                SELECT 1 FROM control.import_batch
                WHERE wid = $1 AND state = 'loading'
             )",
        )
        .bind(cut.app_wid)
        .bind(verified.proof.batch)
        .bind(cut.cut_id)
        .bind(cut.cut_epoch)
        .fetch_one(&mut *tx)
        .await?;
        if !batch_sealed {
            return Err(Error::Integrity);
        }

        let (mut phase, cut_id, cut_epoch, epoch, owner_boot, has_first_write): (
            String,
            Uuid,
            i64,
            i64,
            Option<Uuid>,
            bool,
        ) = sqlx::query_as(
            "SELECT phase, cut_id, cut_epoch, epoch, owner_boot, first_write_at IS NOT NULL
             FROM control.authority
             WHERE wid = $1
             FOR UPDATE",
        )
        .bind(cut.app_wid)
        .fetch_one(&mut *tx)
        .await?;

        if cut_id != cut.cut_id || cut_epoch != cut.cut_epoch {
            return Err(Error::BatchConflict);
        }

        if phase != "RUST_ACTIVE" {
            let has_lease: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM control.lease WHERE wid = $1)")
                    .bind(cut.app_wid)
                    .fetch_one(&mut *tx)
                    .await?;
            if epoch != 0 || owner_boot.is_some() || has_first_write || has_lease {
                return Err(Error::BatchConflict);
            }
            let unsettled: i64 = sqlx::query_scalar(
                "SELECT
                    (SELECT count(*) FROM app.tasks
                     WHERE wid = $1 AND status IN ('queued', 'running', 'cancelling', 'needs_reconciliation'))
                  + (SELECT count(*) FROM app.outbox
                     WHERE wid = $1 AND state IN ('ready', 'claimed', 'sending', 'unknown'))",
            )
            .bind(cut.app_wid)
            .fetch_one(&mut *tx)
            .await?;
            if unsettled != 0 {
                return Err(Error::BatchConflict);
            }
        }

        if phase == "IMPORTING" {
            let updated = sqlx::query(
                "UPDATE control.authority
                 SET phase = 'SHADOW'
                 WHERE wid = $1 AND cut_id = $2 AND cut_epoch = $3 AND phase = 'IMPORTING'",
            )
            .bind(cut.app_wid)
            .bind(cut.cut_id)
            .bind(cut.cut_epoch)
            .execute(&mut *tx)
            .await?;
            if updated.rows_affected() != 1 {
                return Err(Error::BatchConflict);
            }
            phase = "SHADOW".to_owned();
        }
        if phase == "SHADOW" {
            let updated = sqlx::query(
                "UPDATE control.authority
                 SET phase = 'RUST_ACTIVE'
                 WHERE wid = $1 AND cut_id = $2 AND cut_epoch = $3 AND phase = 'SHADOW'",
            )
            .bind(cut.app_wid)
            .bind(cut.cut_id)
            .bind(cut.cut_epoch)
            .execute(&mut *tx)
            .await?;
            if updated.rows_affected() != 1 {
                return Err(Error::BatchConflict);
            }
            phase = "RUST_ACTIVE".to_owned();
        }
        if phase != "RUST_ACTIVE" {
            return Err(Error::BatchConflict);
        }

        tx.commit().await?;

        // 3. Independent read-only readback confirming `RUST_ACTIVE`.
        let mut readback = control.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *readback)
            .await?;
        let final_phase: String = sqlx::query_scalar(
            "SELECT phase FROM control.authority
             WHERE wid = $1 AND cut_id = $2 AND cut_epoch = $3",
        )
        .bind(cut.app_wid)
        .bind(cut.cut_id)
        .bind(cut.cut_epoch)
        .fetch_one(&mut *readback)
        .await?;
        readback.commit().await?;
        if final_phase != "RUST_ACTIVE" {
            return Err(Error::Integrity);
        }

        Ok(SharedActivateOutcome {
            proof: verified.proof,
            authority_phase: final_phase,
            import_role: verified.import_role,
            import_role_retired: verified.import_role_retired,
            shared_runtime_role: shared_runtime_role.to_owned(),
        })
    }
    .await;

    control.close().await;
    result
}

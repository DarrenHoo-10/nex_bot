//! Isolated offline shadow-workspace preparation and verification.
//!
//! The existing production site PG role model (`verify.sql`, `role_check.sql`,
//! `grants.sql`, `switch/target/owner.rs`) pins exactly 2 workspaces (`@MAIN@`
//! and `@EDGE@`) and 5 principals, and canary databases (`test_canary_*`) host
//! live canary accounts and `control.signup_slot` entries. Adding a forward
//! shadow workspace online into either database is therefore unsafe and refused.
//!
//! Instead, this module provides offline preparation inside a dedicated, fresh,
//! already-migrated PostgreSQL database owned by an unprivileged (non-superuser,
//! `NOBYPASSRLS`) database owner, reusing `control.provision` for pre-created
//! unprivileged `import` and `shadow` login roles without creating OS accounts,
//! generating credentials, touching `app.*` business tables, or starting G/W.

use super::{map_sqlx_error, valid_core_id, valid_pg_ident, wire};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

const RESERVED_ROLES: &[&str] = &[
    "postgres",
    "public",
    "nex_bootstrap",
    "nex_restore_admin",
    "nex_controller",
    "nex_return_reader",
    "nex_backup",
    "nex_edge",
    "nex_workspace",
    "nex_shadow",
    "nex_import_edge",
    "nex_import_workspace",
];

const RESERVED_DATABASES: &[&str] = &[
    "postgres",
    "template0",
    "template1",
    "nex_core",
    "nex_drill",
];

const ADMIN_SESSION_SQL: &str = "
SELECT session_user = current_user,
       NOT pg_catalog.pg_is_in_recovery(),
       pg_catalog.current_database()::text,
       EXISTS (
         SELECT 1
         FROM pg_catalog.pg_roles r
         JOIN pg_catalog.pg_database d ON d.datname = pg_catalog.current_database()
         WHERE r.rolname = session_user
           AND r.rolcanlogin
           AND NOT r.rolsuper
           AND NOT r.rolbypassrls
           AND d.datdba = r.oid
           AND NOT EXISTS (
             SELECT 1 FROM control.principal p WHERE p.role_oid = r.oid
           )
       )
";

const PREPARE_SCHEMA_SQL: &str = "
SELECT pg_catalog.to_regclass('control.workspace') IS NOT NULL
   AND pg_catalog.to_regclass('control.authority') IS NOT NULL
   AND pg_catalog.to_regclass('control.principal') IS NOT NULL
   AND pg_catalog.to_regclass('control.lease') IS NOT NULL
   AND pg_catalog.to_regclass('control.import_batch') IS NOT NULL
   AND pg_catalog.to_regclass('control.forward_stream') IS NOT NULL
   AND pg_catalog.to_regclass('control.forward_block') IS NOT NULL
   AND pg_catalog.to_regclass('control.forward_receipt') IS NOT NULL
   AND pg_catalog.to_regprocedure('control.provision(uuid,name,text)') IS NOT NULL
   AND pg_catalog.to_regprocedure('control.forward_bound(uuid,text,text,uuid,bigint,text)') IS NOT NULL
";

const OWNER_CONTROL_SQL: &str = "
SELECT EXISTS (
  SELECT 1
  FROM pg_catalog.pg_roles r
  WHERE r.rolname = session_user
    AND (SELECT count(*) = 9
         FROM pg_catalog.pg_class c
         WHERE c.oid IN (
           'control.workspace'::regclass,
           'control.authority'::regclass,
           'control.principal'::regclass,
           'control.lease'::regclass,
           'control.import_batch'::regclass,
           'control.forward_pin'::regclass,
           'control.forward_stream'::regclass,
           'control.forward_block'::regclass,
           'control.forward_receipt'::regclass
         )
         AND c.relowner = r.oid)
    AND EXISTS (
      SELECT 1 FROM pg_catalog.pg_proc p
      WHERE p.oid = 'control.provision(uuid,name,text)'::regprocedure
        AND p.proowner = r.oid
    )
    AND EXISTS (
      SELECT 1 FROM pg_catalog.pg_proc p
      WHERE p.oid = 'control.forward_bound(uuid,text,text,uuid,bigint,text)'::regprocedure
        AND p.proowner = r.oid
    )
)
";

const EMPTY_FRESH_DB_SQL: &str = "
SELECT NOT EXISTS (SELECT 1 FROM control.workspace)
   AND NOT EXISTS (SELECT 1 FROM control.authority)
   AND NOT EXISTS (SELECT 1 FROM control.principal)
   AND NOT EXISTS (SELECT 1 FROM control.lease)
   AND NOT EXISTS (SELECT 1 FROM control.import_batch)
   AND NOT EXISTS (
     SELECT 1
     FROM pg_catalog.pg_class c
     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
     WHERE c.relkind = 'r'
       AND (
         n.nspname = 'app'
         OR (n.nspname = 'control' AND c.relname IN (
           'forward_stream',
           'forward_block',
           'forward_receipt',
           'signup_slot',
           'signup_subject_registry',
           'identity',
           'external_identities',
           'users',
           'user_sessions',
           'route',
           'revocation',
           'shared_receipt',
           'edge_head',
           'sync_outbox',
           'signup_subject_state',
           'lease',
           'import_batch',
           'import_chunk',
           'import_watermark'
         ))
       )
       AND pg_catalog.pg_relation_size(c.oid) <> 0
   )
";

const PRECREATED_ROLES_SQL: &str = "
SELECT count(*) = 2
FROM pg_catalog.pg_roles r
WHERE r.rolname IN ($1::text::name, $2::text::name)
  AND r.rolname <> session_user
  AND r.rolcanlogin
  AND NOT r.rolsuper
  AND NOT r.rolbypassrls
  AND NOT r.rolcreatedb
  AND NOT r.rolcreaterole
  AND NOT r.rolreplication
  AND r.rolconfig IS NULL
  AND NOT EXISTS (
    SELECT 1 FROM pg_catalog.pg_db_role_setting s WHERE s.setrole = r.oid
  )
  AND NOT EXISTS (
    SELECT 1 FROM pg_catalog.pg_auth_members m WHERE m.member = r.oid
  )
  AND NOT EXISTS (
    SELECT 1 FROM pg_catalog.pg_database d WHERE d.datdba = r.oid
  )
  AND NOT EXISTS (
    SELECT 1 FROM pg_catalog.pg_namespace n
    WHERE n.nspowner = r.oid
       OR pg_catalog.has_schema_privilege(r.oid, n.oid, 'CREATE')
  )
  AND NOT EXISTS (
    SELECT 1 FROM pg_catalog.pg_class c WHERE c.relowner = r.oid
  )
  AND NOT EXISTS (
    SELECT 1 FROM pg_catalog.pg_proc p WHERE p.proowner = r.oid
  )
  AND NOT pg_catalog.has_database_privilege(r.oid, pg_catalog.current_database(), 'CREATE')
  AND NOT EXISTS (
    SELECT 1
    FROM pg_catalog.pg_database d
    WHERE d.datname <> pg_catalog.current_database()
      AND NOT d.datistemplate
      AND pg_catalog.has_database_privilege(r.oid, d.oid, 'CONNECT')
  )
  AND NOT EXISTS (
    SELECT 1
    FROM control.principal p
    WHERE p.role_oid = r.oid OR p.login = r.rolname
  )
";

const VERIFY_PREPARED_STATE_SQL: &str = "
SELECT (SELECT count(*) = 1 FROM control.workspace)
   AND EXISTS (
     SELECT 1 FROM control.workspace w
     WHERE w.wid = $1
       AND w.legacy_key = $2
       AND w.legacy_core_id = $3
       AND w.public_core_id = $4
       AND w.status = 'active'
   )
   AND EXISTS (SELECT FROM control.forward_pin WHERE wid=$1 AND generation=$9 AND cut_id=$5 AND cut_epoch=$6)
   AND (SELECT count(*) = 1 FROM control.authority)
   AND EXISTS (
     SELECT 1 FROM control.authority a
     WHERE a.wid = $1
       AND a.cut_id = $5
       AND a.cut_epoch = $6
       AND a.phase = 'IMPORTING'
       AND a.epoch = 0
       AND a.owner_boot IS NULL
       AND a.first_write_at IS NULL
   )
   AND NOT EXISTS (SELECT 1 FROM control.lease)
   AND NOT EXISTS (SELECT 1 FROM control.import_batch)
   AND (SELECT count(*) = 2 FROM control.principal)
   AND (
     SELECT count(*) = 2
     FROM control.principal p
     JOIN pg_catalog.pg_roles r ON r.oid = p.role_oid AND r.rolname = p.login
     WHERE p.wid = $1
       AND ((p.login = $7::text::name AND p.purpose = 'import')
         OR (p.login = $8::text::name AND p.purpose = 'shadow'))
       AND r.rolcanlogin
       AND NOT r.rolsuper
       AND NOT r.rolbypassrls
       AND NOT r.rolcreatedb
       AND NOT r.rolcreaterole
       AND NOT r.rolreplication
       AND r.rolconfig IS NULL
       AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_db_role_setting s WHERE s.setrole = r.oid)
       AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_auth_members m WHERE m.member = r.oid)
       AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_database d WHERE d.datdba = r.oid)
       AND NOT EXISTS (
         SELECT 1 FROM pg_catalog.pg_namespace n
         WHERE n.nspowner = r.oid OR pg_catalog.has_schema_privilege(r.oid, n.oid, 'CREATE')
       )
       AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_class c WHERE c.relowner = r.oid)
       AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_proc f WHERE f.proowner = r.oid)
       AND pg_catalog.has_database_privilege(r.oid, pg_catalog.current_database(), 'CONNECT')
       AND NOT pg_catalog.has_database_privilege(r.oid, pg_catalog.current_database(), 'CREATE')
       AND NOT pg_catalog.has_database_privilege(r.oid, pg_catalog.current_database(), 'TEMP')
       AND NOT EXISTS (
         SELECT 1 FROM pg_catalog.pg_database d
         WHERE d.datname <> pg_catalog.current_database()
           AND NOT d.datistemplate
           AND pg_catalog.has_database_privilege(r.oid, d.oid, 'CONNECT')
       )
   )
   AND NOT EXISTS (
     SELECT 1
     FROM pg_catalog.pg_class c
     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
     WHERE c.relkind = 'r'
       AND (
         n.nspname = 'app'
         OR (n.nspname = 'control' AND c.relname IN (
           'forward_stream',
           'forward_block',
           'forward_receipt',
           'signup_slot',
           'signup_subject_registry',
           'identity',
           'external_identities',
           'users',
           'user_sessions',
           'route',
           'revocation',
           'shared_receipt',
           'edge_head',
           'sync_outbox',
           'signup_subject_state',
           'lease',
           'import_batch',
           'import_chunk',
           'import_watermark'
         ))
       )
       AND pg_catalog.pg_relation_size(c.oid) <> 0
   )
";

const VERIFY_PREPARED_GRANTS_SQL: &str = "
WITH roles(role_id, is_import) AS (
  SELECT r.oid, p.purpose = 'import'
  FROM control.principal p
  JOIN pg_catalog.pg_roles r ON r.oid = p.role_oid AND r.rolname = p.login
  WHERE (p.login = $1::text::name AND p.purpose = 'import')
     OR (p.login = $2::text::name AND p.purpose = 'shadow')
),
objects AS (
  SELECT c.oid, c.relkind, n.nspname, c.relname
  FROM pg_catalog.pg_class c
  JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
  WHERE n.nspname IN ('app', 'control', 'public')
)
SELECT (SELECT count(*) = 2 FROM roles)
   AND NOT EXISTS (
     SELECT 1 FROM roles r
     WHERE NOT pg_catalog.has_schema_privilege(r.role_id, 'app', 'USAGE')
        OR NOT pg_catalog.has_schema_privilege(r.role_id, 'control', 'USAGE')
        OR NOT pg_catalog.has_function_privilege(
             r.role_id,
             'control.forward_bound(uuid,text,text,uuid,bigint,text)'::regprocedure,
             'EXECUTE'
           )
        OR NOT pg_catalog.has_function_privilege(
             r.role_id,
             'control.allowed(uuid,text[])'::regprocedure,
             'EXECUTE'
           )
        OR NOT pg_catalog.has_function_privilege(
             r.role_id,
             'app.current_wid()'::regprocedure,
             'EXECUTE'
           )
        OR pg_catalog.has_function_privilege(r.role_id,
            'control.forward_lock(uuid,text,text,uuid,bigint)'::regprocedure,'EXECUTE') <> r.is_import
        OR EXISTS (
          SELECT 1
          FROM pg_catalog.pg_proc p
          JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
          WHERE pg_catalog.has_function_privilege(r.role_id, p.oid, 'EXECUTE')
            AND (
              (n.nspname = 'control'
                AND p.proname NOT IN ('allowed', 'forward_bound')
                AND NOT (r.is_import AND p.oid='control.forward_lock(uuid,text,text,uuid,bigint)'::regprocedure))
              OR (n.nspname = 'app' AND p.proname <> 'current_wid')
            )
        )
   )
   AND NOT EXISTS (
     SELECT 1
     FROM roles r
     CROSS JOIN objects o
     WHERE (o.relkind = 'S'
            AND pg_catalog.has_sequence_privilege(r.role_id, o.oid, 'SELECT,USAGE,UPDATE'))
        OR (o.relkind IN ('r', 'p', 'v', 'f', 'm') AND (
          pg_catalog.has_table_privilege(
            r.role_id,
            o.oid,
            'TRUNCATE,TRIGGER,REFERENCES,MAINTAIN'
          )
          OR pg_catalog.has_table_privilege(
            r.role_id,
            o.oid,
            'SELECT WITH GRANT OPTION,INSERT WITH GRANT OPTION,UPDATE WITH GRANT OPTION,DELETE WITH GRANT OPTION'
          )
          OR pg_catalog.has_any_column_privilege(
            r.role_id,
            o.oid,
            'SELECT WITH GRANT OPTION,INSERT WITH GRANT OPTION,UPDATE WITH GRANT OPTION,REFERENCES'
          )
          OR CASE
               WHEN o.nspname = 'control' AND o.relname = 'forward_stream' THEN
                 NOT pg_catalog.has_table_privilege(r.role_id, o.oid, 'SELECT')
                 OR pg_catalog.has_table_privilege(r.role_id, o.oid, 'INSERT') <> r.is_import
                 OR pg_catalog.has_table_privilege(r.role_id, o.oid, 'UPDATE') <> r.is_import
                 OR pg_catalog.has_any_column_privilege(r.role_id, o.oid, 'INSERT') <> r.is_import
                 OR pg_catalog.has_any_column_privilege(r.role_id, o.oid, 'UPDATE') <> r.is_import
                 OR pg_catalog.has_table_privilege(r.role_id, o.oid, 'DELETE')
               WHEN o.nspname = 'control' AND o.relname = 'forward_block' THEN
                 NOT pg_catalog.has_table_privilege(r.role_id, o.oid, 'SELECT')
                 OR pg_catalog.has_table_privilege(r.role_id, o.oid, 'INSERT') <> r.is_import
                 OR pg_catalog.has_table_privilege(r.role_id, o.oid, 'UPDATE')
                 OR pg_catalog.has_any_column_privilege(r.role_id, o.oid, 'INSERT') <> r.is_import
                 OR pg_catalog.has_any_column_privilege(r.role_id, o.oid, 'UPDATE')
                 OR pg_catalog.has_table_privilege(r.role_id, o.oid, 'DELETE') <> r.is_import
               WHEN o.nspname = 'control' AND o.relname = 'forward_receipt' THEN
                 NOT pg_catalog.has_table_privilege(r.role_id, o.oid, 'SELECT')
                 OR pg_catalog.has_table_privilege(r.role_id, o.oid, 'INSERT') <> r.is_import
                 OR pg_catalog.has_any_column_privilege(r.role_id, o.oid, 'INSERT') <> r.is_import
                 OR pg_catalog.has_any_column_privilege(r.role_id, o.oid, 'UPDATE')
                 OR pg_catalog.has_table_privilege(r.role_id, o.oid, 'DELETE')
               ELSE
                 pg_catalog.has_any_column_privilege(r.role_id, o.oid, 'SELECT,INSERT,UPDATE')
                 OR pg_catalog.has_table_privilege(r.role_id, o.oid, 'DELETE')
             END
        ))
   )
";

/// Approved offline preparation parameters for a dedicated single-account shadow DB.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PrepareSpec {
    pub binding: wire::Binding,
    pub import_role: String,
    pub shadow_role: String,
    pub legacy_core_id: String,
    pub public_core_id: String,
}

impl PrepareSpec {
    pub(crate) fn validate(&self) -> wire::Result<()> {
        if !self.binding.valid() || self.binding.target_wid == self.binding.cut_id {
            return Err(wire::Failure::Binding);
        }
        validate_role_name(&self.import_role)?;
        validate_role_name(&self.shadow_role)?;
        if self.import_role == self.shadow_role {
            return Err(wire::Failure::Invalid);
        }
        if !valid_core_id(&self.legacy_core_id) || !valid_core_id(&self.public_core_id) {
            return Err(wire::Failure::Invalid);
        }
        Ok(())
    }
}

/// Verified offline preparation summary (contains no credentials or secrets).
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PreparedWorkspace {
    pub binding: wire::Binding,
    pub import_role: String,
    pub shadow_role: String,
    pub database: String,
}

pub(crate) fn validate_role_name(role: &str) -> wire::Result<()> {
    if !valid_pg_ident(role)
        || role.starts_with("pg_")
        || RESERVED_ROLES.contains(&role)
        || role.ends_with("_edge")
        || role.ends_with("_second")
    {
        return Err(wire::Failure::Permission);
    }
    Ok(())
}

pub(crate) fn validate_database_name(db: &str) -> wire::Result<()> {
    if !valid_pg_ident(db)
        || RESERVED_DATABASES.contains(&db)
        || db.starts_with("test_canary_")
        || is_site_cut_database(db)
    {
        return Err(wire::Failure::Permission);
    }
    Ok(())
}

fn is_site_cut_database(db: &str) -> bool {
    db.strip_prefix("nexbot_")
        .is_some_and(|rest| super::progress::valid_hex(rest, 32))
}

/// Initializes an empty shadow workspace (`phase = 'IMPORTING'`, `epoch = 0`,
/// `legacy_key = binding.workspace_key`) and dedicated restricted `import` and
/// `shadow` principals inside an isolated, empty PostgreSQL database.
///
/// Reuses `control.provision` for pre-created unprivileged logins, refuses any
/// live site/canary database, existing account, active writer, signup slot, or
/// overwrite/reset attempt, and never starts G/W or grants `app.*` writes.
pub(crate) async fn prepare(
    admin_pool: &PgPool,
    spec: &PrepareSpec,
) -> wire::Result<PreparedWorkspace> {
    spec.validate()?;

    let mut tx = admin_pool.begin().await.map_err(map_sqlx_error)?;
    sqlx::query("SET LOCAL statement_timeout = '10000'")
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query("SET LOCAL lock_timeout = '2000'")
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query("SET LOCAL search_path = pg_catalog")
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    let database = verify_admin_context(&mut tx).await?;
    sqlx::query(
        "LOCK TABLE control.workspace, control.authority, control.principal, control.import_batch, control.lease IN SHARE ROW EXCLUSIVE MODE",
    )
    .execute(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    let fresh: bool = sqlx::query_scalar(EMPTY_FRESH_DB_SQL)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    if !fresh {
        return Err(wire::Failure::Conflict);
    }

    let roles_ok: bool = sqlx::query_scalar(PRECREATED_ROLES_SQL)
        .bind(&spec.import_role)
        .bind(&spec.shadow_role)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    if !roles_ok {
        return Err(wire::Failure::Permission);
    }

    let db_ident = quote_checked_ident(&database)?;
    let import_ident = quote_checked_ident(&spec.import_role)?;
    let shadow_ident = quote_checked_ident(&spec.shadow_role)?;

    exec_ddl(
        &mut tx,
        &format!("REVOKE CONNECT, TEMPORARY, CREATE ON DATABASE {db_ident} FROM PUBLIC"),
    )
    .await?;
    exec_ddl(
        &mut tx,
        &format!("GRANT CONNECT ON DATABASE {db_ident} TO {import_ident}, {shadow_ident}"),
    )
    .await?;

    sqlx::query(
        "INSERT INTO control.workspace (wid, legacy_key, legacy_core_id, public_core_id, shard, status)
         VALUES ($1, $2, $3, $4, 0, 'active')",
    )
    .bind(spec.binding.target_wid)
    .bind(&spec.binding.workspace_key)
    .bind(&spec.legacy_core_id)
    .bind(&spec.public_core_id)
    .execute(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    sqlx::query(
        "INSERT INTO control.authority (wid, cut_id, phase, cut_epoch, epoch)
         VALUES ($1, $2, 'IMPORTING', $3, 0)",
    )
    .bind(spec.binding.target_wid)
    .bind(spec.binding.cut_id)
    .bind(spec.binding.cut_epoch)
    .execute(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    sqlx::query(
        "INSERT INTO control.forward_pin(wid,generation,cut_id,cut_epoch) VALUES($1,$2,$3,$4)",
    )
    .bind(spec.binding.target_wid)
    .bind(&spec.binding.generation)
    .bind(spec.binding.cut_id)
    .bind(spec.binding.cut_epoch)
    .execute(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    // Reuse the existing provisioning primitive for both scoped principals.
    provision_principal(
        &mut tx,
        spec.binding.target_wid,
        &spec.import_role,
        "import",
    )
    .await?;
    provision_principal(
        &mut tx,
        spec.binding.target_wid,
        &spec.shadow_role,
        "shadow",
    )
    .await?;

    // Restrict both roles exclusively to the forward shadow boundary: clear all
    // business/legacy table, sequence, and function grants added by control.provision
    // or control.principal triggers, then grant only the exact forward allowlist.
    for ddl in [
        format!("REVOKE TEMPORARY ON DATABASE {db_ident} FROM {import_ident}, {shadow_ident}"),
        format!("REVOKE ALL ON ALL TABLES IN SCHEMA app, control FROM {import_ident}, {shadow_ident}"),
        format!(
            "REVOKE ALL ON ALL SEQUENCES IN SCHEMA app, control FROM {import_ident}, {shadow_ident}"
        ),
        format!(
            "REVOKE ALL ON ALL FUNCTIONS IN SCHEMA app, control FROM PUBLIC, {import_ident}, {shadow_ident}"
        ),
        "REVOKE ALL ON TABLE control.forward_stream, control.forward_block, control.forward_receipt FROM PUBLIC".to_owned(),
        format!("GRANT USAGE ON SCHEMA app, control TO {import_ident}, {shadow_ident}"),
        format!(
            "GRANT EXECUTE ON FUNCTION app.current_wid(), control.allowed(uuid,text[]), control.forward_bound(uuid,text,text,uuid,bigint,text) TO {import_ident}, {shadow_ident}"
        ),
        format!("GRANT EXECUTE ON FUNCTION control.forward_lock(uuid,text,text,uuid,bigint) TO {import_ident}"),
        format!("GRANT SELECT, INSERT, UPDATE ON TABLE control.forward_stream TO {import_ident}"),
        format!(
            "GRANT SELECT, INSERT, DELETE ON TABLE control.forward_block TO {import_ident}"
        ),
        format!("GRANT SELECT, INSERT ON TABLE control.forward_receipt TO {import_ident}"),
        format!(
            "GRANT SELECT ON TABLE control.forward_stream, control.forward_block, control.forward_receipt TO {shadow_ident}"
        ),
    ] {
        exec_ddl(&mut tx, &ddl).await?;
    }

    verify_prepared_in_tx(&mut tx, spec).await?;
    tx.commit().await.map_err(map_sqlx_error)?;

    Ok(PreparedWorkspace {
        binding: spec.binding.clone(),
        import_role: spec.import_role.clone(),
        shadow_role: spec.shadow_role.clone(),
        database,
    })
}

/// Strictly read-only verification that an isolated shadow database matches
/// `spec`, remains empty, has `authority(IMPORTING, epoch=0)`, and holds exact
/// minimal `import` and `shadow` privileges with no G/W or signup-slot state.
pub(crate) async fn verify_prepared(
    admin_pool: &PgPool,
    spec: &PrepareSpec,
) -> wire::Result<PreparedWorkspace> {
    spec.validate()?;

    let mut tx = admin_pool.begin().await.map_err(map_sqlx_error)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query("SET LOCAL statement_timeout = '5000'")
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query("SET LOCAL lock_timeout = '1000'")
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query("SET LOCAL search_path = pg_catalog")
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    let database = verify_admin_context(&mut tx).await?;
    verify_prepared_in_tx(&mut tx, spec).await?;
    tx.commit().await.map_err(map_sqlx_error)?;

    Ok(PreparedWorkspace {
        binding: spec.binding.clone(),
        import_role: spec.import_role.clone(),
        shadow_role: spec.shadow_role.clone(),
        database,
    })
}

async fn verify_admin_context(tx: &mut Transaction<'_, Postgres>) -> wire::Result<String> {
    let schema_ready: bool = sqlx::query_scalar(PREPARE_SCHEMA_SQL)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_sqlx_error)?;
    if !schema_ready {
        return Err(wire::Failure::Schema);
    }

    let (same_user, writable, database, valid_owner): (bool, bool, String, bool) =
        sqlx::query_as(ADMIN_SESSION_SQL)
            .fetch_one(&mut **tx)
            .await
            .map_err(map_sqlx_error)?;
    if !same_user || !writable || !valid_owner {
        return Err(wire::Failure::Permission);
    }
    validate_database_name(&database)?;

    let owns_control: bool = sqlx::query_scalar(OWNER_CONTROL_SQL)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_sqlx_error)?;
    if !owns_control {
        return Err(wire::Failure::Permission);
    }

    Ok(database)
}

async fn provision_principal(
    tx: &mut Transaction<'_, Postgres>,
    wid: Uuid,
    role: &str,
    purpose: &str,
) -> wire::Result<()> {
    sqlx::query("SELECT control.provision($1, $2::text::name, $3)")
        .bind(wid)
        .bind(role)
        .bind(purpose)
        .execute(&mut **tx)
        .await
        .map_err(map_sqlx_error)?;
    Ok(())
}

async fn exec_ddl(tx: &mut Transaction<'_, Postgres>, sql: &str) -> wire::Result<()> {
    sqlx::query(sql)
        .execute(&mut **tx)
        .await
        .map_err(map_sqlx_error)?;
    Ok(())
}

async fn verify_prepared_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    spec: &PrepareSpec,
) -> wire::Result<()> {
    let state_ok: bool = sqlx::query_scalar(VERIFY_PREPARED_STATE_SQL)
        .bind(spec.binding.target_wid)
        .bind(&spec.binding.workspace_key)
        .bind(&spec.legacy_core_id)
        .bind(&spec.public_core_id)
        .bind(spec.binding.cut_id)
        .bind(spec.binding.cut_epoch)
        .bind(&spec.import_role)
        .bind(&spec.shadow_role)
        .bind(&spec.binding.generation)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_sqlx_error)?;
    if !state_ok {
        return Err(wire::Failure::Conflict);
    }

    let grants_ok: bool = sqlx::query_scalar(VERIFY_PREPARED_GRANTS_SQL)
        .bind(&spec.import_role)
        .bind(&spec.shadow_role)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_sqlx_error)?;
    if !grants_ok {
        return Err(wire::Failure::Permission);
    }
    Ok(())
}

fn quote_checked_ident(ident: &str) -> wire::Result<String> {
    if !valid_pg_ident(ident) {
        return Err(wire::Failure::Invalid);
    }
    Ok(format!("\"{ident}\""))
}

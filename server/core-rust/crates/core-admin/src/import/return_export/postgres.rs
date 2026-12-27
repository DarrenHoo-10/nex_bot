//! Exactly one snapshot for both scopes. RLS denial must be a query error,
//! never evidence that all records have been deleted.
use super::{Error, Result, Scope, Snapshot, plan};
use serde_json::Value;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

pub(super) async fn begin(pool: &PgPool) -> Result<Transaction<'_, Postgres>> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    sqlx::query("SET LOCAL row_security=off")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn reader(conn: &mut PgConnection) -> Result<()> {
    let ok: bool = sqlx::query_scalar(
        "SELECT NOT rolsuper AND rolbypassrls AND NOT rolcreaterole AND NOT rolcreatedb AND NOT rolreplication
         AND NOT EXISTS(SELECT FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
          WHERE n.nspname IN ('control','app') AND c.relkind IN ('r','p','v','f')
          AND (has_table_privilege(c.oid,'INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER')
          OR has_any_column_privilege(c.oid,'INSERT,UPDATE')))
         FROM pg_catalog.pg_roles WHERE rolname=current_user")
        .fetch_one(conn).await?;
    if !ok {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(super) async fn capture(pool: &PgPool, scope: Scope) -> Result<Snapshot> {
    let mut tx = begin(pool).await?;
    reader(&mut tx).await?;
    let roles: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM control.principal WHERE wid=$1 AND purpose='edge')
         AND EXISTS(SELECT FROM control.principal WHERE wid=$2 AND purpose='runtime')",
    )
    .bind(scope.edge)
    .bind(scope.wid)
    .fetch_one(&mut *tx)
    .await?;
    if !roles {
        return Err(Error::Integrity);
    }
    let snapshot = read(&mut tx, scope).await?;
    tx.commit().await?;
    Ok(snapshot)
}

async fn authority(conn: &mut PgConnection, scope: Scope, wid: Uuid) -> Result<(bool, bool)> {
    // During the first cut, G can already be active with W still importing.
    // A partially loaded table is not an authoritative set of surviving IDs.
    // Freeze and coverage are distinct. An unsealed initial import can be
    // frozen while its contents still cannot be used for deletion decisions.
    let status: Option<(bool, bool)> = sqlx::query_as(
        "SELECT phase='RUST_ACTIVE' OR (phase='FROZEN' AND (first_write_at IS NOT NULL OR EXISTS(
          SELECT FROM control.import_batch b WHERE b.wid=a.wid AND b.cut_id=a.cut_id
          AND b.cut_epoch=a.cut_epoch AND b.state='sealed'))), phase='FROZEN'
         FROM control.authority a WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3",
    )
    .bind(wid)
    .bind(scope.cut_id)
    .bind(scope.cut_epoch as i64)
    .fetch_optional(conn)
    .await?;
    status.ok_or(Error::Integrity)
}

pub(super) async fn read(conn: &mut PgConnection, scope: Scope) -> Result<Snapshot> {
    scope.validate()?;
    let captured_ms = sqlx::query_scalar(
        "SELECT floor(extract(epoch FROM transaction_timestamp())*1000)::bigint",
    )
    .fetch_one(&mut *conn)
    .await?;
    let mut out = Snapshot::new(scope, captured_ms);
    let (public_ready, edge_frozen) = authority(conn, scope, scope.edge).await?;
    let (primary_ready, workspace_frozen) = authority(conn, scope, scope.wid).await?;
    out.public_ready = public_ready;
    out.primary_ready = primary_ready;
    out.frozen = edge_frozen && workspace_frozen;
    if !out.public_ready {
        return Err(Error::Integrity);
    }
    plan::collect(conn, &mut out).await?;
    evidence(conn, &mut out).await?;
    Ok(out)
}

// These are PG-only proofs, not a parallel schema for the legacy tables.
// Never export raw login or route material. Bind every query to its own wid.
const EDGE: &[(&str, &str)] = &[
    (
        "identity",
        "SELECT issuer,subject,target_wid,revoked_at,version FROM control.identity WHERE wid=$1 ORDER BY issuer,subject",
    ),
    (
        "route",
        "SELECT kind,encode(digest,'hex') AS digest,target_wid,target,route_version,session_version,expires_at,revoked_at FROM control.route WHERE wid=$1 ORDER BY kind,digest",
    ),
    (
        "legacy_session",
        "SELECT session_id,issuer,subject,encode(digest,'hex') AS digest FROM control.legacy_session WHERE wid=$1 ORDER BY digest",
    ),
    (
        "revocation",
        "SELECT kind,encode(digest,'hex') AS digest,version,revoked_at FROM control.revocation WHERE wid=$1 ORDER BY kind,digest",
    ),
];
const PRIMARY: &[(&str, &str)] = &[
    ("redacted_messages","SELECT id, content='[已遗忘]' AS forgotten FROM app.message WHERE wid=$1 AND content IN ('[已遗忘]','[已替换]') ORDER BY id"),
    ("sync_head","SELECT cursor_value,privacy_epoch,revision,boot_id,resume_floor,privacy_seq,gap_epoch FROM app.sync_head WHERE wid=$1"),
    ("device_proof","SELECT c.id,c.device_id,d.argument_hash AS dispatch_hash,t.argument_hash AS tool_hash
      FROM app.device_calls c LEFT JOIN app.device_dispatch d ON d.wid=c.wid AND d.id=c.id AND d.device_id=c.device_id
      LEFT JOIN app.tool_calls t ON t.wid=c.wid AND t.id=c.id
      WHERE c.wid=$1 AND (c.received_at IS NOT NULL OR c.status IN ('delivered','running','unknown')) ORDER BY c.id"),
];

async fn rows(conn: &mut PgConnection, query: &str, wid: Uuid) -> Result<Vec<Value>> {
    let sql = format!("SELECT to_jsonb(proof) FROM ({query}) proof");
    Ok(sqlx::query_scalar(&sql).bind(wid).fetch_all(conn).await?)
}

async fn evidence(conn: &mut PgConnection, out: &mut Snapshot) -> Result<()> {
    for (schema, wid, proofs) in [
        ("control", out.scope.edge, EDGE),
        ("app", out.scope.wid, PRIMARY),
    ] {
        if schema == "app" && !out.primary_ready {
            continue;
        }
        for &(key, query) in proofs {
            out.evidence
                .insert(key.to_owned(), rows(conn, query, wid).await?);
        }
        let batches = sqlx::query_scalar(
            "SELECT jsonb_build_object('batch_id',batch_id,'snapshot',encode(snapshot,'hex'),'mapping',mapping)
             FROM control.import_batch WHERE wid=$1 AND cut_id=$2 AND cut_epoch=$3 AND state='sealed' ORDER BY batch_id"
        )
        .bind(wid)
        .bind(out.scope.cut_id)
        .bind(out.scope.cut_epoch as i64)
        .fetch_all(&mut *conn)
        .await?;
        out.evidence
            .insert(format!("{schema}.import_batch"), batches);
        let seals = format!("SELECT jsonb_build_object('event_id',event_id,'operation_id',operation_id)
            FROM {schema}.protection_commit WHERE wid=$1 AND cut_id=$2 AND sealed ORDER BY event_id");
        out.evidence.insert(
            format!("{schema}.protection_commit"),
            sqlx::query_scalar(&seals)
                .bind(wid)
                .bind(out.scope.cut_id)
                .fetch_all(&mut *conn)
                .await?,
        );
    }
    if out.primary_ready {
        // D07 installs these single-key ledgers even on releases without the
        // corresponding D08/D27 importers. Prefer the mapping when present.
        for (key, query) in [
            (
                "retired_call_keys",
                "SELECT digest FROM app.retired_call_keys WHERE wid=$1 ORDER BY digest",
            ),
            (
                "memory_forgotten_tasks",
                "SELECT task_id FROM app.memory_forgotten_tasks WHERE wid=$1 ORDER BY task_id",
            ),
        ] {
            if !out.state.contains_key(key) {
                out.state
                    .insert(key.to_owned(), rows(conn, query, out.scope.wid).await?);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) async fn fixture(pool: &PgPool, scope: Scope) -> Result<Snapshot> {
    let mut tx = begin(pool).await?;
    let out = read(&mut tx, scope).await?;
    tx.commit().await?;
    Ok(out)
}

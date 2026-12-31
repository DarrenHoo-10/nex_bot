//! Strictly read-only shadow snapshot reader for offline verification.

use super::{MAX_BLOCK_BYTES, MAX_BLOCKS, MAX_TOTAL_BYTES, View, map_sqlx_error, progress, wire};
use crate::forward::{Checkpoint, diag, progress::BatchKind};
use futures_util::TryStreamExt;
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

const SHADOW_SCHEMA_SQL: &str = "
SELECT pg_catalog.to_regclass('control.forward_stream') IS NOT NULL
   AND pg_catalog.to_regclass('control.forward_block') IS NOT NULL
   AND pg_catalog.to_regclass('control.forward_receipt') IS NOT NULL
   AND pg_catalog.to_regprocedure('control.forward_bound(uuid,text,text,uuid,bigint,text)') IS NOT NULL
";

const SHADOW_ROLE_GUARD_SQL: &str = "
SELECT session_user = current_user
   AND pg_catalog.current_setting('transaction_isolation') = 'repeatable read'
   AND pg_catalog.current_setting('transaction_read_only') = 'on'
   AND pg_catalog.current_setting('row_security') = 'on'
   AND app.current_wid() = $1
   AND control.allowed($1, ARRAY['shadow']::text[])
   AND NOT control.allowed($1, ARRAY['runtime', 'edge', 'import']::text[])
   AND EXISTS (
     SELECT 1
     FROM pg_catalog.pg_roles r
     WHERE r.rolname = session_user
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
       AND NOT pg_catalog.has_database_privilege(r.oid, pg_catalog.current_database(), 'TEMP')
       AND pg_catalog.has_table_privilege(r.oid, 'control.forward_stream'::regclass, 'SELECT')
       AND pg_catalog.has_table_privilege(r.oid, 'control.forward_block'::regclass, 'SELECT')
       AND pg_catalog.has_table_privilege(r.oid, 'control.forward_receipt'::regclass, 'SELECT')
       AND pg_catalog.has_function_privilege(
         r.oid,
         'control.forward_bound(uuid,text,text,uuid,bigint,text)'::regprocedure,
         'EXECUTE'
       )
       AND NOT EXISTS (
         SELECT 1
         FROM pg_catalog.pg_class c
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname IN ('app', 'control', 'public')
           AND (
             (c.relkind = 'S'
               AND pg_catalog.has_sequence_privilege(r.oid, c.oid, 'USAGE,UPDATE'))
             OR (c.relkind IN ('r', 'p', 'v', 'f', 'm')
               AND (
                 pg_catalog.has_table_privilege(
                   r.oid,
                   c.oid,
                   'INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER,REFERENCES,MAINTAIN'
                 )
                 OR pg_catalog.has_table_privilege(r.oid, c.oid, 'SELECT WITH GRANT OPTION')
                 OR pg_catalog.has_any_column_privilege(
                   r.oid,
                   c.oid,
                   'INSERT,UPDATE,REFERENCES'
                 )
                 OR pg_catalog.has_any_column_privilege(
                   r.oid,
                   c.oid,
                   'SELECT WITH GRANT OPTION'
                 )
               ))
           )
       )
       AND NOT EXISTS (
         SELECT 1
         FROM pg_catalog.pg_proc p
         JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
         WHERE pg_catalog.has_function_privilege(r.oid, p.oid, 'EXECUTE')
           AND (
             (n.nspname = 'control'
               AND p.proname NOT IN ('allowed', 'check_read', 'forward_bound'))
             OR (n.nspname = 'app'
               AND p.proname IN (
                 'emit',
                 'importing',
                 'guard_write',
                 'mark_first',
                 'session_metadata',
                 'memory_source_hash',
                 'library_retire_matters',
                 'library_automatic_content'
               ))
           )
       )
   )
";

pub(super) struct RawStream {
    pub workspace_key: String,
    pub generation: String,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub batch_id: String,
    pub checkpoint: Value,
}

pub(super) struct RawReceipt {
    pub batch: Value,
    pub receipt: String,
    pub committed_at_ms: i64,
}

fn map_shadow_err(op: &'static str, table: Option<&str>, err: sqlx::Error) -> wire::Failure {
    let sqlstate = err
        .as_database_error()
        .and_then(|e| e.code())
        .map(|c| c.into_owned());
    let failure = map_sqlx_error(err);
    diag::emit(diag::Diagnostic {
        stage: "shadow.read",
        failure,
        anomaly: None,
        kind: None,
        op: Some(op),
        table,
        sqlstate: sqlstate.as_deref(),
        detail: if sqlstate.is_some() {
            Some("pg_error")
        } else {
            Some("shadow_query_failed")
        },
    });
    failure
}

pub(super) async fn read(pool: &PgPool, binding: &wire::Binding) -> wire::Result<View> {
    if !binding.valid() {
        return Err(wire::Failure::Binding);
    }

    let mut tx = pool
        .begin()
        .await
        .map_err(|e| map_shadow_err("BEGIN", None, e))?;
    configure_read_tx(&mut tx, binding.target_wid).await?;
    verify_shadow_guard(&mut tx, binding).await?;

    let stream = load_stream(&mut tx, binding.target_wid).await?;
    let receipt = load_receipt(&mut tx, binding.target_wid, &stream.batch_id).await?;
    let (batch, proof) = verify_stream_and_receipt(binding, stream, receipt)?;

    let expected_blocks = check_block_capacity(&mut tx, binding.target_wid).await?;
    let blocks = load_blocks(&mut tx, binding.target_wid, expected_blocks).await?;
    verify_blocks_for_batch(&batch, &blocks, expected_blocks)?;

    tx.commit()
        .await
        .map_err(|e| map_shadow_err("COMMIT", None, e))?;
    Ok(View {
        batch,
        proof,
        blocks,
    })
}

async fn configure_read_tx(tx: &mut Transaction<'_, Postgres>, wid: Uuid) -> wire::Result<()> {
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut **tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query("SET LOCAL statement_timeout = '180000'")
        .execute(&mut **tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query("SET LOCAL lock_timeout = '1000'")
        .execute(&mut **tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query("SELECT pg_catalog.set_config('app.wid', $1, true)")
        .bind(wid.to_string())
        .execute(&mut **tx)
        .await
        .map_err(map_sqlx_error)?;
    Ok(())
}

async fn verify_shadow_guard(
    tx: &mut Transaction<'_, Postgres>,
    binding: &wire::Binding,
) -> wire::Result<()> {
    let schema_ready: bool = sqlx::query_scalar(SHADOW_SCHEMA_SQL)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| map_shadow_err("SELECT", Some("control.forward_stream"), e))?;
    if !schema_ready {
        return Err(wire::Failure::Schema);
    }

    let role_ok: bool = sqlx::query_scalar(SHADOW_ROLE_GUARD_SQL)
        .bind(binding.target_wid)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| map_shadow_err("SELECT", Some("control.principal"), e))?;
    if !role_ok {
        diag::emit(diag::Diagnostic {
            stage: "shadow.read",
            failure: wire::Failure::Permission,
            anomaly: None,
            kind: None,
            op: Some("VERIFY"),
            table: Some("control.principal"),
            sqlstate: None,
            detail: Some("shadow_role_guard_failed"),
        });
        return Err(wire::Failure::Permission);
    }

    let bound: bool =
        sqlx::query_scalar("SELECT control.forward_bound($1, $2, $3, $4, $5, 'shadow')")
            .bind(binding.target_wid)
            .bind(&binding.workspace_key)
            .bind(&binding.generation)
            .bind(binding.cut_id)
            .bind(binding.cut_epoch)
            .fetch_one(&mut **tx)
            .await
            .map_err(|e| map_shadow_err("SELECT", Some("control.forward_stream"), e))?;
    if !bound {
        diag::emit(diag::Diagnostic {
            stage: "shadow.read",
            failure: wire::Failure::Binding,
            anomaly: None,
            kind: None,
            op: Some("VERIFY"),
            table: Some("control.forward_stream"),
            sqlstate: None,
            detail: Some("shadow_forward_bound_failed"),
        });
        return Err(wire::Failure::Binding);
    }
    Ok(())
}

async fn load_stream(tx: &mut Transaction<'_, Postgres>, wid: Uuid) -> wire::Result<RawStream> {
    let row: Option<(String, String, Uuid, i64, String, Value)> = sqlx::query_as(
        "SELECT workspace_key, generation, cut_id, cut_epoch, batch_id, checkpoint
         FROM control.forward_stream
         WHERE wid = $1",
    )
    .bind(wid)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_sqlx_error)?;

    let Some((workspace_key, generation, cut_id, cut_epoch, batch_id, checkpoint)) = row else {
        return Err(wire::Failure::UnknownCommit);
    };
    Ok(RawStream {
        workspace_key,
        generation,
        cut_id,
        cut_epoch,
        batch_id,
        checkpoint,
    })
}

async fn load_receipt(
    tx: &mut Transaction<'_, Postgres>,
    wid: Uuid,
    batch_id: &str,
) -> wire::Result<RawReceipt> {
    if !progress::valid_hex(batch_id, 64) {
        return Err(wire::Failure::Integrity);
    }
    let row: Option<(Value, String, i64)> = sqlx::query_as(
        "SELECT batch, receipt, committed_at_ms
         FROM control.forward_receipt
         WHERE wid = $1 AND batch_id = $2",
    )
    .bind(wid)
    .bind(batch_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_sqlx_error)?;

    let Some((batch, receipt, committed_at_ms)) = row else {
        return Err(wire::Failure::Integrity);
    };
    Ok(RawReceipt {
        batch,
        receipt,
        committed_at_ms,
    })
}

async fn check_block_capacity(
    tx: &mut Transaction<'_, Postgres>,
    wid: Uuid,
) -> wire::Result<usize> {
    let (count, min_len, max_len, total_len): (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT count(*)::bigint,
                coalesce(min(pg_catalog.octet_length(ciphertext)), 0)::bigint,
                coalesce(max(pg_catalog.octet_length(ciphertext)), 0)::bigint,
                coalesce(sum(pg_catalog.octet_length(ciphertext)), 0)::bigint
         FROM control.forward_block
         WHERE wid = $1",
    )
    .bind(wid)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_sqlx_error)?;
    check_capacity_summary(count, min_len, max_len, total_len)
}

async fn load_blocks(
    tx: &mut Transaction<'_, Postgres>,
    wid: Uuid,
    expected_blocks: usize,
) -> wire::Result<Vec<wire::Block>> {
    let mut blocks = Vec::with_capacity(expected_blocks);
    let mut total_bytes = 0usize;
    {
        let mut rows = sqlx::query_as::<_, (String, i64, i64, String, String)>(
            r#"SELECT projection, part, rows_count, digest, ciphertext
               FROM control.forward_block
               WHERE wid = $1
               ORDER BY projection COLLATE "C" ASC, part ASC
               LIMIT $2"#,
        )
        .bind(wid)
        .bind((MAX_BLOCKS + 1) as i64)
        .fetch(&mut **tx);

        while let Some((projection, part, rows_count, digest, ciphertext)) =
            rows.try_next().await.map_err(map_sqlx_error)?
        {
            if blocks.len() >= MAX_BLOCKS {
                return Err(wire::Failure::Capacity);
            }
            let len = ciphertext.len();
            if len == 0 {
                return Err(wire::Failure::Integrity);
            }
            if len > MAX_BLOCK_BYTES {
                return Err(wire::Failure::Capacity);
            }
            total_bytes = total_bytes
                .checked_add(len)
                .ok_or(wire::Failure::Capacity)?;
            if total_bytes > MAX_TOTAL_BYTES {
                return Err(wire::Failure::Capacity);
            }
            blocks.push(wire::Block {
                projection,
                part,
                rows: rows_count,
                digest,
                ciphertext,
            });
        }
    }
    Ok(blocks)
}

pub(super) fn check_capacity_summary(
    count: i64,
    min_len: i64,
    max_len: i64,
    total_len: i64,
) -> wire::Result<usize> {
    if count <= 0 || min_len <= 0 || max_len <= 0 || total_len <= 0 {
        return Err(wire::Failure::Integrity);
    }
    let count = usize::try_from(count).map_err(|_| wire::Failure::Capacity)?;
    let max_len = usize::try_from(max_len).map_err(|_| wire::Failure::Capacity)?;
    let total_len = usize::try_from(total_len).map_err(|_| wire::Failure::Capacity)?;
    if count > MAX_BLOCKS || max_len > MAX_BLOCK_BYTES || total_len > MAX_TOTAL_BYTES {
        return Err(wire::Failure::Capacity);
    }
    Ok(count)
}

pub(super) fn verify_stream_and_receipt(
    binding: &wire::Binding,
    stream: RawStream,
    receipt: RawReceipt,
) -> wire::Result<(wire::Batch, progress::TargetCommitProof)> {
    if !binding.valid() {
        return Err(wire::Failure::Binding);
    }
    if stream.workspace_key != binding.workspace_key
        || stream.generation != binding.generation
        || stream.cut_id != binding.cut_id
        || stream.cut_epoch != binding.cut_epoch
    {
        return Err(wire::Failure::Binding);
    }
    if !progress::valid_hex(&stream.batch_id, 64)
        || !progress::valid_hex(&receipt.receipt, 64)
        || receipt.committed_at_ms <= 0
    {
        return Err(wire::Failure::Integrity);
    }

    let stream_checkpoint: Checkpoint =
        serde_json::from_value(stream.checkpoint).map_err(|_| wire::Failure::Integrity)?;
    if !binding.matches(&stream_checkpoint) {
        return Err(wire::Failure::Binding);
    }

    let batch: wire::Batch =
        serde_json::from_value(receipt.batch).map_err(|_| wire::Failure::Integrity)?;
    if batch.binding != *binding {
        return Err(wire::Failure::Binding);
    }
    if batch.checkpoint != stream_checkpoint || !progress::valid_hex(&batch.payload_digest, 64) {
        return Err(wire::Failure::Integrity);
    }
    let computed_id = batch.id().map_err(|_| wire::Failure::Integrity)?;
    if computed_id != stream.batch_id {
        return Err(wire::Failure::Integrity);
    }

    let proof = progress::TargetCommitProof {
        workspace_key: binding.workspace_key.clone(),
        generation: binding.generation.clone(),
        target_wid: binding.target_wid,
        batch_id: stream.batch_id,
        target_checkpoint: batch.checkpoint.clone(),
        payload_digest: batch.payload_digest.clone(),
        target_commit_receipt: receipt.receipt,
        committed_at_ms: receipt.committed_at_ms,
        expected_version: None,
    };
    Ok((batch, proof))
}

/// Validates the complete current shadow block image against contract invariants.
///
/// For `BatchKind::Baseline`, the full shadow image IS the batch, so its digest
/// must equal `batch.payload_digest`. For `BatchKind::Incremental`, `blocks`
/// contains all current projections (changed + unchanged) while
/// `batch.payload_digest` only covers the delta projections replaced by that
/// batch, so we verify full-image structural/ordering/capacity integrity without
/// comparing the full image digest against the incremental delta digest.
pub(super) fn verify_blocks_for_batch(
    batch: &wire::Batch,
    blocks: &[wire::Block],
    expected_count: usize,
) -> wire::Result<()> {
    if blocks.len() != expected_count || blocks.is_empty() {
        return Err(wire::Failure::Integrity);
    }
    let full_digest = wire::payload_digest(blocks)?;
    if batch.kind() == BatchKind::Baseline && full_digest != batch.payload_digest {
        return Err(wire::Failure::Integrity);
    }
    Ok(())
}

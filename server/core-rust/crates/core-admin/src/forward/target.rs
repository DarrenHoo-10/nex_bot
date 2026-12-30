//! PostgreSQL encrypted shadow storage writer and independent post-commit
//! receipt lookup for forward-only migration (`control.forward_*`).
//!
//! Writes strictly to `control.forward_{stream,block,receipt}` under the pinned
//! `import` principal, never touches `app.*`, never uses `BYPASSRLS` or
//! `SET SESSION AUTHORIZATION`, and never treats an uncertain commit as success.

use super::{
    Checkpoint, diag,
    progress::{self, BatchKind},
    wire::{self, Failure},
};
use ring::digest::{Context, SHA256};
use sqlx::{PgConnection, PgPool, types::Json};
use std::fmt::Write;
use uuid::Uuid;

const LOCK_TIMEOUT_SQL: &str = "SET LOCAL lock_timeout = '2000ms'";
const APPLY_STATEMENT_TIMEOUT_SQL: &str = "SET LOCAL statement_timeout = '180000ms'";
const LOOKUP_STATEMENT_TIMEOUT_SQL: &str = "SET LOCAL statement_timeout = '30000ms'";
const SYNC_COMMIT_SQL: &str = "SET LOCAL synchronous_commit = 'on'";

/// Atomically applies one validated forward-migration shadow image into
/// `control.forward_{block,receipt,stream}` for a dedicated `IMPORTING` shadow
/// workspace and independently reads back the durable commit receipt after
/// PostgreSQL `COMMIT` succeeds.
///
/// - Baseline (`base == None`): requires an empty, unimported target workspace.
/// - Incremental (`base == Some(prior)`): performs full CAS against
///   `control.forward_stream.checkpoint == prior` under an exclusive
///   `control.authority` lock.
/// - Duplicate already-committed batch: idempotently returns the original
///   receipt after verifying full batch equality (including `batch.id()` and
///   `payload_digest`).
/// - Uncertain commit outcome (transport/EOF error on `COMMIT`): returns
///   `Err(Failure::UnknownCommit)` so callers reconcile via [`lookup`] without
///   assuming success or blindly overwriting.
pub(crate) async fn apply(
    pool: &PgPool,
    image: &wire::Image,
) -> wire::Result<progress::TargetCommitProof> {
    let batch = &image.batch;
    let batch_id = batch.id()?;
    let actual_payload_digest = wire::payload_digest(&image.blocks)?;
    if actual_payload_digest != batch.payload_digest {
        return Err(Failure::Integrity);
    }

    let groups = group_projections(&image.blocks)?;
    let batch_json = serde_json::to_value(batch).map_err(|_| Failure::Invalid)?;
    let checkpoint_json = serde_json::to_value(&batch.checkpoint).map_err(|_| Failure::Invalid)?;

    let batch_kind = batch.kind();
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| map_db_error_at("target.apply", "BEGIN", None, Some(batch_kind), e))?;
    sqlx::query(LOCK_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(|e| map_db_error_at("target.apply", "SET", None, Some(batch_kind), e))?;
    sqlx::query(APPLY_STATEMENT_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(|e| map_db_error_at("target.apply", "SET", None, Some(batch_kind), e))?;
    sqlx::query(SYNC_COMMIT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(|e| map_db_error_at("target.apply", "SET", None, Some(batch_kind), e))?;

    let wid = batch.binding.target_wid;
    bind_wid(&mut tx, wid).await?;

    // Verify the live session is the pinned `import` principal before locking.
    let (same_user, not_recovery, is_import): (bool, bool, bool) = sqlx::query_as(
        "SELECT session_user = current_user, NOT pg_is_in_recovery(), control.allowed($1, ARRAY['import'])",
    )
    .bind(wid)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| map_db_error_at("target.apply", "SELECT", Some("control.principal"), Some(batch_kind), e))?;
    if !same_user || !is_import {
        diag::emit(diag::Diagnostic {
            stage: "target.apply",
            failure: Failure::Permission,
            anomaly: None,
            kind: Some(batch_kind),
            op: Some("VERIFY"),
            table: Some("control.principal"),
            sqlstate: None,
            detail: Some("import_principal_denied"),
        });
        return Err(Failure::Permission);
    }
    if !not_recovery {
        return Err(Failure::Storage);
    }

    // Lock control.authority FOR UPDATE and verify workspace/cut/phase/stream binding.
    let locked: bool = sqlx::query_scalar("SELECT control.forward_lock($1, $2, $3, $4, $5)")
        .bind(wid)
        .bind(&batch.binding.workspace_key)
        .bind(&batch.binding.generation)
        .bind(batch.binding.cut_id)
        .bind(batch.binding.cut_epoch)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| map_db_error_at("target.apply", "LOCK", Some("control.authority"), Some(batch_kind), e))?;
    if !locked {
        diag::emit(diag::Diagnostic {
            stage: "target.apply",
            failure: Failure::Binding,
            anomaly: None,
            kind: Some(batch_kind),
            op: Some("LOCK"),
            table: Some("control.authority"),
            sqlstate: None,
            detail: Some("forward_lock_denied"),
        });
        return Err(Failure::Binding);
    }

    // Idempotent duplicate check under the authority lock.
    if let Some((stored_batch, stored_receipt, stored_at_ms)) =
        fetch_receipt(&mut tx, wid, &batch_id).await?
    {
        verify_stored_receipt(
            batch,
            &batch_id,
            stored_batch,
            &stored_receipt,
            stored_at_ms,
        )?;
        verify_stream_binding_exists(&mut tx, &batch.binding).await?;
        tx.rollback().await.map_err(map_db_error)?;
        let confirmed = lookup(pool, batch).await?.ok_or(Failure::Integrity)?;
        if confirmed.target_commit_receipt != stored_receipt
            || confirmed.committed_at_ms != stored_at_ms
        {
            return Err(Failure::Integrity);
        }
        return Ok(confirmed);
    }

    // Strict baseline vs incremental CAS on control.forward_stream.
    let existing_stream: Option<StreamRow> = sqlx::query_as(
        "SELECT workspace_key, generation, cut_id, cut_epoch, batch_id, checkpoint
         FROM control.forward_stream
         WHERE wid = $1
         FOR UPDATE",
    )
    .bind(wid)
    .fetch_optional(&mut *tx)
    .await
    .map_err(map_db_error)?;

    let prior_batch_id = match (&batch.base, existing_stream) {
        (None, Some(_)) => {
            diag::emit(diag::Diagnostic {
                stage: "target.apply",
                failure: Failure::Conflict,
                anomaly: None,
                kind: Some(batch_kind),
                op: Some("SELECT"),
                table: Some("control.forward_stream"),
                sqlstate: None,
                detail: Some("baseline_stream_already_exists"),
            });
            return Err(Failure::Conflict);
        }
        (None, None) => {
            let non_empty: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM control.forward_block WHERE wid = $1)
                     OR EXISTS(SELECT 1 FROM control.forward_receipt WHERE wid = $1)",
            )
            .bind(wid)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| map_db_error_at("target.apply", "SELECT", Some("control.forward_block"), Some(batch_kind), e))?;
            if non_empty {
                diag::emit(diag::Diagnostic {
                    stage: "target.apply",
                    failure: Failure::Conflict,
                    anomaly: None,
                    kind: Some(batch_kind),
                    op: Some("SELECT"),
                    table: Some("control.forward_block"),
                    sqlstate: None,
                    detail: Some("baseline_target_non_empty"),
                });
                return Err(Failure::Conflict);
            }
            None
        }
        (Some(_), None) => {
            diag::emit(diag::Diagnostic {
                stage: "target.apply",
                failure: Failure::Conflict,
                anomaly: None,
                kind: Some(batch_kind),
                op: Some("SELECT"),
                table: Some("control.forward_stream"),
                sqlstate: None,
                detail: Some("incremental_missing_baseline_stream"),
            });
            return Err(Failure::Conflict);
        }
        (Some(expected_base), Some(stream)) => {
            if !stream.matches_binding(&batch.binding) {
                diag::emit(diag::Diagnostic {
                    stage: "target.apply",
                    failure: Failure::Binding,
                    anomaly: None,
                    kind: Some(batch_kind),
                    op: Some("VERIFY"),
                    table: Some("control.forward_stream"),
                    sqlstate: None,
                    detail: Some("stream_binding_mismatch"),
                });
                return Err(Failure::Binding);
            }
            let current_cp: Checkpoint =
                serde_json::from_value(stream.checkpoint.0).map_err(|_| Failure::Integrity)?;
            if current_cp != *expected_base || !batch.checkpoint.advances(&current_cp) {
                diag::emit(diag::Diagnostic {
                    stage: "target.apply",
                    failure: Failure::Conflict,
                    anomaly: None,
                    kind: Some(batch_kind),
                    op: Some("VERIFY"),
                    table: Some("control.forward_stream"),
                    sqlstate: None,
                    detail: Some("stream_cas_mismatch"),
                });
                return Err(Failure::Conflict);
            }
            let prior_receipt_exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM control.forward_receipt WHERE wid = $1 AND batch_id = $2)",
            )
            .bind(wid)
            .bind(&stream.batch_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| map_db_error_at("target.apply", "SELECT", Some("control.forward_receipt"), Some(batch_kind), e))?;
            if !prior_receipt_exists {
                diag::emit(diag::Diagnostic {
                    stage: "target.apply",
                    failure: Failure::Integrity,
                    anomaly: None,
                    kind: Some(batch_kind),
                    op: Some("VERIFY"),
                    table: Some("control.forward_receipt"),
                    sqlstate: None,
                    detail: Some("prior_receipt_missing"),
                });
                return Err(Failure::Integrity);
            }
            Some(stream.batch_id)
        }
    };

    // Serially replace every affected projection (including empty part=0,rows=0 projections)
    // and read back metadata + SHA-256 of ciphertext before committing.
    for (projection, blocks) in groups {
        replace_and_verify_projection(&mut tx, wid, batch_kind, projection, blocks).await?;
    }

    let (xid_text, committed_at_ms): (String, i64) = sqlx::query_as(
        "SELECT pg_current_xact_id()::text, floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| map_db_error_at("target.apply", "SELECT", None, Some(batch_kind), e))?;
    if xid_text.is_empty() || committed_at_ms <= 0 {
        return Err(Failure::Integrity);
    }

    let receipt = compute_receipt(batch, &batch_id, &xid_text, committed_at_ms)?;

    sqlx::query(
        "INSERT INTO control.forward_receipt (wid, batch_id, batch, receipt, committed_at_ms)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(wid)
    .bind(&batch_id)
    .bind(Json(batch_json))
    .bind(&receipt)
    .bind(committed_at_ms)
    .execute(&mut *tx)
    .await
    .map_err(|e| map_db_error_at("target.apply", "INSERT", Some("control.forward_receipt"), Some(batch_kind), e))?;

    match prior_batch_id {
        None => {
            sqlx::query(
                "INSERT INTO control.forward_stream (
                    wid, workspace_key, generation, cut_id, cut_epoch, batch_id, checkpoint
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(wid)
            .bind(&batch.binding.workspace_key)
            .bind(&batch.binding.generation)
            .bind(batch.binding.cut_id)
            .bind(batch.binding.cut_epoch)
            .bind(&batch_id)
            .bind(Json(checkpoint_json))
            .execute(&mut *tx)
            .await
            .map_err(|e| map_db_error_at("target.apply", "INSERT", Some("control.forward_stream"), Some(batch_kind), e))?;
        }
        Some(prev_id) => {
            let result = sqlx::query(
                "UPDATE control.forward_stream
                 SET batch_id = $2, checkpoint = $3
                 WHERE wid = $1
                   AND workspace_key = $4
                   AND generation = $5
                   AND cut_id = $6
                   AND cut_epoch = $7
                   AND batch_id = $8",
            )
            .bind(wid)
            .bind(&batch_id)
            .bind(Json(checkpoint_json))
            .bind(&batch.binding.workspace_key)
            .bind(&batch.binding.generation)
            .bind(batch.binding.cut_id)
            .bind(batch.binding.cut_epoch)
            .bind(&prev_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| map_db_error_at("target.apply", "UPDATE", Some("control.forward_stream"), Some(batch_kind), e))?;
            if result.rows_affected() != 1 {
                diag::emit(diag::Diagnostic {
                    stage: "target.apply",
                    failure: Failure::Conflict,
                    anomaly: None,
                    kind: Some(batch_kind),
                    op: Some("UPDATE"),
                    table: Some("control.forward_stream"),
                    sqlstate: None,
                    detail: Some("stream_update_rows_affected"),
                });
                return Err(Failure::Conflict);
            }
        }
    }

    // Commit and distinguish definitive DB rollbacks from ambiguous transport failures.
    tx.commit()
        .await
        .map_err(|e| map_commit_error_at("target.apply", Some(batch_kind), e))?;

    // Independent post-COMMIT verification in a fresh read-only transaction.
    let confirmed = match lookup(pool, batch).await {
        Ok(Some(proof)) => proof,
        Ok(None) => return Err(Failure::Integrity),
        Err(Failure::Busy | Failure::Storage | Failure::UnknownCommit) => {
            return Err(Failure::UnknownCommit);
        }
        Err(other) => return Err(other),
    };

    if confirmed.target_commit_receipt != receipt
        || confirmed.committed_at_ms != committed_at_ms
        || confirmed.batch_id != batch_id
        || confirmed.payload_digest != batch.payload_digest
        || confirmed.target_checkpoint != batch.checkpoint
        || confirmed.expected_version.is_some()
    {
        return Err(Failure::Integrity);
    }

    Ok(confirmed)
}

/// Independently queries `control.forward_receipt` in a fresh read-only
/// transaction to verify whether `batch` has durably committed. Callable by
/// either the pinned `import` or `shadow` principal; never mutates state.
pub(crate) async fn lookup(
    pool: &PgPool,
    batch: &wire::Batch,
) -> wire::Result<Option<progress::TargetCommitProof>> {
    let batch_id = batch.id()?;
    let wid = batch.binding.target_wid;

    let mut tx = pool.begin().await.map_err(map_db_error)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(map_db_error)?;
    sqlx::query(LOCK_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_db_error)?;
    sqlx::query(LOOKUP_STATEMENT_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_db_error)?;
    bind_wid(&mut tx, wid).await?;

    let (same_user, is_import, is_shadow): (bool, bool, bool) = sqlx::query_as(
        "SELECT session_user = current_user,
                control.allowed($1, ARRAY['import']),
                control.allowed($1, ARRAY['shadow'])",
    )
    .bind(wid)
    .fetch_one(&mut *tx)
    .await
    .map_err(map_db_error)?;
    let purpose = if same_user && is_import {
        "import"
    } else if same_user && is_shadow {
        "shadow"
    } else {
        return Err(Failure::Permission);
    };

    let bound: bool = sqlx::query_scalar("SELECT control.forward_bound($1, $2, $3, $4, $5, $6)")
        .bind(wid)
        .bind(&batch.binding.workspace_key)
        .bind(&batch.binding.generation)
        .bind(batch.binding.cut_id)
        .bind(batch.binding.cut_epoch)
        .bind(purpose)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db_error)?;
    if !bound {
        return Err(Failure::Binding);
    }

    let row = fetch_receipt(&mut tx, wid, &batch_id).await?;
    let Some((stored_batch, receipt, committed_at_ms)) = row else {
        tx.commit().await.map_err(map_db_error)?;
        return Ok(None);
    };

    verify_stored_receipt(batch, &batch_id, stored_batch, &receipt, committed_at_ms)?;
    verify_stream_binding_exists(&mut tx, &batch.binding).await?;
    tx.commit().await.map_err(map_db_error)?;

    Ok(Some(progress::TargetCommitProof {
        workspace_key: batch.binding.workspace_key.clone(),
        generation: batch.binding.generation.clone(),
        target_wid: batch.binding.target_wid,
        batch_id,
        target_checkpoint: batch.checkpoint.clone(),
        payload_digest: batch.payload_digest.clone(),
        target_commit_receipt: receipt,
        committed_at_ms,
        expected_version: None,
    }))
}

struct StreamRow {
    workspace_key: String,
    generation: String,
    cut_id: Uuid,
    cut_epoch: i64,
    batch_id: String,
    checkpoint: Json<serde_json::Value>,
}

impl sqlx::FromRow<'_, sqlx::postgres::PgRow> for StreamRow {
    fn from_row(row: &sqlx::postgres::PgRow) -> std::result::Result<Self, sqlx::Error> {
        use sqlx::Row;
        Ok(Self {
            workspace_key: row.try_get("workspace_key")?,
            generation: row.try_get("generation")?,
            cut_id: row.try_get("cut_id")?,
            cut_epoch: row.try_get("cut_epoch")?,
            batch_id: row.try_get("batch_id")?,
            checkpoint: row.try_get("checkpoint")?,
        })
    }
}

impl StreamRow {
    fn matches_binding(&self, binding: &wire::Binding) -> bool {
        self.workspace_key == binding.workspace_key
            && self.generation == binding.generation
            && self.cut_id == binding.cut_id
            && self.cut_epoch == binding.cut_epoch
    }
}

async fn bind_wid(conn: &mut PgConnection, wid: Uuid) -> wire::Result<()> {
    sqlx::query("SELECT set_config('app.wid', $1, true)")
        .bind(wid.to_string())
        .execute(conn)
        .await
        .map_err(map_db_error)?;
    Ok(())
}

async fn fetch_receipt(
    conn: &mut PgConnection,
    wid: Uuid,
    batch_id: &str,
) -> wire::Result<Option<(Json<serde_json::Value>, String, i64)>> {
    sqlx::query_as(
        "SELECT batch, receipt, committed_at_ms
         FROM control.forward_receipt
         WHERE wid = $1 AND batch_id = $2",
    )
    .bind(wid)
    .bind(batch_id)
    .fetch_optional(conn)
    .await
    .map_err(map_db_error)
}

async fn verify_stream_binding_exists(
    conn: &mut PgConnection,
    binding: &wire::Binding,
) -> wire::Result<()> {
    let matches: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM control.forward_stream
            WHERE wid = $1
              AND workspace_key = $2
              AND generation = $3
              AND cut_id = $4
              AND cut_epoch = $5
        )",
    )
    .bind(binding.target_wid)
    .bind(&binding.workspace_key)
    .bind(&binding.generation)
    .bind(binding.cut_id)
    .bind(binding.cut_epoch)
    .fetch_one(conn)
    .await
    .map_err(map_db_error)?;
    if !matches {
        return Err(Failure::Integrity);
    }
    Ok(())
}

fn verify_stored_receipt(
    expected_batch: &wire::Batch,
    expected_batch_id: &str,
    stored_batch_json: Json<serde_json::Value>,
    stored_receipt: &str,
    committed_at_ms: i64,
) -> wire::Result<()> {
    if !progress::valid_hex(stored_receipt, 64) || committed_at_ms <= 0 {
        return Err(Failure::Integrity);
    }
    let stored_batch: wire::Batch =
        serde_json::from_value(stored_batch_json.0).map_err(|_| Failure::Integrity)?;
    let stored_id = stored_batch.id().map_err(|_| Failure::Integrity)?;
    if stored_id != expected_batch_id || stored_batch != *expected_batch {
        return Err(Failure::Integrity);
    }
    Ok(())
}

fn group_projections(blocks: &[wire::Block]) -> wire::Result<Vec<(&str, &[wire::Block])>> {
    if blocks.is_empty() {
        return Err(Failure::Capacity);
    }
    let mut groups = Vec::new();
    let mut start = 0usize;
    while start < blocks.len() {
        let name = blocks[start].projection.as_str();
        let mut end = start + 1;
        while end < blocks.len() && blocks[end].projection == name {
            end += 1;
        }
        groups.push((name, &blocks[start..end]));
        start = end;
    }
    Ok(groups)
}

async fn replace_and_verify_projection(
    conn: &mut PgConnection,
    wid: Uuid,
    batch_kind: BatchKind,
    projection: &str,
    blocks: &[wire::Block],
) -> wire::Result<()> {
    sqlx::query("DELETE FROM control.forward_block WHERE wid = $1 AND projection = $2")
        .bind(wid)
        .bind(projection)
        .execute(&mut *conn)
        .await
        .map_err(|e| map_db_error_at("target.block", "DELETE", Some(projection), Some(batch_kind), e))?;

    let mut expected_cipher_hashes = Vec::with_capacity(blocks.len());
    for block in blocks {
        sqlx::query(
            "INSERT INTO control.forward_block (wid, projection, part, rows_count, digest, ciphertext)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(wid)
        .bind(projection)
        .bind(block.part)
        .bind(block.rows)
        .bind(&block.digest)
        .bind(&block.ciphertext)
        .execute(&mut *conn)
        .await
        .map_err(|e| map_db_error_at("target.block", "INSERT", Some(projection), Some(batch_kind), e))?;
        expected_cipher_hashes.push(sha256_hex(block.ciphertext.as_bytes())?);
    }

    let readback: Vec<(i64, i64, String, i64, String)> = sqlx::query_as(
        "SELECT part, rows_count, digest, octet_length(ciphertext)::bigint,
                encode(sha256(convert_to(ciphertext, 'UTF8')), 'hex')
         FROM control.forward_block
         WHERE wid = $1 AND projection = $2
         ORDER BY part ASC",
    )
    .bind(wid)
    .bind(projection)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| map_db_error_at("target.block", "SELECT", Some(projection), Some(batch_kind), e))?;

    if readback.len() != blocks.len() {
        diag::emit(diag::Diagnostic {
            stage: "target.block",
            failure: Failure::Integrity,
            anomaly: None,
            kind: Some(batch_kind),
            op: Some("VERIFY"),
            table: Some(projection),
            sqlstate: None,
            detail: Some("readback_count_mismatch"),
        });
        return Err(Failure::Integrity);
    }
    for ((part, rows_count, digest, byte_len, cipher_sha), (block, expected_sha)) in readback
        .iter()
        .zip(blocks.iter().zip(expected_cipher_hashes.iter()))
    {
        let expected_len = i64::try_from(block.ciphertext.len()).map_err(|_| Failure::Capacity)?;
        if *part != block.part
            || *rows_count != block.rows
            || digest != &block.digest
            || *byte_len != expected_len
            || cipher_sha != expected_sha
        {
            diag::emit(diag::Diagnostic {
                stage: "target.block",
                failure: Failure::Integrity,
                anomaly: None,
                kind: Some(batch_kind),
                op: Some("VERIFY"),
                table: Some(projection),
                sqlstate: None,
                detail: Some("readback_content_mismatch"),
            });
            return Err(Failure::Integrity);
        }
    }
    Ok(())
}

fn compute_receipt(
    batch: &wire::Batch,
    batch_id: &str,
    xid_text: &str,
    committed_at_ms: i64,
) -> wire::Result<String> {
    let mut hash = Context::new(&SHA256);
    hash.update(b"nex.forward.target.receipt.v1\0");
    hash.update(batch.binding.workspace_key.as_bytes());
    hash.update(b"\0");
    hash.update(batch.binding.generation.as_bytes());
    hash.update(b"\0");
    hash.update(batch.binding.target_wid.to_string().as_bytes());
    hash.update(b"\0");
    hash.update(batch.binding.cut_id.to_string().as_bytes());
    hash.update(b"\0");
    hash.update(&batch.binding.cut_epoch.to_be_bytes());
    hash.update(batch_id.as_bytes());
    hash.update(b"\0");
    hash.update(batch.payload_digest.as_bytes());
    hash.update(b"\0");
    match &batch.base {
        None => hash.update(&[0]),
        Some(base) => {
            hash.update(&[1]);
            hash.update(&base.core.schema_version.to_be_bytes());
            hash.update(&base.core.seq.to_be_bytes());
            hash.update(&base.runtime.schema_version.to_be_bytes());
            hash.update(&base.runtime.seq.to_be_bytes());
        }
    }
    hash.update(&batch.checkpoint.core.schema_version.to_be_bytes());
    hash.update(&batch.checkpoint.core.seq.to_be_bytes());
    hash.update(&batch.checkpoint.runtime.schema_version.to_be_bytes());
    hash.update(&batch.checkpoint.runtime.seq.to_be_bytes());
    hash.update(xid_text.as_bytes());
    hash.update(b"\0");
    hash.update(&committed_at_ms.to_be_bytes());
    encode_hex(hash.finish().as_ref())
}

fn sha256_hex(bytes: &[u8]) -> wire::Result<String> {
    let mut hash = Context::new(&SHA256);
    hash.update(bytes);
    encode_hex(hash.finish().as_ref())
}

fn encode_hex(bytes: &[u8]) -> wire::Result<String> {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(out, "{b:02x}").map_err(|_| Failure::Integrity)?;
    }
    Ok(out)
}

fn map_db_error_at(
    stage: &'static str,
    op: &'static str,
    table: Option<&str>,
    kind: Option<BatchKind>,
    error: sqlx::Error,
) -> Failure {
    let sqlstate = error
        .as_database_error()
        .and_then(|e| e.code())
        .map(|c| c.into_owned());
    let detail = if matches!(error, sqlx::Error::PoolTimedOut) {
        Some("pool_timeout")
    } else if sqlstate.is_some() {
        Some("pg_error")
    } else {
        Some("transport_or_client_error")
    };
    let failure = map_db_error(error);
    diag::emit(diag::Diagnostic {
        stage,
        failure,
        anomaly: None,
        kind,
        op: Some(op),
        table,
        sqlstate: sqlstate.as_deref(),
        detail,
    });
    failure
}

fn map_commit_error_at(
    stage: &'static str,
    kind: Option<BatchKind>,
    error: sqlx::Error,
) -> Failure {
    let sqlstate = error
        .as_database_error()
        .and_then(|e| e.code())
        .map(|c| c.into_owned());
    let detail = if sqlstate.is_some() {
        Some("pg_commit_rejected")
    } else {
        Some("commit_outcome_unknown")
    };
    let failure = map_commit_error(error);
    diag::emit(diag::Diagnostic {
        stage,
        failure,
        anomaly: None,
        kind,
        op: Some("COMMIT"),
        table: None,
        sqlstate: sqlstate.as_deref(),
        detail,
    });
    failure
}

fn map_db_error(error: sqlx::Error) -> Failure {
    if matches!(error, sqlx::Error::PoolTimedOut) {
        return Failure::Busy;
    }
    match error.as_database_error().and_then(|e| e.code()).as_deref() {
        Some("42501") => Failure::Permission,
        Some("P7001") => Failure::Binding,
        Some("23505") => Failure::Conflict,
        Some("23503" | "23514" | "22P02" | "22023") => Failure::Integrity,
        Some("55P03" | "40P01" | "40001" | "57014" | "25P03" | "25P04") => Failure::Busy,
        _ => Failure::Storage,
    }
}

fn map_commit_error(error: sqlx::Error) -> Failure {
    if error.as_database_error().is_some() {
        map_db_error(error)
    } else {
        Failure::UnknownCommit
    }
}

#[cfg(test)]
mod tests;

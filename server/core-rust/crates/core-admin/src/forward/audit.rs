//! Independent read-only reconciliation for forward-only shadow migration (R449 B4).
//!
//! Verifies an offline same-watermark SQLite snapshot directory (`dir`) and the
//! PostgreSQL shadow projection (`control.forward_*`) against a freshly recomputed
//! full shadow projection (`project::project(dir, batch, None, secrets, key)`).
//!
//! Guarantees:
//! - Never modifies source snapshots, never touches `app.*` execution tables,
//!   and never triggers external network or OSS I/O.
//! - Shadow verification NEVER grants `app.*` activation or cutover permission
//!   (`AuditScope::ShadowOnly`, `app_activation_permitted == false`), and never
//!   claims external OSS object verification (`oss_entities_verified == false`).
//! - All failures return low-sensitivity `wire::Failure` codes without paths,
//!   SQL text, primary keys, credentials, or plaintext payloads.

mod ack;
mod shadow;
mod source;
#[cfg(test)]
mod tests;

use super::{progress, wire};
use serde::Serialize;
use std::path::Path;

/// Scope marker proving this audit verified only the encrypted PostgreSQL shadow
/// projection (`control.forward_*`) and NEVER authorized `app.*` activation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditScope {
    ShadowOnly,
}

/// Low-sensitivity reconciliation summary returned by [`verify`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AuditSummary {
    pub scope: AuditScope,
    /// Always `false`: shadow verification is never an `app.*` activation permit.
    pub app_activation_permitted: bool,
    /// Always `false`: local attachment reference metadata is checked without
    /// external OSS I/O; external OSS entities are not verified here.
    pub oss_entities_verified: bool,
    batch_id: String,
    target_commit_receipt: String,
    committed_at_ms: i64,
    pub full_projection_digest: String,
    pub core_schema_version: i64,
    pub runtime_schema_version: i64,
    pub legacy_schema_version: i64,
    pub core_seq: i64,
    pub runtime_seq: i64,
    pub checked_tables: usize,
    pub sequences_checked: usize,
    pub attachment_refs_checked: u64,
    pub ciphertexts_checked: u64,
    pub projections_verified: usize,
    pub empty_projections_verified: usize,
    pub blocks_verified: usize,
    pub total_rows: u64,
    pub total_ciphertext_bytes: usize,
}

/// Independently verifies that the offline snapshot `dir` and the read-only PG
/// shadow view at `batch.binding` match the full recomputed shadow projection,
/// batch binding, deduplication receipt, and per-block cryptographic authentication.
pub(crate) async fn verify(
    pool: &sqlx::PgPool,
    dir: &Path,
    batch: &wire::Batch,
    proof: &progress::TargetCommitProof,
    secrets: &crate::import::Secrets,
    key: &[u8; 32],
) -> wire::Result<AuditSummary> {
    let batch_id = shadow::validate_inputs(batch, proof)?;

    // 1. Local read-only snapshot verification (all SQLite handles closed before PG I/O).
    let source_report = source::verify_offline_snapshot(dir, batch, secrets)?;

    // 2. Full shadow projection recomputation (never dirty-tables-only).
    let expected = wire::Image {
        batch: batch.clone(),
        blocks: super::project::project(dir, batch, None, secrets, key)?,
    };

    // 3. Same-watermark read-only PG shadow view.
    let view = super::shadow::read(pool, &batch.binding).await?;

    // 4. Cross-check binding, dedup receipt, ordered projection digests, counts,
    //    empty projections, and per-block authentication (without requiring equal random ciphertexts).
    let shadow_report = shadow::verify_shadow_view(
        batch,
        proof,
        &batch_id,
        &expected,
        &view,
        |binding, block| super::project::verify_block(binding, block, key),
    )?;

    Ok(AuditSummary {
        scope: AuditScope::ShadowOnly,
        app_activation_permitted: false,
        oss_entities_verified: false,
        batch_id,
        target_commit_receipt: proof.target_commit_receipt.clone(),
        committed_at_ms: proof.committed_at_ms,
        full_projection_digest: shadow_report.full_projection_digest,
        core_schema_version: batch.checkpoint.core.schema_version,
        runtime_schema_version: batch.checkpoint.runtime.schema_version,
        legacy_schema_version: source_report.legacy_schema_version,
        core_seq: batch.checkpoint.core.seq,
        runtime_seq: batch.checkpoint.runtime.seq,
        checked_tables: source_report.checked_tables,
        sequences_checked: source_report.sequences_checked,
        attachment_refs_checked: source_report.attachment_refs_checked,
        ciphertexts_checked: source_report.ciphertexts_checked,
        projections_verified: shadow_report.projections_verified,
        empty_projections_verified: shadow_report.empty_projections_verified,
        blocks_verified: shadow_report.blocks_verified,
        total_rows: shadow_report.total_rows,
        total_ciphertext_bytes: shadow_report.total_ciphertext_bytes,
    })
}

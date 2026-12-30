//! Pure batch, proof, and PG shadow view reconciliation for `forward::audit`.
//!
//! Compares the freshly recomputed full shadow projection (`expected`) against
//! the read-only PG shadow `View` at the same watermark without requiring
//! randomized AEAD ciphertexts to be byte-identical, while authenticating every
//! PG shadow block via `project::verify_block`.

use super::super::{
    diag, progress,
    wire::{self, Failure},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ShadowAuditReport {
    pub(super) full_projection_digest: String,
    pub(super) projections_verified: usize,
    pub(super) empty_projections_verified: usize,
    pub(super) blocks_verified: usize,
    pub(super) total_rows: u64,
    pub(super) total_ciphertext_bytes: usize,
}

/// Validates input batch binding, watermark advancement, batch ID, and target
/// commit proof consistency before performing any I/O.
pub(super) fn validate_inputs(
    batch: &wire::Batch,
    proof: &progress::TargetCommitProof,
) -> wire::Result<String> {
    if !batch.binding.valid() || !batch.checkpoint.valid() {
        return Err(Failure::Binding);
    }
    if !batch.binding.matches(&batch.checkpoint) {
        return Err(Failure::Binding);
    }
    if !progress::valid_hex(&batch.payload_digest, 64) {
        return Err(Failure::Invalid);
    }
    let batch_id = batch.id()?;

    if !progress::valid_hex(&proof.workspace_key, 64)
        || !progress::valid_hex(&proof.generation, 32)
        || proof.target_wid.is_nil()
        || !progress::valid_hex(&proof.batch_id, 64)
        || !proof.target_checkpoint.valid()
        || !progress::valid_hex(&proof.payload_digest, 64)
        || !progress::valid_hex(&proof.target_commit_receipt, 64)
        || proof.committed_at_ms <= 0
        || proof.expected_version.is_some_and(|v| v <= 0)
    {
        return Err(Failure::Invalid);
    }

    if proof.workspace_key != batch.binding.workspace_key
        || proof.generation != batch.binding.generation
        || proof.target_wid != batch.binding.target_wid
        || proof.target_checkpoint != batch.checkpoint
    {
        return Err(Failure::Binding);
    }
    if proof.batch_id != batch_id || proof.payload_digest != batch.payload_digest {
        return Err(Failure::Integrity);
    }

    Ok(batch_id)
}

fn verify_proof_matches(
    actual: &progress::TargetCommitProof,
    expected: &progress::TargetCommitProof,
    expected_batch_id: &str,
) -> wire::Result<()> {
    if !progress::valid_hex(&actual.workspace_key, 64)
        || !progress::valid_hex(&actual.generation, 32)
        || actual.target_wid.is_nil()
        || !progress::valid_hex(&actual.batch_id, 64)
        || !actual.target_checkpoint.valid()
        || !progress::valid_hex(&actual.payload_digest, 64)
        || !progress::valid_hex(&actual.target_commit_receipt, 64)
        || actual.committed_at_ms <= 0
        || actual.expected_version.is_some_and(|v| v <= 0)
    {
        return Err(Failure::Integrity);
    }

    // Compare all PG-authoritative proof fields. `expected_version` is a local
    // SQLite progress-book CAS version and may be `None` in PG shadow reads.
    if actual.workspace_key != expected.workspace_key
        || actual.generation != expected.generation
        || actual.target_wid != expected.target_wid
        || actual.target_checkpoint != expected.target_checkpoint
    {
        return Err(Failure::Binding);
    }
    if actual.batch_id != expected_batch_id
        || actual.batch_id != expected.batch_id
        || actual.payload_digest != expected.payload_digest
        || actual.target_commit_receipt != expected.target_commit_receipt
        || actual.committed_at_ms != expected.committed_at_ms
    {
        return Err(Failure::Conflict);
    }
    Ok(())
}

/// Core reconciliation logic decoupled from PG I/O so unit tests can verify all
/// mismatch, ordering, empty-projection, and block-authentication branches.
pub(super) fn verify_shadow_parts(
    batch: &wire::Batch,
    proof: &progress::TargetCommitProof,
    expected_batch_id: &str,
    expected: &wire::Image,
    actual_batch: &wire::Batch,
    actual_proof: &progress::TargetCommitProof,
    actual_blocks: &[wire::Block],
    verify_block: impl Fn(&wire::Binding, &wire::Block) -> wire::Result<()>,
) -> wire::Result<ShadowAuditReport> {
    if actual_batch != batch || actual_batch.id()? != expected_batch_id {
        return Err(Failure::Binding);
    }
    verify_proof_matches(actual_proof, proof, expected_batch_id)?;

    if expected.batch.binding != batch.binding || expected.batch.checkpoint != batch.checkpoint {
        return Err(Failure::Binding);
    }

    let expected_full_digest = wire::payload_digest(&expected.blocks)?;
    let shadow_full_digest = wire::payload_digest(actual_blocks)?;

    // On baseline batches, the batch payload_digest covers the entire shadow image.
    // On incremental batches, batch.payload_digest covers replaced projections only,
    // whereas full recomputation (`dirty = None`) must equal the full PG shadow image.
    if batch.base.is_none() && expected_full_digest != batch.payload_digest {
        diag::emit(diag::Diagnostic {
            stage: "audit.shadow",
            failure: Failure::Integrity,
            anomaly: None,
            kind: Some(batch.kind()),
            op: Some("VERIFY"),
            table: None,
            sqlstate: None,
            detail: Some("baseline_payload_digest_mismatch"),
        });
        return Err(Failure::Integrity);
    }
    if shadow_full_digest != expected_full_digest || actual_blocks.len() != expected.blocks.len() {
        let mismatched = actual_blocks
            .iter()
            .zip(expected.blocks.iter())
            .find(|(a, e)| {
                a.projection != e.projection
                    || a.part != e.part
                    || a.rows != e.rows
                    || a.digest != e.digest
            })
            .map(|(a, e)| {
                if a.projection != e.projection {
                    e.projection.as_str()
                } else {
                    a.projection.as_str()
                }
            })
            .or_else(|| {
                expected
                    .blocks
                    .get(actual_blocks.len())
                    .or_else(|| actual_blocks.get(expected.blocks.len()))
                    .map(|b| b.projection.as_str())
            });
        diag::emit(diag::Diagnostic {
            stage: "audit.shadow",
            failure: Failure::Integrity,
            anomaly: None,
            kind: Some(batch.kind()),
            op: Some("VERIFY"),
            table: mismatched,
            sqlstate: None,
            detail: Some(if actual_blocks.len() != expected.blocks.len() {
                "shadow_block_count_mismatch"
            } else {
                "shadow_projection_digest_mismatch"
            }),
        });
        return Err(Failure::Integrity);
    }

    let mut projections_verified = 0usize;
    let mut empty_projections_verified = 0usize;
    let mut total_rows = 0u64;
    let mut total_ciphertext_bytes = 0usize;
    let mut prev_projection: Option<&str> = None;

    for (actual, exp) in actual_blocks.iter().zip(expected.blocks.iter()) {
        // Strict ordered comparison of metadata and deterministic plaintext digest;
        // randomized AEAD ciphertexts are NOT required to match byte-for-byte.
        if actual.projection != exp.projection
            || actual.part != exp.part
            || actual.rows != exp.rows
            || actual.digest != exp.digest
        {
            return Err(Failure::Integrity);
        }

        // Authenticate every PG-stored shadow block against binding, projection, part, rows, and key.
        verify_block(&batch.binding, actual)?;

        let is_new_projection = prev_projection != Some(actual.projection.as_str());
        if is_new_projection {
            projections_verified = projections_verified
                .checked_add(1)
                .ok_or(Failure::Capacity)?;
            if actual.part != 0 {
                return Err(Failure::Integrity);
            }
            if actual.rows == 0 {
                empty_projections_verified = empty_projections_verified
                    .checked_add(1)
                    .ok_or(Failure::Capacity)?;
            }
            prev_projection = Some(actual.projection.as_str());
        } else if actual.rows == 0 {
            return Err(Failure::Integrity);
        }

        let rows_u64 = u64::try_from(actual.rows).map_err(|_| Failure::Integrity)?;
        total_rows = total_rows.checked_add(rows_u64).ok_or(Failure::Capacity)?;
        total_ciphertext_bytes = total_ciphertext_bytes
            .checked_add(actual.ciphertext.len())
            .ok_or(Failure::Capacity)?;
    }

    Ok(ShadowAuditReport {
        full_projection_digest: shadow_full_digest,
        projections_verified,
        empty_projections_verified,
        blocks_verified: actual_blocks.len(),
        total_rows,
        total_ciphertext_bytes,
    })
}

pub(super) fn verify_shadow_view(
    batch: &wire::Batch,
    proof: &progress::TargetCommitProof,
    expected_batch_id: &str,
    expected: &wire::Image,
    view: &super::super::shadow::View,
    verify_block: impl Fn(&wire::Binding, &wire::Block) -> wire::Result<()>,
) -> wire::Result<ShadowAuditReport> {
    verify_shadow_parts(
        batch,
        proof,
        expected_batch_id,
        expected,
        &view.batch,
        &view.proof,
        &view.blocks,
        verify_block,
    )
}

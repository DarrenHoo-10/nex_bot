//! Read-only shadow view decryptor and semantic query aggregator for C2 comparison.
//!
//! Authenticates and decrypts every block in `shadow::View` via
//! `project::inspect_block`, verifies exact binding/checkpoint alignment and
//! contiguous ordered parts, and folds decrypted typed rows strictly inside the
//! scoped closure without exposing plaintext outside.
use super::super::{
    Checkpoint, project, shadow,
    wire::{self, Binding, Failure},
};
use super::domains::{DomainAccumulator, DomainSnapshot, core_projection_area};

pub(super) fn collect_from_shadow(
    binding: &Binding,
    checkpoint: &Checkpoint,
    view: &shadow::View,
    key: &[u8; 32],
) -> wire::Result<DomainSnapshot> {
    if !binding.matches(checkpoint) {
        return Err(Failure::Binding);
    }
    if view.batch.binding != *binding {
        return Err(Failure::Binding);
    }
    if view.batch.checkpoint != *checkpoint || view.proof.target_checkpoint != *checkpoint {
        return Err(Failure::Conflict);
    }
    if view.proof.workspace_key != binding.workspace_key
        || view.proof.generation != binding.generation
        || view.proof.target_wid != binding.target_wid
    {
        return Err(Failure::Binding);
    }
    let expected_batch_id = view.batch.id().map_err(|_| Failure::Integrity)?;
    if view.proof.batch_id != expected_batch_id
        || view.proof.payload_digest != view.batch.payload_digest
    {
        return Err(Failure::Integrity);
    }

    // Validate full-image structural ordering and capacity invariants.
    wire::payload_digest(&view.blocks)?;

    let mut acc = DomainAccumulator::new(&binding.workspace_key, key);
    let mut current_projection: Option<(&str, i64)> = None;

    for block in &view.blocks {
        match current_projection {
            Some((prev_proj, prev_part)) if prev_proj == block.projection.as_str() => {
                if prev_part.checked_add(1) != Some(block.part) {
                    return Err(Failure::Integrity);
                }
                current_projection = Some((prev_proj, block.part));
            }
            _ => {
                if block.part != 0 {
                    return Err(Failure::Integrity);
                }
                acc.finish_active_projection()?;
                current_projection = Some((block.projection.as_str(), 0));
            }
        }

        let in_core_scope = core_projection_area(&block.projection).is_some();
        project::inspect_block(binding, block, key, |decoded| {
            let rows_u64 = u64::try_from(decoded.row_count()).map_err(|_| Failure::Integrity)?;
            if decoded.projection() != block.projection || decoded.part() != block.part {
                return Err(Failure::Integrity);
            }
            acc.record_decrypted_block(rows_u64)?;
            if in_core_scope {
                acc.begin_or_continue_projection(decoded.projection(), decoded.columns())?;
                for row in decoded.rows() {
                    acc.push_row(row)?;
                }
            }
            Ok(())
        })?;
    }

    acc.finish()
}

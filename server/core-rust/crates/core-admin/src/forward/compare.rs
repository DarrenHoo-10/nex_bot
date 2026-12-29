//! Static read-only semantic comparison between a verified frozen offline
//! baseline directory (`forward::baseline`) and a committed PostgreSQL shadow
//! snapshot (`forward::shadow`, `control.forward_*`) for R450 C2.
//!
//! Independently re-runs production `import::source::Source` mappings/filters
//! and normalizations on the frozen offline SQLite snapshot (closing all local
//! SQLite handles before PostgreSQL I/O), reads a single consistent
//! `REPEATABLE READ READ ONLY` shadow snapshot under the unprivileged `shadow`
//! role, cryptographically authenticates and decrypts every shadow block's
//! typed envelope via `project::inspect_block`, and compares 5 core query areas:
//!
//! 1. Device inventory and device grant/authorization state
//! 2. NexAgent sessions and recoverable entries (plus Pi session evidence)
//! 3. Tool calls, approvals/proofs, tasks, and delivery receipts
//! 4. Message deletion, forget rules/journal, and key lists
//! 5. Personal identity ownership and authority bindings
//!
//! Strictly read-only and offline: never sends live requests, never writes to
//! SQLite or PostgreSQL, never invokes models or devices, never fabricates
//! device-side-only NexAgent sessions, and never emits plaintext, SQL, paths,
//! primary keys, or credentials in reports or errors.

mod domains;
mod shadow;
mod source;
#[cfg(test)]
mod tests;

use super::{
    Checkpoint,
    wire::{self, Binding, Failure},
};
use crate::import::Secrets;
use sqlx::PgPool;
use std::path::Path;

pub(crate) use domains::{
    CompareReport, DevicesComparison, DevicesCounts, DiffCode, DiffEntry, DomainArea,
    IdentityOwnershipComparison, IdentityOwnershipCounts, MessagesDeletionListsComparison,
    MessagesDeletionListsCounts, NexAgentSessionsComparison, NexAgentSessionsCounts,
    ToolsApprovalsTasksComparison, ToolsApprovalsTasksCounts,
};

/// Compares a verified frozen offline snapshot directory (`snapshot_dir`)
/// against the same-watermark committed PostgreSQL shadow image (`pool`,
/// `binding`).
///
/// All local SQLite verification and reading finishes and closes cleanly before
/// any PostgreSQL network I/O begins.
pub(crate) async fn compare(
    pool: &PgPool,
    snapshot_dir: &Path,
    binding: &Binding,
    checkpoint: &Checkpoint,
    secrets: &Secrets,
    key: &[u8; 32],
) -> wire::Result<CompareReport> {
    if !binding.matches(checkpoint) {
        return Err(Failure::Binding);
    }

    // 1. Verify frozen offline baseline directory and extract semantic source
    //    summaries strictly locally; close every SQLite handle before PG I/O.
    let source_summary =
        source::collect_from_frozen(snapshot_dir, binding, checkpoint, secrets, key)?;

    // 2. Read consistent REPEATABLE READ READ ONLY shadow snapshot from PG.
    let view = super::shadow::read(pool, binding).await?;

    // 3. Decrypt, authenticate, and semantically compare every shadow block.
    let shadow_summary = shadow::collect_from_shadow(binding, checkpoint, &view, key)?;

    Ok(domains::build_report(
        checkpoint,
        source_summary,
        shadow_summary,
    ))
}

/// Offline comparison helper for callers or regression tests that already hold
/// a loaded `shadow::View` without opening a PostgreSQL pool.
pub(crate) fn compare_views(
    snapshot_dir: &Path,
    binding: &Binding,
    checkpoint: &Checkpoint,
    view: &super::shadow::View,
    secrets: &Secrets,
    key: &[u8; 32],
) -> wire::Result<CompareReport> {
    if !binding.matches(checkpoint) {
        return Err(Failure::Binding);
    }
    let source_summary =
        source::collect_from_frozen(snapshot_dir, binding, checkpoint, secrets, key)?;
    let shadow_summary = shadow::collect_from_shadow(binding, checkpoint, view, key)?;
    Ok(domains::build_report(
        checkpoint,
        source_summary,
        shadow_summary,
    ))
}

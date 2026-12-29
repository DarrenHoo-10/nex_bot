//! Cryptographically authenticated, single-use private operator approval
//! verifier (`<workspaceKey>.approval` + `<workspaceKey>.approval-key`) and
//! anti-replay consumption ledger (`<workspaceKey>.consumed-approvals.json`).
//!
//! Security invariants:
//! - Verification ONLY: this module deliberately contains NO approval-signing
//!   or approval-generation function in non-test code.
//! - Uses an independent 32-byte `0600` single-link `<workspaceKey>.approval-key`
//!   stored in a separate `0700` owner-only `approval_dir`, verified distinct
//!   from both `<workspaceKey>.handoff-key` and `<workspaceKey>.route-key`.
//! - Binds every approval to the exact cut (`workspaceKey`, `generation`,
//!   `shadowWid`, `edgeWid`, `appWid`, `cutId`, `cutEpoch`), the exact staged
//!   manifest raw-byte digest (`stagedManifestSha256`), `edgePublicPort`, a
//!   non-nil UUID `approvalNonce`, and a bounded validity window
//!   (`issuedAtMs..expiresAtMs`, TTL <= 15 minutes).
//! - Rejects replayed nonces, replayed approval files, and replayed
//!   `(cutId, cutEpoch)` activations via a persisted `0600` ledger under the
//!   `route_dir` directory lock.

use super::{
    MAX_APPROVAL_TTL_MS, MAX_CLOCK_SKEW_MS,
    handoff::{
        MAX_PROOF_FILE_BYTES, check_trusted_private_dir, keys_equal, parse_and_verify_two_line,
        parse_safe_pos_i64, parse_strict_uuid, read_private_bytes, read_private_key, sha256_hex,
        slices_equal_ct,
    },
    manifest::write_atomic_private,
    proof::{is_allowed_migrated_edge_port, valid_timestamp},
};
use crate::{
    forward::{
        handover::HandoverBinding,
        progress::valid_hex,
        wire::{Failure, Result},
    },
    switch::files,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use uuid::Uuid;

pub(crate) const APPROVAL_TAG: &str = "nex-route-approve-v1";
const LEDGER_VERSION: u8 = 1;
const MAX_LEDGER_BYTES: usize = 256 * 1024;
const MAX_CONSUMED_ENTRIES: usize = 1024;

/// Verified operator approval bound to one exact staged manifest and cut.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct OperatorApprovalRecord {
    pub workspace_key: String,
    pub generation: String,
    pub shadow_wid: Uuid,
    pub edge_wid: Uuid,
    pub app_wid: Uuid,
    pub cut_id: Uuid,
    pub cut_epoch: i64,
    pub staged_manifest_sha256: String,
    pub edge_public_port: u16,
    pub approval_nonce: Uuid,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
    pub approval_sha256: String,
}

/// Expected target values that the operator approval must cryptographically bind.
pub(crate) struct ApprovalTarget<'a> {
    pub binding: &'a HandoverBinding,
    pub staged_manifest_sha256: &'a str,
    pub edge_public_port: u16,
    pub now_ms: i64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ConsumedApprovalEntry {
    approval_nonce: Uuid,
    approval_sha256: String,
    cut_id: Uuid,
    cut_epoch: i64,
    staged_manifest_sha256: String,
    consumed_at_ms: i64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ConsumedApprovalLedger {
    version: u8,
    workspace_key: String,
    entries: Vec<ConsumedApprovalEntry>,
}

#[derive(Deserialize)]
#[serde(transparent)]
struct NamedLedger(#[serde(deserialize_with = "files::named")] ConsumedApprovalLedger);

/// Pure verification of a two-line ASCII+LF signed operator approval file:
/// Line 1: `nex-route-approve-v1 workspaceKey generation shadowWid edgeWid appWid cutId cutEpoch stagedManifestSha256 edgePublicPort approvalNonce issuedAtMs expiresAtMs\n`
/// Line 2: `<64-lowerhex HMAC-SHA256(approval_key, line1)>\n`
pub(crate) fn parse_and_verify_approval_bytes(
    raw: &[u8],
    approval_key: &[u8; 32],
    target: &ApprovalTarget<'_>,
) -> Result<OperatorApprovalRecord> {
    target.binding.validate()?;
    if !valid_hex(target.staged_manifest_sha256, 64)
        || !is_allowed_migrated_edge_port(target.edge_public_port)
        || !valid_timestamp(target.now_ms)
    {
        return Err(Failure::Invalid);
    }

    let line1 = parse_and_verify_two_line(raw, approval_key)?;
    let parts: Vec<&str> = line1.split(' ').collect();
    if parts.len() != 13 || parts[0] != APPROVAL_TAG {
        return Err(Failure::Invalid);
    }

    let workspace_key = parts[1];
    let generation = parts[2];
    if !valid_hex(workspace_key, 64) || !valid_hex(generation, 32) {
        return Err(Failure::Invalid);
    }
    let shadow_wid = parse_strict_uuid(parts[3])?;
    let edge_wid = parse_strict_uuid(parts[4])?;
    let app_wid = parse_strict_uuid(parts[5])?;
    let cut_id = parse_strict_uuid(parts[6])?;
    let cut_epoch = parse_safe_pos_i64(parts[7])?;
    let staged_manifest_sha256 = parts[8];
    if !valid_hex(staged_manifest_sha256, 64) {
        return Err(Failure::Integrity);
    }
    let edge_port_i64 = parse_safe_pos_i64(parts[9])?;
    let edge_public_port = u16::try_from(edge_port_i64).map_err(|_| Failure::Invalid)?;
    let approval_nonce = parse_strict_uuid(parts[10])?;
    let issued_at_ms = parse_safe_pos_i64(parts[11])?;
    let expires_at_ms = parse_safe_pos_i64(parts[12])?;

    if workspace_key != target.binding.workspace_key()
        || generation != target.binding.generation()
        || shadow_wid != target.binding.shadow_wid()
        || edge_wid != target.binding.business_edge_wid
        || app_wid != target.binding.business_app_wid
        || cut_id != target.binding.cut_id()
        || cut_epoch != target.binding.cut_epoch()
        || edge_public_port != target.edge_public_port
        || !slices_equal_ct(
            staged_manifest_sha256.as_bytes(),
            target.staged_manifest_sha256.as_bytes(),
        )
    {
        return Err(Failure::Binding);
    }

    if [shadow_wid, edge_wid, app_wid, cut_id].contains(&approval_nonce) {
        return Err(Failure::Invalid);
    }

    if issued_at_ms > target.now_ms.saturating_add(MAX_CLOCK_SKEW_MS)
        || expires_at_ms <= issued_at_ms
        || expires_at_ms.saturating_sub(issued_at_ms) > MAX_APPROVAL_TTL_MS
        || target.now_ms >= expires_at_ms
    {
        return Err(Failure::Permission);
    }

    Ok(OperatorApprovalRecord {
        workspace_key: workspace_key.to_owned(),
        generation: generation.to_owned(),
        shadow_wid,
        edge_wid,
        app_wid,
        cut_id,
        cut_epoch,
        staged_manifest_sha256: staged_manifest_sha256.to_owned(),
        edge_public_port,
        approval_nonce,
        issued_at_ms,
        expires_at_ms,
        approval_sha256: sha256_hex(raw),
    })
}

/// Reads and verifies `<workspaceKey>.approval` using independent
/// `<workspaceKey>.approval-key` from an external trusted `0700` directory.
/// Rejects key reuse against either `handoff_key` or `route_key`.
pub(crate) fn verify_operator_approval(
    approval_dir: &Path,
    handoff_key: &[u8; 32],
    route_key: &[u8; 32],
    target: &ApprovalTarget<'_>,
) -> Result<OperatorApprovalRecord> {
    target.binding.validate()?;
    let dir = check_trusted_private_dir(approval_dir)?;
    let wk = target.binding.workspace_key();
    let approval_key = read_private_key(&dir, &format!("{wk}.approval-key"))?;
    if keys_equal(&approval_key, handoff_key) || keys_equal(&approval_key, route_key) {
        return Err(Failure::Permission);
    }
    let raw = read_private_bytes(&dir, &format!("{wk}.approval"), MAX_PROOF_FILE_BYTES)?;
    parse_and_verify_approval_bytes(&raw, &approval_key, target)
}

fn ledger_filename(workspace_key: &str) -> String {
    format!("{workspace_key}.consumed-approvals.json")
}

fn load_consumed_ledger(route_dir: &Path, workspace_key: &str) -> Result<ConsumedApprovalLedger> {
    let filename = ledger_filename(workspace_key);
    let path = route_dir.join(&filename);
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ConsumedApprovalLedger {
                version: LEDGER_VERSION,
                workspace_key: workspace_key.to_owned(),
                entries: Vec::new(),
            });
        }
        Err(_) => return Err(Failure::Storage),
        Ok(_) => {}
    }
    let raw = read_private_bytes(route_dir, &filename, MAX_LEDGER_BYTES)?;
    let NamedLedger(ledger) = serde_json::from_slice(&raw).map_err(|_| Failure::Integrity)?;
    if ledger.version != LEDGER_VERSION
        || ledger.workspace_key != workspace_key
        || ledger.entries.len() > MAX_CONSUMED_ENTRIES
    {
        return Err(Failure::Integrity);
    }
    for entry in &ledger.entries {
        if entry.approval_nonce.is_nil()
            || !valid_hex(&entry.approval_sha256, 64)
            || entry.cut_id.is_nil()
            || entry.cut_epoch < 1
            || !valid_hex(&entry.staged_manifest_sha256, 64)
            || !valid_timestamp(entry.consumed_at_ms)
        {
            return Err(Failure::Integrity);
        }
    }
    Ok(ledger)
}

/// Checks anti-replay invariants against `<workspaceKey>.consumed-approvals.json`
/// and atomically persists the consumed approval record inside `route_dir`.
/// Caller must hold the exclusive directory lock on `route_dir`.
pub(super) fn check_and_record_consumed_approval(
    route_dir: &Path,
    record: &OperatorApprovalRecord,
    consumed_at_ms: i64,
) -> Result<()> {
    if !valid_timestamp(consumed_at_ms) {
        return Err(Failure::Invalid);
    }
    let mut ledger = load_consumed_ledger(route_dir, &record.workspace_key)?;
    for existing in &ledger.entries {
        if existing.approval_nonce == record.approval_nonce
            || slices_equal_ct(
                existing.approval_sha256.as_bytes(),
                record.approval_sha256.as_bytes(),
            )
            || (existing.cut_id == record.cut_id && existing.cut_epoch == record.cut_epoch)
        {
            return Err(Failure::Conflict);
        }
    }
    if ledger.entries.len() >= MAX_CONSUMED_ENTRIES {
        return Err(Failure::Capacity);
    }
    ledger.entries.push(ConsumedApprovalEntry {
        approval_nonce: record.approval_nonce,
        approval_sha256: record.approval_sha256.clone(),
        cut_id: record.cut_id,
        cut_epoch: record.cut_epoch,
        staged_manifest_sha256: record.staged_manifest_sha256.clone(),
        consumed_at_ms,
    });
    let mut raw = serde_json::to_vec(&ledger).map_err(|_| Failure::Storage)?;
    raw.push(b'\n');
    if raw.len() > MAX_LEDGER_BYTES {
        return Err(Failure::Capacity);
    }
    write_atomic_private(route_dir, &ledger_filename(&record.workspace_key), &raw)
}

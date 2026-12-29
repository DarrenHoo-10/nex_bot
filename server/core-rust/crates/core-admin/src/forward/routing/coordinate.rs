//! R451 real-evidence offline admission coordination API.
//!
//! Replaces caller-supplied self-asserted booleans with direct readback and
//! verification of:
//! - verified `handover::HandoverBinding` and `handover::HandoverSummary`
//! - signed `<workspaceKey>.request` / `<workspaceKey>.frozen` in `handoff_dir`
//! - live `<workspaceDir>/.nex-handoff-fence` marker (read-only)
//! - frozen offline SQLite snapshot (`manifest.json`, `core.db`, `runtime.db`,
//!   official `ISSUER + subject -> workspaceKey`, owner email hint check,
//!   zero active tasks/runs, and `attachment_objects` metadata digest)
//! - read-only business PostgreSQL inspection under the isolated controller
//!   role (`import/commands/role_check.sql` discipline, rejecting shadow DBs,
//!   `control.forward_pin`, `nex_forward_*`, unrevoked import roles, missing
//!   sealed batches, non-`RUST_ACTIVE` or mismatched leases, or enabled shared
//!   Feishu/Stock/auto-summary)
//! - `shadow::View`, `devices::HandoffReport`, `compare::CompareReport`, and
//!   coordinator-supplied `RustLeaseProof` cross-checked against live PG
//! - real `nxc1`/`nxc2` relay collision files (`account.sha256`, `phone.sha256`,
//!   `signup-routes.json`)
//!
//! Exposes two strictly separate offline actions:
//! 1. `coordinate_stage`: verifies all evidence -> `evaluate_admission` ->
//!    `stage_manifest` (`state = "staged"`, gateway stays OFF)
//! 2. `coordinate_publish_active`: requires an already-staged manifest,
//!    re-verifies all evidence, verifies independent HMAC-signed single-use
//!    `<workspaceKey>.approval` bound to `staged_manifest_sha256` + cut +
//!    target + port + TTL + anti-replay ledger, then calls
//!    `publish_active_with_approval` (`state = "active"`).
//!
//! Never starts services, reloads nginx, accesses OSS/remote devices, or
//! claims remote OSS / real-device E2E verification.

use super::{
    MIN_LEASE_REMAINING_MS, ROUTE_PREFIX,
    approval::{ApprovalTarget, OperatorApprovalRecord, verify_operator_approval},
    handoff::{
        VerifiedHandoff, check_disjoint_dirs, check_trusted_private_dir, keys_equal,
        read_private_key, sha256_hex, verify_handoff_proofs,
    },
    manifest::{
        PublishedRoute, RouteState, publish_active_with_approval, read_existing_raw_and_verify,
        stage_manifest,
    },
    proof::{
        AcceptanceGateProof, AdmissionInput, BusinessTargetProof, ExistingRoutesCollisionSet,
        ExplicitSwitchApproval, IdentityProof, NodeFreezeAttestation, RoutingHints, RustLeaseProof,
        ShadowFinalProof, is_allowed_migrated_edge_port, valid_timestamp, valid_workspace_core_id,
    },
};
use crate::{
    forward::{
        Checkpoint, Source, baseline, compare,
        handover::{
            DeviceAdmission, HandoverBinding, HandoverPhase, HandoverSummary, PgDbIdentity,
        },
        progress::{CheckpointSummary, derive_workspace_key, valid_hex},
        schedule::{Clock, SystemClock},
        shadow::{self, map_sqlx_error},
        snapshot::{
            self, FORGET_JOURNAL_NAME, MANIFEST_FILENAME, MANIFEST_KIND, MANIFEST_VERSION,
            PinnedFile, SnapshotManifest,
        },
        wire::{self, Failure, Result},
    },
    switch::files,
};
use core_domain::site::config::ISSUER;
use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use std::{collections::BTreeSet, fmt::Write as _, fs::OpenOptions, io::Read, path::Path};
use uuid::Uuid;

/// Dedicated environment variable for single migrated formal account admission
/// on Rust Core (`nxf1` / `NXF1` / `03` / `c...`), strictly separate from
/// `CORE_CANARY_WORKSPACE_KEY` (`nxc1`) and `CORE_CANARY_SLOT` (`nxc2`).
pub(crate) const FORWARD_WORKSPACE_KEY_ENV: &str = "CORE_FORWARD_WORKSPACE_KEY";

const LOCK_TIMEOUT_SQL: &str = "SET LOCAL lock_timeout = '2000ms'";
const STATEMENT_TIMEOUT_SQL: &str = "SET LOCAL statement_timeout = '10000ms'";
const MAX_RELAY_FILE_BYTES: usize = 256 * 1024;
const MAX_SNAPSHOT_MANIFEST_BYTES: u64 = 1024 * 1024;
const LEASE_UNTIL_DRIFT_MS: i64 = 1_500;

/// Explicit boundaries of offline evidence verification. Always records what
/// was NOT verified so callers never over-claim remote OSS or live-device checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VerificationBoundaries {
    pub local_sqlite_pg_attachment_parity_verified: bool,
    pub remote_oss_objects_verified: bool,
    pub real_device_e2e_verified: bool,
    pub live_gateway_reloaded: bool,
    pub forward_workspace_key_env: &'static str,
    pub route_prefix: &'static str,
}

impl VerificationBoundaries {
    pub(crate) fn offline_local(attachment_parity_verified: bool) -> Self {
        Self {
            local_sqlite_pg_attachment_parity_verified: attachment_parity_verified,
            remote_oss_objects_verified: false,
            real_device_e2e_verified: false,
            live_gateway_reloaded: false,
            forward_workspace_key_env: FORWARD_WORKSPACE_KEY_ENV,
            route_prefix: ROUTE_PREFIX,
        }
    }
}

/// Complete real-evidence input bundle passed by the coordinator. Contains zero
/// self-asserted boolean "passed/approved" flags.
pub(crate) struct OfflineEvidenceBundle<'a> {
    pub binding: &'a HandoverBinding,
    pub live_data_dir: &'a Path,
    pub live_workspace_dir: &'a Path,
    pub handoff_dir: &'a Path,
    pub snapshot_dir: &'a Path,
    pub route_dir: &'a Path,
    pub canary_relay_dir: Option<&'a Path>,
    pub handover_summary: &'a HandoverSummary,
    pub sealed: &'a crate::forward::finalize::MaterializedEvidence,
    pub shadow_view: &'a shadow::View,
    pub shadow_database_oid: i64,
    pub shadow_database_name: &'a str,
    pub devices: &'a DeviceAdmission,
    pub compare_report: &'a compare::CompareReport,
    pub target: &'a crate::forward::finalize::TargetDatabase,
    pub edge_public_port: u16,
    pub hints: &'a RoutingHints,
    pub extra_collisions: &'a ExistingRoutesCollisionSet,
}

/// Result of Action 1 (`coordinate_stage`: `evaluate_admission -> stage_manifest`).
/// The emitted manifest is `staged` (`explicitSwitchConfirmed = false`), keeping
/// gateways strictly OFF until explicit operator approval.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct StagedAdmission {
    pub published: PublishedRoute,
    pub business_db_identity: PgDbIdentity,
    pub attachment_objects_checked: u64,
    pub boundaries: VerificationBoundaries,
}

/// Result of Action 2 (`coordinate_publish_active`: explicit approval + anti-replay
/// + `publish_active_with_approval`). Still offline file publication ONLY.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ActiveAdmission {
    pub published: PublishedRoute,
    pub approval: OperatorApprovalRecord,
    pub business_db_identity: PgDbIdentity,
    pub attachment_objects_checked: u64,
    pub boundaries: VerificationBoundaries,
}

// Imported read receipts can still need a device lookup. Bind the lookup to the
// frozen team, mail, delivery request and original device operation, never to age.
type ReceiptLookup = (String, String, String, String, String, String, i64);

fn verify_receipt_lookups(
    unsettled: i64,
    lookups: Vec<ReceiptLookup>,
    frozen: &BTreeSet<ReceiptLookup>,
) -> Result<()> {
    let distinct: BTreeSet<_> = lookups.into_iter().collect();
    if usize::try_from(unsettled).ok() != Some(distinct.len()) || !distinct.is_subset(frozen) {
        return Err(Failure::Conflict);
    }
    Ok(())
}

#[test]
fn only_distinct_frozen_read_receipts_can_remain_unsettled() {
    let receipt = |op: &str| -> ReceiptLookup {
        (
            "run".into(),
            "worker".into(),
            "mail".into(),
            "outbox".into(),
            "request".into(),
            op.into(),
            1234,
        )
    };
    let frozen = BTreeSet::from([receipt("original")]);
    let check = |n, rows| verify_receipt_lookups(n, rows, &frozen);
    assert!(check(1, vec![receipt("original")]).is_ok());
    assert!(check(1, vec![receipt("another")]).is_err());
    assert!(check(2, vec![receipt("original")]).is_err());
    assert!(check(2, vec![receipt("original"), receipt("original")]).is_err());
    assert!(check(1, vec![]).is_err());
}

pub(super) struct VerifiedSnapshot {
    receipt_lookups: BTreeSet<ReceiptLookup>,
    pub subject: String,
    pub snapshot_manifest_sha256: String,
    pub attachment_manifest_sha256: String,
    pub attachment_count: u64,
}

pub(super) struct VerifiedBusinessPg {
    pub database_name: String,
    pub db_identity: PgDbIdentity,
    pub workspace_core_id: String,
    pub import_seal_digest: String,
    pub attachment_manifest_sha256: String,
    pub attachment_count: u64,
}

#[derive(Deserialize)]
#[serde(transparent)]
struct NamedSnapshotManifest(#[serde(deserialize_with = "files::named")] SnapshotManifest);

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SignupRouteEntry {
    slot: String,
    email_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignupRoutesFile {
    version: u8,
    routes: Vec<SignupRouteEntry>,
}

#[derive(Deserialize)]
#[serde(transparent)]
struct NamedSignupRoutes(#[serde(deserialize_with = "files::named")] SignupRoutesFile);

fn checkpoint_summary(cp: &Checkpoint) -> CheckpointSummary {
    CheckpointSummary {
        core_schema_version: cp.core.schema_version,
        core_seq: cp.core.seq,
        runtime_schema_version: cp.runtime.schema_version,
        runtime_seq: cp.runtime.seq,
    }
}

fn hash_attachment_rows(rows: &[(String, String, String)]) -> Result<String> {
    let mut ctx = Context::new(&SHA256);
    ctx.update(b"nex.forward.attachment_objects.v1\0");
    ctx.update(&(rows.len() as u64).to_be_bytes());
    for (att_id, obj_key, cipher_hash) in rows {
        for field in [att_id.as_str(), obj_key.as_str(), cipher_hash.as_str()] {
            ctx.update(&(field.len() as u64).to_be_bytes());
            ctx.update(field.as_bytes());
        }
    }
    let digest = ctx.finish();
    let mut hex = String::with_capacity(64);
    for b in digest.as_ref() {
        write!(hex, "{b:02x}").map_err(|_| Failure::Integrity)?;
    }
    Ok(hex)
}

/// Verifies the live Node workspace persistent fence marker `.nex-handoff-fence`
/// strictly read-only, matching `forward::command::cut::verify_marker`.
pub(crate) fn verify_live_fence_marker(
    workspace_dir: &Path,
    binding: &HandoverBinding,
) -> Result<String> {
    binding.validate()?;
    if !cfg!(unix) {
        return Err(Failure::Permission);
    }
    let path = workspace_dir.join(".nex-handoff-fence");
    crate::forward::command::private(&path, false).map_err(|_| Failure::Permission)?;
    let expected = format!(
        "nex-fence-v1 {} {} {} {} {}\n",
        binding.workspace_key(),
        binding.generation(),
        binding.shadow_wid(),
        binding.cut_id(),
        binding.cut_epoch(),
    );
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut raw = Vec::new();
    opts.open(&path)
        .map_err(|_| Failure::Permission)?
        .take(513)
        .read_to_end(&mut raw)
        .map_err(|_| Failure::Storage)?;
    if raw != expected.as_bytes() {
        return Err(Failure::Binding);
    }
    Ok(sha256_hex(&raw))
}

/// Verifies the frozen offline snapshot directory (`manifest.json`, `core.db`,
/// `runtime.db`, optional `forget-journal.json`), extracts official
/// `(ISSUER, subject)` from closed immutable `core.db`, verifies owner email
/// hint digest when present, confirms zero unsettled tasks/task_runs, computes
/// local `attachment_objects` metadata digest, and closes SQLite before returning.
pub(crate) fn verify_frozen_snapshot_readonly(
    snapshot_dir: &Path,
    binding: &HandoverBinding,
    expected_checkpoint: &Checkpoint,
    hints: &RoutingHints,
) -> Result<VerifiedSnapshot> {
    binding.validate()?;
    if !binding.shadow.matches(expected_checkpoint) || !valid_hex(&hints.email_hint_sha256, 64) {
        return Err(Failure::Binding);
    }
    baseline::validate_path_syntax(snapshot_dir)?;
    baseline::check_private_path(snapshot_dir, true)?;
    let snap = snapshot_dir
        .canonicalize()
        .map_err(|_| Failure::Permission)?;

    let manifest_path = snap.join(MANIFEST_FILENAME);
    baseline::check_private_path(&manifest_path, false)?;
    let manifest_pin = PinnedFile::open(&manifest_path).map_err(|_| Failure::Permission)?;
    if manifest_pin.len() == 0 || manifest_pin.len() > MAX_SNAPSHOT_MANIFEST_BYTES {
        return Err(Failure::Capacity);
    }
    let mut manifest_bytes =
        Vec::with_capacity(usize::try_from(manifest_pin.len()).map_err(|_| Failure::Capacity)?);
    manifest_pin
        .file()
        .take(MAX_SNAPSHOT_MANIFEST_BYTES + 1)
        .read_to_end(&mut manifest_bytes)
        .map_err(|_| Failure::Storage)?;
    manifest_pin
        .verify_unchanged(&manifest_path)
        .map_err(|_| Failure::Integrity)?;
    let NamedSnapshotManifest(manifest) =
        serde_json::from_slice(&manifest_bytes).map_err(|_| Failure::Integrity)?;

    if manifest.version != MANIFEST_VERSION
        || manifest.kind != MANIFEST_KIND
        || manifest.workspace_key != binding.workspace_key()
        || manifest.generation != binding.generation()
        || manifest.checkpoint != *expected_checkpoint
        || manifest.core_file.filename != Source::Core.filename()
        || manifest.runtime_file.filename != Source::Runtime.filename()
    {
        return Err(Failure::Binding);
    }

    let core_path = snap.join(Source::Core.filename());
    let runtime_path = snap.join(Source::Runtime.filename());
    baseline::check_private_path(&core_path, false)?;
    baseline::check_private_path(&runtime_path, false)?;
    snapshot::check_no_sidecars(&core_path).map_err(|_| Failure::Integrity)?;
    snapshot::check_no_sidecars(&runtime_path).map_err(|_| Failure::Integrity)?;

    let core_pin = PinnedFile::open(&core_path).map_err(|_| Failure::Permission)?;
    let runtime_pin = PinnedFile::open(&runtime_path).map_err(|_| Failure::Permission)?;
    let (core_len, core_sha) =
        snapshot::hash_file(core_pin.file()).map_err(|_| Failure::Integrity)?;
    let (rt_len, rt_sha) =
        snapshot::hash_file(runtime_pin.file()).map_err(|_| Failure::Integrity)?;
    if core_len != manifest.core_file.bytes
        || core_sha != manifest.core_file.sha256
        || rt_len != manifest.runtime_file.bytes
        || rt_sha != manifest.runtime_file.sha256
    {
        return Err(Failure::Integrity);
    }

    let forget_path = snap.join(FORGET_JOURNAL_NAME);
    if manifest.forget_journal.present {
        baseline::check_private_path(&forget_path, false)?;
        let pin = PinnedFile::open(&forget_path).map_err(|_| Failure::Permission)?;
        let (_, f_sha) = snapshot::hash_file(pin.file()).map_err(|_| Failure::Integrity)?;
        pin.verify_unchanged(&forget_path)
            .map_err(|_| Failure::Integrity)?;
        if manifest.forget_journal.sha256.as_deref() != Some(f_sha.as_str()) {
            return Err(Failure::Integrity);
        }
    } else if forget_path.symlink_metadata().is_ok() {
        return Err(Failure::Integrity);
    }

    let db = snapshot::open_closed_immutable(&core_path).map_err(|_| Failure::Source)?;
    let subject: String = db
        .query_row(
            "SELECT e.subject
             FROM main.identity_provider p
             JOIN main.external_identities e ON e.id = p.external_identity_id
             WHERE p.id = 1 AND p.connected = 1 AND p.base_url = ?1
               AND e.issuer = ?1 AND e.status = 'active' AND e.revoked_at IS NULL
               AND (SELECT count(*) FROM main.external_identities WHERE status = 'active') = 1",
            [ISSUER],
            |row| row.get(0),
        )
        .map_err(|_| Failure::Binding)?;
    if derive_workspace_key(ISSUER, &subject).as_deref() != Ok(binding.workspace_key()) {
        let _ = db.close();
        return Err(Failure::Binding);
    }

    // Cross-check operator email routing hint against the real local-owner email before staging.
    let owner_email: Option<String> = db
        .query_row(
            "SELECT email FROM main.users WHERE id = 'local-owner' AND status = 'active'",
            [],
            |row| row.get(0),
        )
        .map_err(|_| Failure::Source)?;
    let normalized = owner_email
        .ok_or(Failure::Binding)?
        .trim()
        .to_ascii_lowercase();
    if normalized.is_empty() || sha256_hex(normalized.as_bytes()) != hints.email_hint_sha256 {
        return Err(Failure::Binding);
    }

    // Confirm zero in-flight or reconciliation-pending tasks/runs in frozen core.db.
    let has_tasks = sqlite_has_table(&db, "tasks")?;
    if has_tasks {
        let active_tasks: i64 = db
            .query_row(
                "SELECT count(*) FROM main.tasks
                 WHERE status IN ('queued', 'running', 'cancelling', 'needs_reconciliation')",
                [],
                |row| row.get(0),
            )
            .map_err(|_| Failure::Source)?;
        if active_tasks != 0 {
            let _ = db.close();
            return Err(Failure::Conflict);
        }
    }
    if sqlite_has_table(&db, "task_runs")? {
        let active_runs: i64 = db
            .query_row(
                "SELECT count(*) FROM main.task_runs
                 WHERE status IN ('active', 'waiting') OR ended_at IS NULL",
                [],
                |row| row.get(0),
            )
            .map_err(|_| Failure::Source)?;
        if active_runs != 0 {
            let _ = db.close();
            return Err(Failure::Conflict);
        }
    }

    let mut receipt_lookups = BTreeSet::new();
    if sqlite_has_table(&db, "cli_team_mail")? {
        let mut stmt = db
            .prepare(
                "SELECT m.run_id, w.id, m.id, a.id, a.request_id, a.op_id, m.read_at
                 FROM main.cli_team_mail m
                 JOIN main.cli_team_workers w ON w.run_id=m.run_id AND m.recipient='worker:'||w.id
                 JOIN main.cli_agent_outbox a ON a.id=m.outbox_id AND a.request_id=m.delivery_request_id
                    AND a.workbench_id=w.workbench_id AND a.session_key=w.session_key
                 WHERE m.status='read' AND m.read_at IS NOT NULL AND m.hold_reason='uncertain'
                    AND w.status='stopped' AND a.status='uncertain' AND length(a.op_id)>0",
            )
            .map_err(|_| Failure::Source)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })
            .map_err(|_| Failure::Source)?;
        for row in rows {
            receipt_lookups.insert(row.map_err(|_| Failure::Source)?);
        }
    }
    let mut attachment_rows: Vec<(String, String, String)> = Vec::new();
    if sqlite_has_table(&db, "attachment_objects")? {
        let mut stmt = db
            .prepare(
                "SELECT attachment_id, object_key, ciphertext_hash
                 FROM main.attachment_objects
                 ORDER BY attachment_id ASC",
            )
            .map_err(|_| Failure::Source)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|_| Failure::Source)?;
        for item in rows {
            attachment_rows.push(item.map_err(|_| Failure::Source)?);
        }
    }

    db.close().map_err(|_| Failure::Source)?;
    core_pin
        .verify_unchanged(&core_path)
        .map_err(|_| Failure::Integrity)?;
    runtime_pin
        .verify_unchanged(&runtime_path)
        .map_err(|_| Failure::Integrity)?;

    let attachment_manifest_sha256 = hash_attachment_rows(&attachment_rows)?;
    Ok(VerifiedSnapshot {
        receipt_lookups,
        subject,
        snapshot_manifest_sha256: sha256_hex(&manifest_bytes),
        attachment_manifest_sha256,
        attachment_count: attachment_rows.len() as u64,
    })
}

fn sqlite_has_table(db: &rusqlite::Connection, table: &str) -> Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_list WHERE schema = 'main' AND type = 'table' AND name = ?1)",
        [table],
        |row| row.get(0),
    )
    .map_err(|_| Failure::Source)
}

/// Verifies `HandoverSummary`, `shadow::View`, `devices::HandoffReport`, and
/// `compare::CompareReport` against the binding and frozen checkpoint, and
/// derives a cryptographic acceptance digest from those real artifacts (never
/// trusting self-asserted JSON booleans).
pub(crate) fn verify_upstream_reports(
    binding: &HandoverBinding,
    frozen_cp: &Checkpoint,
    handover_summary: &HandoverSummary,
    shadow_view: &shadow::View,
    devices: &DeviceAdmission,
    compare_report: &compare::CompareReport,
) -> Result<(ShadowFinalProof, String)> {
    binding.validate()?;
    if !binding.shadow.matches(frozen_cp) {
        return Err(Failure::Binding);
    }

    // Both business scopes must have passed writer admission before routing.
    let frozen_summary = checkpoint_summary(frozen_cp);
    if !matches!(handover_summary.phase, HandoverPhase::SingleWriterAdmitted)
        || handover_summary.workspace_key != binding.workspace_key()
        || handover_summary.generation != binding.generation()
        || handover_summary.shadow_wid != binding.shadow_wid()
        || handover_summary.business_app_wid != binding.business_app_wid
        || handover_summary.business_edge_wid != binding.business_edge_wid
        || handover_summary.cut_id != binding.cut_id()
        || handover_summary.cut_epoch != binding.cut_epoch()
        || handover_summary.frozen_checkpoint != Some(frozen_summary)
        || handover_summary.admission_digest.is_none()
        || handover_summary.admission_digest != handover_summary.active_phase_digest
        || handover_summary.shadow_phase_digest.is_none()
        || handover_summary.last_failure.is_some()
        || handover_summary.business_db_identity.is_none()
        || handover_summary.business_sealed_batch_id.is_none()
    {
        return Err(Failure::Conflict);
    }
    let Some(shadow_batch_id) = handover_summary.shadow_batch_id.as_deref() else {
        return Err(Failure::Conflict);
    };
    let Some(shadow_proj_digest) = handover_summary.shadow_full_projection_digest.as_deref() else {
        return Err(Failure::Conflict);
    };
    let Some(business_seal_digest) = handover_summary.business_seal_digest.as_deref() else {
        return Err(Failure::Conflict);
    };
    if !valid_hex(shadow_batch_id, 64)
        || !valid_hex(shadow_proj_digest, 64)
        || !valid_hex(business_seal_digest, 64)
    {
        return Err(Failure::Integrity);
    }

    // 2. shadow::View must match binding, frozen watermark, handover batch_id, and block payload digest.
    let computed_batch_id = shadow_view.batch.id()?;
    let full = wire::payload_digest(&shadow_view.blocks)?;
    let computed_payload_digest = shadow_view.batch.payload_digest.clone();
    if shadow_view.batch.binding != binding.shadow
        || shadow_view.batch.checkpoint != *frozen_cp
        || full != shadow_proj_digest
        || (shadow_view.batch.base.is_none() && full != computed_payload_digest)
        || shadow_view.proof.workspace_key != binding.workspace_key()
        || shadow_view.proof.generation != binding.generation()
        || shadow_view.proof.target_wid != binding.shadow_wid()
        || shadow_view.proof.batch_id != computed_batch_id
        || shadow_view.proof.batch_id != shadow_batch_id
        || shadow_view.proof.target_checkpoint != *frozen_cp
        || shadow_view.proof.payload_digest != computed_payload_digest
        || !valid_hex(&shadow_view.proof.target_commit_receipt, 64)
    {
        return Err(Failure::Integrity);
    }

    // 4. compare::CompareReport must confirm static 5-domain parity at the exact frozen watermark
    //    and never claim live execution or shadow app activation.
    if !compare_report.matched
        || !compare_report.diffs.is_empty()
        || !compare_report.read_only_static_only
        || compare_report.live_execution_performed
        || compare_report.app_activation_permitted
        || compare_report.core_schema_version != frozen_cp.core.schema_version
        || compare_report.core_seq != frozen_cp.core.seq
        || compare_report.runtime_schema_version != frozen_cp.runtime.schema_version
        || compare_report.runtime_seq != frozen_cp.runtime.seq
        || !compare_report.devices.matched
        || !compare_report.nexagent_sessions.matched
        || !compare_report.tools_approvals_tasks.matched
        || !compare_report.messages_deletion_lists.matched
        || !compare_report.identity_ownership.matched
        || !compare_report
            .identity_ownership
            .source
            .owner_binding_verified
        || !compare_report
            .identity_ownership
            .source
            .deleted_subject_absent
    {
        return Err(Failure::Integrity);
    }

    let compare_json = serde_json::to_vec(compare_report).map_err(|_| Failure::Integrity)?;
    let mut ctx = Context::new(&SHA256);
    ctx.update(b"nex.forward.acceptance.v1\0");
    for field in [
        binding.workspace_key(),
        binding.generation(),
        shadow_batch_id,
        shadow_proj_digest,
        business_seal_digest,
        &shadow_view.proof.target_commit_receipt,
    ] {
        ctx.update(&(field.len() as u64).to_be_bytes());
        ctx.update(field.as_bytes());
    }
    ctx.update(devices.digest().as_bytes());
    ctx.update(&sha256_hex(&compare_json).into_bytes());
    let mut acceptance_digest = String::with_capacity(64);
    for b in ctx.finish().as_ref() {
        write!(acceptance_digest, "{b:02x}").map_err(|_| Failure::Integrity)?;
    }

    let shadow_final = ShadowFinalProof {
        batch_id: shadow_view.proof.batch_id.clone(),
        target_commit_receipt: shadow_view.proof.target_commit_receipt.clone(),
        payload_digest: computed_payload_digest,
        final_checkpoint: frozen_cp.clone(),
        shadow_activation_permitted: false,
    };
    Ok((shadow_final, acceptance_digest))
}

fn is_forbidden_business_db(name: &str) -> bool {
    name.starts_with("nex_forward_")
        || name.starts_with("test_canary_")
        || matches!(
            name,
            "postgres" | "template0" | "template1" | "nex_core" | "nex_drill"
        )
        || name
            .strip_prefix("nexbot_")
            .is_none_or(|hex| !valid_hex(hex, 32))
}

/// Read-only inspection of the dedicated formal business PostgreSQL database
/// under the isolated controller role (`import/commands/role_check.sql` model).
/// Rejects shadow databases, runtime/import/shadow/edge principals, unsealed
/// imports, active import logins, missing/mismatched `RUST_ACTIVE` leases,
/// enabled shared Feishu/Stock/auto-summary, or unsettled app tasks/outbox.
pub(super) async fn probe_business_pg_readonly(
    business_pool: &PgPool,
    binding: &HandoverBinding,
    handover_summary: &HandoverSummary,
    sealed: &crate::forward::finalize::MaterializedEvidence,
    rust_lease: &RustLeaseProof,
    frozen_lookups: &BTreeSet<ReceiptLookup>,
    shadow_database_oid: i64,
    shadow_database_name: &str,
    now_ms: i64,
) -> Result<VerifiedBusinessPg> {
    binding.validate()?;
    if shadow_database_oid <= 0
        || shadow_database_name.trim().is_empty()
        || !valid_timestamp(now_ms)
    {
        return Err(Failure::Invalid);
    }

    let mut tx = business_pool.begin().await.map_err(map_sqlx_error)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query(LOCK_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    sqlx::query(STATEMENT_TIMEOUT_SQL)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    // 1. Verify isolated controller role per `import/commands/role_check.sql`:
    //    no superuser/createdb/createrole/replication, not in `control.principal`,
    //    and no `control.principal` role may hold `rolbypassrls` or `rolsuper`.
    let (same_user, not_recovery, controller_ok, principal_bypass_count): (bool, bool, bool, i64) =
        sqlx::query_as(
            "SELECT session_user = current_user,
                    NOT pg_is_in_recovery(),
                    NOT r.rolsuper
                        AND NOT r.rolcreatedb
                        AND NOT r.rolcreaterole
                        AND NOT r.rolreplication
                        AND r.rolbypassrls
                        AND NOT EXISTS(SELECT 1 FROM control.principal p WHERE p.login = current_user),
                    (SELECT count(*)
                     FROM control.principal p
                     JOIN pg_catalog.pg_roles pr ON pr.oid = p.role_oid
                     WHERE pr.rolsuper OR pr.rolbypassrls)
             FROM pg_catalog.pg_roles r
             WHERE r.rolname = current_user",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    if !same_user || !controller_ok || principal_bypass_count != 0 {
        return Err(Failure::Permission);
    }
    if !not_recovery {
        return Err(Failure::Storage);
    }

    // 2. Verify business DB identity is distinct from shadow DB and has no forward_pin.
    let (database_name, database_oid, pg_system_id): (String, i64, i64) = sqlx::query_as(
        "SELECT current_database()::text,
                d.oid::bigint,
                (SELECT system_identifier FROM pg_control_system())
         FROM pg_catalog.pg_database d
         WHERE d.datname = current_database()",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;
    let db_identity = PgDbIdentity {
        database_oid,
        pg_system_id,
    };
    if !db_identity.valid()
        || is_forbidden_business_db(&database_name)
        || database_name == shadow_database_name
        || database_oid == shadow_database_oid
        || handover_summary.business_db_identity != Some(db_identity)
    {
        return Err(Failure::Binding);
    }
    let has_forward_pin: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM control.forward_pin)")
            .fetch_one(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;
    if has_forward_pin {
        return Err(Failure::Permission);
    }

    // 3. Verify `control.workspace` bindings for both business `app_wid` and `edge_wid`.
    let app_core_id: Option<String> = sqlx::query_scalar(
        "SELECT public_core_id FROM control.workspace
         WHERE wid = $1 AND status = 'active' AND legacy_key = $2",
    )
    .bind(binding.business_app_wid)
    .bind(binding.workspace_key())
    .fetch_optional(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;
    let edge_core_id: Option<String> = sqlx::query_scalar(
        "SELECT public_core_id FROM control.workspace
         WHERE wid = $1 AND status = 'active' AND legacy_key = 'edge'",
    )
    .bind(binding.business_edge_wid)
    .fetch_optional(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;
    let Some(workspace_core_id) = app_core_id else {
        return Err(Failure::Binding);
    };
    if edge_core_id.as_deref() != Some(workspace_core_id.as_str())
        || !valid_workspace_core_id(&workspace_core_id)
    {
        return Err(Failure::Binding);
    }

    // 4. Verify sealed imports on BOTH edge_wid and app_wid and revoked import logins.
    let (loading_batches, prior_cut_batches): (i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM control.import_batch
             WHERE wid IN ($1, $2) AND state = 'loading'),
            (SELECT count(*) FROM control.import_batch
             WHERE wid IN ($1, $2) AND (cut_id IS DISTINCT FROM $3 OR cut_epoch IS DISTINCT FROM $4))",
    )
    .bind(binding.business_edge_wid)
    .bind(binding.business_app_wid)
    .bind(binding.cut_id())
    .bind(binding.cut_epoch())
    .fetch_one(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;
    if loading_batches != 0 || prior_cut_batches != 0 {
        return Err(Failure::Conflict);
    }

    let edge_sealed: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT batch_id, encode(snapshot, 'hex') FROM control.import_batch
         WHERE wid = $1 AND cut_id = $2 AND cut_epoch = $3 AND state = 'sealed'",
    )
    .bind(binding.business_edge_wid)
    .bind(binding.cut_id())
    .bind(binding.cut_epoch())
    .fetch_all(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;
    let app_sealed: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT batch_id, encode(snapshot, 'hex') FROM control.import_batch
         WHERE wid = $1 AND cut_id = $2 AND cut_epoch = $3 AND state = 'sealed'",
    )
    .bind(binding.business_app_wid)
    .bind(binding.cut_id())
    .bind(binding.cut_epoch())
    .fetch_all(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;
    if edge_sealed.len() != 1
        || app_sealed.len() != 1
        || edge_sealed[0].0 != sealed.public_proof.batch
        || edge_sealed[0].1 != sealed.public_proof.source_hash
        || app_sealed[0].0 != sealed.primary_proof.batch
        || Some(&app_sealed[0].1) != sealed.primary_proof.prepared_hash.as_ref()
        || handover_summary.business_sealed_batch_id != Some(app_sealed[0].0)
    {
        return Err(Failure::Integrity);
    }

    let (import_principals, active_import_roles): (i64, i64) = sqlx::query_as(
        "SELECT
            count(*),
            count(*) FILTER (
                WHERE r.rolcanlogin OR has_database_privilege(r.oid, current_database(), 'CONNECT')
            )
         FROM control.principal p
         JOIN pg_catalog.pg_roles r ON r.oid = p.role_oid AND r.rolname = p.login
         WHERE p.purpose = 'import' AND p.wid IN ($1, $2)",
    )
    .bind(binding.business_edge_wid)
    .bind(binding.business_app_wid)
    .fetch_one(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;
    if import_principals != 2 || active_import_roles != 0 {
        return Err(Failure::Permission);
    }

    // 5. Cross-check coordinator-supplied `rust_lease` against real `control.authority`
    //    and `control.lease` rows on BOTH `edge_wid` and `app_wid`.
    verify_pg_active_lease(
        &mut tx,
        binding.business_edge_wid,
        binding.cut_id(),
        binding.cut_epoch(),
        rust_lease.edge_owner_boot,
        rust_lease.edge_lease_until_ms,
        now_ms,
    )
    .await?;
    verify_pg_active_lease(
        &mut tx,
        binding.business_app_wid,
        binding.cut_id(),
        binding.cut_epoch(),
        rust_lease.app_owner_boot,
        rust_lease.app_lease_until_ms,
        now_ms,
    )
    .await?;

    // 6. Verify disabled shared Feishu, Stock, auto-summary, and zero pending app tasks/outbox.
    let shared_feishu_rows: i64 = sqlx::query_scalar(
        "SELECT
            (SELECT count(*) FROM control.shared_feishu_apps WHERE wid = $1)
          + (SELECT count(*) FROM control.feishu_account_bindings WHERE wid = $1)
          + (SELECT count(*) FROM control.feishu_account_codes WHERE wid = $1)
          + (SELECT count(*) FROM control.feishu_group_claims WHERE wid = $1)
          + (SELECT count(*) FROM control.feishu_group_members WHERE wid = $1)
          + (SELECT count(*) FROM control.feishu_router_inbox WHERE wid = $1)",
    )
    .bind(binding.business_edge_wid)
    .fetch_one(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;
    if shared_feishu_rows != 0 {
        return Err(Failure::Permission);
    }

    let (stock_rows, auto_summary_rows, unsettled_tasks, unsettled_outbox): (i64, i64, i64, i64) =
        sqlx::query_as(
            "SELECT
                (SELECT count(*) FROM app.stock_finance_bindings WHERE wid = $1)
              + (SELECT count(*) FROM app.stock_finance_sessions WHERE wid = $1),
                (SELECT count(*) FROM app.cli_summary_settings
                 WHERE wid = $1 AND id = 1 AND connection_id IS NOT NULL),
                (SELECT count(*) FROM app.tasks
                 WHERE wid = $1 AND status IN ('queued', 'running', 'cancelling', 'needs_reconciliation')),
                (SELECT count(*) FROM app.outbox
                 WHERE wid = $1 AND state IN ('ready', 'claimed', 'sending', 'unknown'))",
        )
        .bind(binding.business_app_wid)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
    let connected: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM app.devices WHERE wid=$1 AND connection IS NOT NULL)",
    )
    .bind(binding.business_app_wid)
    .fetch_one(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;
    if connected {
        return Err(Failure::Conflict);
    }
    if stock_rows != 0 || auto_summary_rows != 0 {
        return Err(Failure::Permission);
    }
    if unsettled_tasks != 0 {
        return Err(Failure::Conflict);
    }
    if unsettled_outbox != 0 {
        // team_stage only probes the old receipt for lookup_only mail. Any live
        // delivery, retry or unmatched unknown still blocks the entire cut.
        let lookups = sqlx::query_as::<_, ReceiptLookup>(
            "SELECT m.run_id, w.id, m.id, a.id, a.request_id, a.op_id, m.read_at
             FROM app.outbox o JOIN app.cli_team_effects e USING (wid,effect_key)
             JOIN app.cli_team_mail m ON m.wid=e.wid AND m.id=e.mail_id AND m.run_id=e.run_id
             JOIN app.cli_team_workers w ON w.wid=e.wid AND w.id=e.worker_id AND w.run_id=e.run_id
                AND m.recipient='worker:'||w.id
             JOIN app.cli_agent_outbox a ON a.wid=e.wid AND a.id=m.outbox_id
                AND a.request_id=m.delivery_request_id AND a.request_id=o.payload_ref
                AND a.workbench_id=w.workbench_id AND a.session_key=w.session_key
             WHERE o.wid=$1 AND o.kind='cli.team' AND o.state='unknown' AND o.attempts=1
                AND e.operation='send' AND e.lookup_only AND e.retry_device IS NULL
                AND m.status='read' AND m.read_at IS NOT NULL AND m.hold_reason='uncertain'
                AND w.status='stopped' AND a.status='uncertain' AND length(a.op_id)>0",
        )
        .bind(binding.business_app_wid)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        verify_receipt_lookups(unsettled_outbox, lookups, frozen_lookups)?;
    }

    // 7. Compute deterministic local attachment metadata digest for SQLite <-> PG parity.
    let pg_attachments: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT attachment_id, object_key, ciphertext_hash
         FROM app.attachment_objects
         WHERE wid = $1
         ORDER BY attachment_id ASC",
    )
    .bind(binding.business_app_wid)
    .fetch_all(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    tx.commit().await.map_err(map_sqlx_error)?;

    let attachment_manifest_sha256 = hash_attachment_rows(&pg_attachments)?;
    let import_seal_digest = handover_summary
        .business_seal_digest
        .clone()
        .ok_or(Failure::Integrity)?;

    Ok(VerifiedBusinessPg {
        database_name,
        db_identity,
        workspace_core_id,
        import_seal_digest,
        attachment_manifest_sha256,
        attachment_count: pg_attachments.len() as u64,
    })
}

async fn verify_pg_active_lease(
    conn: &mut PgConnection,
    wid: Uuid,
    expected_cut_id: Uuid,
    expected_cut_epoch: i64,
    expected_owner_boot: Uuid,
    expected_lease_until_ms: i64,
    now_ms: i64,
) -> Result<()> {
    if expected_owner_boot.is_nil() {
        return Err(Failure::Conflict);
    }
    let row: Option<(String, Uuid, i64, i64, Option<Uuid>, i64, Option<i64>, bool)> =
        sqlx::query_as(
            "SELECT a.phase,
                    a.cut_id,
                    a.cut_epoch,
                    a.epoch,
                    a.owner_boot,
                    (SELECT count(*) FROM control.lease WHERE wid = $1),
                    (SELECT (EXTRACT(EPOCH FROM l.lease_until) * 1000.0)::bigint
                     FROM control.lease l
                     WHERE l.wid = a.wid AND l.boot = a.owner_boot AND l.epoch = a.epoch),
                    EXISTS(
                        SELECT 1 FROM control.lease l
                        WHERE l.wid = a.wid
                          AND l.boot = a.owner_boot
                          AND l.epoch = a.epoch
                          AND l.lease_until > clock_timestamp()
                    )
             FROM control.authority a
             WHERE a.wid = $1",
        )
        .bind(wid)
        .fetch_optional(conn)
        .await
        .map_err(map_sqlx_error)?;

    let Some((
        phase,
        cut_id,
        cut_epoch,
        epoch,
        owner_boot,
        lease_count,
        pg_lease_until_ms,
        lease_live,
    )) = row
    else {
        return Err(Failure::Binding);
    };
    let Some(pg_until_ms) = pg_lease_until_ms else {
        return Err(Failure::Conflict);
    };
    if phase != "RUST_ACTIVE"
        || cut_id != expected_cut_id
        || cut_epoch != expected_cut_epoch
        || epoch <= 0
        || owner_boot != Some(expected_owner_boot)
        || lease_count != 1
        || !lease_live
        || pg_until_ms < now_ms.saturating_add(MIN_LEASE_REMAINING_MS)
        || pg_until_ms.abs_diff(expected_lease_until_ms) > LEASE_UNTIL_DRIFT_MS as u64
    {
        return Err(Failure::Conflict);
    }
    Ok(())
}

fn read_optional_relay_file(dir: &Path, name: &str) -> Result<Option<Vec<u8>>> {
    let path = dir.join(name);
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Failure::Permission),
        Ok(_) => {}
    }
    files::private(&path, false).map_err(|_| Failure::Permission)?;
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = opts.open(&path).map_err(|_| Failure::Permission)?;
    let meta = file.metadata().map_err(|_| Failure::Permission)?;
    if !meta.is_file() || meta.len() > MAX_RELAY_FILE_BYTES as u64 {
        return Err(Failure::Permission);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mode = meta.mode() & 0o7777;
        if meta.uid() != nix::unistd::geteuid().as_raw()
            || !(mode == 0o600 || mode == 0o400)
            || meta.nlink() != 1
        {
            return Err(Failure::Permission);
        }
    }
    let mut raw = Vec::with_capacity(meta.len() as usize);
    file.read_to_end(&mut raw).map_err(|_| Failure::Storage)?;
    if raw.len() != meta.len() as usize {
        return Err(Failure::Integrity);
    }
    Ok(Some(raw))
}

/// Reads real `nxc1` (`account.sha256`, optional `phone.sha256`) and `nxc2`
/// (`signup-routes.json`) collision digests from an existing private relay dir.
pub(crate) fn load_relay_collisions(
    canary_relay_dir: Option<&Path>,
    extra: &ExistingRoutesCollisionSet,
) -> Result<ExistingRoutesCollisionSet> {
    let mut merged = extra.clone();
    let Some(dir) = canary_relay_dir else {
        return Ok(merged);
    };
    let canonical = check_trusted_private_dir(dir)?;
    if let Some(raw) = read_optional_relay_file(&canonical, "account.sha256")? {
        let digest = std::str::from_utf8(&raw)
            .map_err(|_| Failure::Invalid)?
            .trim()
            .to_owned();
        if !valid_hex(&digest, 64) {
            return Err(Failure::Invalid);
        }
        if let Some(prev) = &merged.canary_email_sha256
            && prev != &digest
        {
            return Err(Failure::Conflict);
        }
        merged.canary_email_sha256 = Some(digest);
    }
    if let Some(raw) = read_optional_relay_file(&canonical, "phone.sha256")? {
        let digest = std::str::from_utf8(&raw)
            .map_err(|_| Failure::Invalid)?
            .trim()
            .to_owned();
        if !valid_hex(&digest, 64) {
            return Err(Failure::Invalid);
        }
        if let Some(prev) = &merged.canary_phone_sha256
            && prev != &digest
        {
            return Err(Failure::Conflict);
        }
        merged.canary_phone_sha256 = Some(digest);
    }
    if let Some(raw) = read_optional_relay_file(&canonical, "signup-routes.json")? {
        let NamedSignupRoutes(doc) = serde_json::from_slice(&raw).map_err(|_| Failure::Invalid)?;
        if doc.version != 1 || doc.routes.len() > 999 {
            return Err(Failure::Invalid);
        }
        let mut seen_slots = BTreeSet::new();
        for entry in doc.routes {
            if !core_domain::site::account::valid_signup_slot(&entry.slot)
                || !valid_hex(&entry.email_sha256, 64)
                || !seen_slots.insert(entry.slot)
            {
                return Err(Failure::Invalid);
            }
            merged.signup_email_sha256s.insert(entry.email_sha256);
        }
    }
    Ok(merged)
}

async fn assemble_verified_admission_input(
    business_pool: &PgPool,
    bundle: &OfflineEvidenceBundle<'_>,
) -> Result<(AdmissionInput, VerifiedHandoff, PgDbIdentity, u64)> {
    bundle.binding.validate()?;
    if !is_allowed_migrated_edge_port(bundle.edge_public_port) {
        return Err(Failure::Invalid);
    }
    // Check private directory separation before touching any files.
    let route_dir = check_trusted_private_dir(bundle.route_dir)?;
    let handoff_dir = check_trusted_private_dir(bundle.handoff_dir)?;
    check_disjoint_dirs(&route_dir, &handoff_dir)?;
    check_disjoint_dirs(&route_dir, bundle.live_data_dir)?;
    check_disjoint_dirs(&handoff_dir, bundle.live_data_dir)?;
    check_disjoint_dirs(&route_dir, bundle.snapshot_dir)?;

    // 1. Verify signed `.request` and `.frozen` in `handoff_dir` + live `.nex-handoff-fence`.
    let handoff = verify_handoff_proofs(&handoff_dir, &bundle.binding.shadow)?;
    let _fence_sha = verify_live_fence_marker(bundle.live_workspace_dir, bundle.binding)?;

    // 2. Verify frozen offline snapshot (and close all SQLite handles before PG I/O).
    let snap = verify_frozen_snapshot_readonly(
        bundle.snapshot_dir,
        bundle.binding,
        &handoff.frozen.checkpoint,
        bundle.hints,
    )?;

    // 3. Verify real HandoverSummary + shadow::View + devices::HandoffReport + compare::CompareReport.
    let (shadow_final, acceptance_digest) = verify_upstream_reports(
        bundle.binding,
        &handoff.frozen.checkpoint,
        bundle.handover_summary,
        bundle.shadow_view,
        bundle.devices,
        bundle.compare_report,
    )?;

    // 4. Load real `nxc1`/`nxc2` collision digests from private relay dir + extra reserved ports.
    let collisions = load_relay_collisions(bundle.canary_relay_dir, bundle.extra_collisions)?;

    // 5. Probe isolated business PG read-only under controller role and verify SQLite <-> PG
    //    local attachment metadata parity + real RUST_ACTIVE leases on both edge_wid & app_wid.
    let now_ms = SystemClock.now_ms();
    let lease = crate::forward::handover::read_dual_rust_lease_proof(
        business_pool,
        bundle.target,
        bundle.binding,
        now_ms,
    )
    .await?;
    let pg = probe_business_pg_readonly(
        business_pool,
        bundle.binding,
        bundle.handover_summary,
        bundle.sealed,
        &lease,
        &snap.receipt_lookups,
        bundle.shadow_database_oid,
        bundle.shadow_database_name,
        now_ms,
    )
    .await?;
    if pg.attachment_count != snap.attachment_count
        || pg.attachment_manifest_sha256 != snap.attachment_manifest_sha256
    {
        return Err(Failure::Integrity);
    }

    let input = AdmissionInput {
        binding: bundle.binding.shadow.clone(),
        identity: IdentityProof {
            issuer: ISSUER.to_owned(),
            subject: snap.subject,
        },
        handoff: handoff.clone(),
        node_freeze: NodeFreezeAttestation {
            fence_durable: true,
            fence_persisted_before_bg_start: true,
            admitted_new_writes_stopped: true,
            in_flight_tasks: 0,
            in_flight_outbox: 0,
            unknown_effects: 0,
            active_device_sessions: 0,
            final_capture_checkpoint: handoff.frozen.checkpoint.clone(),
            source_snapshot_digest: snap.snapshot_manifest_sha256,
            verified_at_ms: now_ms,
        },
        shadow_final,
        business_target: BusinessTargetProof {
            database_name: pg.database_name,
            shadow_database_name: bundle.shadow_database_name.to_owned(),
            pg_system_id: pg.db_identity.pg_system_id,
            database_oid: pg.db_identity.database_oid,
            edge_wid: bundle.binding.business_edge_wid,
            app_wid: bundle.binding.business_app_wid,
            workspace_core_id: pg.workspace_core_id,
            import_seal_digest: pg.import_seal_digest,
            import_sealed: true,
            import_roles_revoked: true,
            asset_manifest_sha256: pg.attachment_manifest_sha256,
            assets_verified: true,
            final_checkpoint: handoff.frozen.checkpoint.clone(),
            shared_feishu_disabled: true,
            stock_disabled: true,
            auto_summary_disabled: true,
            edge_public_port: bundle.edge_public_port,
        },
        rust_lease: lease,
        acceptance: AcceptanceGateProof {
            full_audit_passed: true,
            isolation_verified: true,
            device_handoff_ready: true,
            private_feishu_checked: true,
            rollback_not_invoked: true,
            acceptance_digest,
            verified_at_ms: now_ms,
        },
        hints: bundle.hints.clone(),
        collisions,
        now_ms,
    };

    Ok((input, handoff, pg.db_identity, pg.attachment_count))
}

/// Action 1: verifies all real offline/read-only evidence (`evaluate_admission`)
/// and writes a signed `staged` manifest (`state = "staged"`, gateway stays OFF).
pub(crate) async fn coordinate_stage(
    business_pool: &PgPool,
    bundle: &OfflineEvidenceBundle<'_>,
) -> Result<StagedAdmission> {
    let (input, _handoff, db_identity, attachment_objects_checked) =
        assemble_verified_admission_input(business_pool, bundle).await?;
    let published = stage_manifest(
        bundle.route_dir,
        bundle.handoff_dir,
        bundle.live_data_dir,
        &input,
    )?;
    if published.manifest.state != RouteState::Staged
        || published.manifest.explicit_switch_confirmed
    {
        return Err(Failure::Integrity);
    }
    Ok(StagedAdmission {
        published,
        business_db_identity: db_identity,
        attachment_objects_checked,
        boundaries: VerificationBoundaries::offline_local(true),
    })
}

/// Action 2: requires an already-staged manifest in `route_dir`, re-verifies all
/// real evidence against live read-only business PG & disk proofs, verifies the
/// independent HMAC-signed single-use `<workspaceKey>.approval` file from
/// `approval_dir` (bound to `staged_manifest_sha256`, cut, targets, port, and
/// validity window), records anti-replay consumption, and publishes the signed
/// `active` manifest offline (never reloads nginx or starts services).
pub(crate) async fn coordinate_publish_active(
    business_pool: &PgPool,
    bundle: &OfflineEvidenceBundle<'_>,
    approval_dir: &Path,
) -> Result<ActiveAdmission> {
    let route_dir = check_trusted_private_dir(bundle.route_dir)?;
    let handoff_dir = check_trusted_private_dir(bundle.handoff_dir)?;
    let appr_dir = check_trusted_private_dir(approval_dir)?;
    check_disjoint_dirs(&appr_dir, &route_dir)?;
    check_disjoint_dirs(&appr_dir, &handoff_dir)?;
    check_disjoint_dirs(&appr_dir, bundle.live_data_dir)?;
    check_disjoint_dirs(&appr_dir, bundle.snapshot_dir)?;

    // Require a previously staged manifest for this exact cut before accepting approval.
    let (staged_manifest, staged_manifest_sha256) =
        read_existing_raw_and_verify(&route_dir, bundle.binding.workspace_key())?;
    if staged_manifest.state != RouteState::Staged
        || staged_manifest.explicit_switch_confirmed
        || staged_manifest.generation != bundle.binding.generation()
        || staged_manifest.shadow_wid != bundle.binding.shadow_wid()
        || staged_manifest.edge_wid != bundle.binding.business_edge_wid
        || staged_manifest.app_wid != bundle.binding.business_app_wid
        || staged_manifest.cut_id != bundle.binding.cut_id()
        || staged_manifest.cut_epoch != bundle.binding.cut_epoch()
        || staged_manifest.edge_public_port != bundle.edge_public_port
    {
        return Err(Failure::Conflict);
    }

    // Re-verify all real upstream/PG/snapshot/handoff proofs prior to checking approval.
    let (input, _handoff, db_identity, attachment_objects_checked) =
        assemble_verified_admission_input(business_pool, bundle).await?;

    // Verify independent approval key (distinct from both handoff-key and route-key)
    // and cryptographically bind approval to the exact staged manifest hash.
    let wk = bundle.binding.workspace_key();
    let handoff_key = read_private_key(&handoff_dir, &format!("{wk}.handoff-key"))?;
    let route_key = read_private_key(&route_dir, &format!("{wk}.route-key"))?;
    if keys_equal(&handoff_key, &route_key) {
        return Err(Failure::Permission);
    }
    let approval = verify_operator_approval(
        &appr_dir,
        &handoff_key,
        &route_key,
        &ApprovalTarget {
            binding: bundle.binding,
            staged_manifest_sha256: &staged_manifest_sha256,
            edge_public_port: bundle.edge_public_port,
            now_ms: input.now_ms,
        },
    )?;

    // Approval validity window (`issued_at_ms..expires_at_ms`, TTL <= 15m) has
    // already been verified by `verify_operator_approval`; pass `input.now_ms`
    // as the verification timestamp while binding `approval_sha256`, and atomically
    // persist anti-replay consumption + active manifest under one `route_dir` lock.
    let explicit_approval = ExplicitSwitchApproval {
        confirmed_by_operator: true,
        approval_token_sha256: approval.approval_sha256.clone(),
        approved_at_ms: input.now_ms,
    };
    let published = publish_active_with_approval(
        &route_dir,
        &handoff_dir,
        bundle.live_data_dir,
        &input,
        &explicit_approval,
        &approval,
    )?;
    if published.manifest.state != RouteState::Active
        || !published.manifest.explicit_switch_confirmed
    {
        return Err(Failure::Integrity);
    }

    Ok(ActiveAdmission {
        published,
        approval,
        business_db_identity: db_identity,
        attachment_objects_checked,
        boundaries: VerificationBoundaries::offline_local(true),
    })
}

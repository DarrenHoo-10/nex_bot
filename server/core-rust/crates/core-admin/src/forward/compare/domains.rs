//! Core semantic query aggregators, keyed streaming content fingerprints,
//! and low-sensitivity diff reporting across the 5 comparison areas.
use super::super::{
    Checkpoint, progress,
    project::{ColumnMeta, TypedValue},
    wire::{self, Failure},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::site::config::ISSUER;
use ring::{constant_time, hmac};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use zeroize::Zeroizing;

const COMPARE_KEY_DOMAIN: &[u8] = b"nex.forward.compare.v1\0";
const COLUMN_DIGEST_DOMAIN: &[u8] = b"nex.forward.compare.columns.v1\0";
const ROW_DIGEST_DOMAIN: &[u8] = b"nex.forward.compare.rows.v1\0";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainArea {
    Devices,
    NexAgentSessions,
    ToolsApprovalsTasks,
    MessagesDeletionLists,
    IdentityOwnership,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffCode {
    MissingShadowProjection,
    ShadowRowCountMismatch,
    ShadowContentDigestMismatch,
    ShadowColumnSchemaMismatch,
    ApprovalProofCountMismatch,
    ForgetJournalCountMismatch,
    PendingDeletionJobPresent,
    IdentityOwnershipMismatch,
    DeletedSubjectPresent,
    UnfinishedForgetRulePresent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DiffEntry {
    pub area: DomainArea,
    pub projection: &'static str,
    pub code: DiffCode,
    pub source_count: u64,
    pub shadow_count: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct DevicesCounts {
    pub devices_total: u64,
    pub devices_active: u64,
    pub devices_revoked: u64,
    pub credentials_total: u64,
    pub credentials_active: u64,
    pub enrollments_total: u64,
    pub enrollments_pending: u64,
    pub grants_total: u64,
    pub grants_active: u64,
    pub local_grants_total: u64,
    pub local_grants_active: u64,
    pub resource_leases_total: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DevicesComparison {
    pub matched: bool,
    pub source: DevicesCounts,
    pub shadow: DevicesCounts,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct NexAgentSessionsCounts {
    pub cli_sessions_total: u64,
    pub cli_sessions_visible: u64,
    pub cli_sessions_hidden: u64,
    pub cli_sessions_active_or_waiting: u64,
    pub workbench_total: u64,
    pub workbench_active: u64,
    pub workbench_archived: u64,
    pub workbench_deleted: u64,
    pub workbench_pending_handoff: u64,
    pub cli_turns_total: u64,
    pub cli_items_total: u64,
    pub cli_spans_total: u64,
    pub cli_spans_open: u64,
    pub cli_requests_total: u64,
    pub cli_requests_pending: u64,
    pub runtime_sessions_total: u64,
    pub runtime_sessions_active: u64,
    pub pi_projections_total: u64,
    pub pi_projection_entries_total: u64,
    pub pi_context_checkpoints_total: u64,
    pub pi_conversation_handovers_total: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NexAgentSessionsComparison {
    pub matched: bool,
    pub source: NexAgentSessionsCounts,
    pub shadow: NexAgentSessionsCounts,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ToolsApprovalsTasksCounts {
    pub tool_calls_total: u64,
    pub tool_calls_non_terminal: u64,
    pub tool_calls_with_result_hash: u64,
    pub approvals_total: u64,
    pub approvals_pending: u64,
    pub approvals_decided: u64,
    pub approvals_consumed: u64,
    pub approval_proofs_total: u64,
    pub approval_settings_total: u64,
    pub approval_rules_total: u64,
    pub tasks_total: u64,
    pub tasks_non_terminal: u64,
    pub task_runs_total: u64,
    pub task_runs_open: u64,
    pub device_calls_total: u64,
    pub device_calls_legacy_unknown: u64,
    pub device_calls_with_receipt: u64,
    pub command_receipts_total: u64,
    pub call_reconciliations_total: u64,
    pub runtime_deliveries_total: u64,
    pub cli_ops_total: u64,
    pub cli_ops_unfinished: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ToolsApprovalsTasksComparison {
    pub matched: bool,
    pub source: ToolsApprovalsTasksCounts,
    pub shadow: ToolsApprovalsTasksCounts,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MessagesDeletionListsCounts {
    pub messages_total: u64,
    pub messages_active: u64,
    pub messages_deleted: u64,
    pub deletion_jobs_total: u64,
    pub deletion_jobs_completed: u64,
    pub deletion_jobs_pending: u64,
    pub forget_rules_total: u64,
    pub forget_rules_completed: u64,
    pub forgotten_tasks_total: u64,
    pub forget_journal_entries_total: u64,
    pub bots_total: u64,
    pub bots_active: u64,
    pub conversations_total: u64,
    pub conversations_active: u64,
    pub agent_topics_total: u64,
    pub todos_total: u64,
    pub todos_active: u64,
    pub todos_deleted: u64,
    pub conversation_inputs_total: u64,
    pub conversation_inputs_privacy_discarded: u64,
    pub conversation_notes_total: u64,
    pub conversation_notes_deleted: u64,
    pub memory_documents_total: u64,
    pub memory_documents_deleted: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MessagesDeletionListsComparison {
    pub matched: bool,
    pub source: MessagesDeletionListsCounts,
    pub shadow: MessagesDeletionListsCounts,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct IdentityOwnershipCounts {
    pub control_users_total: u64,
    pub control_users_active: u64,
    pub app_users_total: u64,
    pub app_users_active: u64,
    pub workspaces_total: u64,
    pub control_memberships_total: u64,
    pub app_memberships_total: u64,
    pub provider_rows_total: u64,
    pub provider_connected_total: u64,
    pub external_identities_total: u64,
    pub external_identities_active: u64,
    pub deleted_subjects_total: u64,
    pub control_user_sessions_total: u64,
    pub control_user_sessions_revoked: u64,
    pub app_user_sessions_total: u64,
    pub client_sessions_total: u64,
    pub identity_revocations_total: u64,
    pub control_preferences_total: u64,
    pub app_preferences_total: u64,
    pub sequences_tracked: u64,
    pub stock_delegations_total: u64,
    pub owner_binding_verified: bool,
    pub deleted_subject_absent: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IdentityOwnershipComparison {
    pub matched: bool,
    pub source: IdentityOwnershipCounts,
    pub shadow: IdentityOwnershipCounts,
}

/// Low-sensitivity read-only comparison report. Contains only typed counts,
/// booleans, capability flags, and closed diff codes; never paths, SQL, PKs,
/// credentials, or plaintext payloads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CompareReport {
    pub matched: bool,
    /// Always `true`: purely static offline + read-only shadow comparison.
    pub read_only_static_only: bool,
    /// Always `false`: never sends live requests, writes, or triggers tools/models/devices.
    pub live_execution_performed: bool,
    /// Always `false`: offline snapshot never proves live device online state.
    pub device_live_online_verified: bool,
    /// Always `true`: device-local-only NexAgent sessions are not fabricated in PG.
    pub device_only_native_sessions_excluded: bool,
    /// Always `false`: shadow comparison never authorizes `app.*` cutover activation.
    pub app_activation_permitted: bool,
    pub core_schema_version: i64,
    pub runtime_schema_version: i64,
    pub core_seq: i64,
    pub runtime_seq: i64,
    pub shadow_blocks_decrypted: usize,
    pub shadow_rows_verified: u64,
    pub devices: DevicesComparison,
    pub nexagent_sessions: NexAgentSessionsComparison,
    pub tools_approvals_tasks: ToolsApprovalsTasksComparison,
    pub messages_deletion_lists: MessagesDeletionListsComparison,
    pub identity_ownership: IdentityOwnershipComparison,
    pub diffs: Vec<DiffEntry>,
}

pub(super) const CORE_PROJECTIONS: &[(&str, DomainArea)] = &[
    // Area 1: Devices & device grants
    ("app.devices", DomainArea::Devices),
    ("app.device_credentials", DomainArea::Devices),
    ("app.device_enrollments", DomainArea::Devices),
    ("app.device_grants", DomainArea::Devices),
    ("app.device_local_grants", DomainArea::Devices),
    ("app.device_resource_leases", DomainArea::Devices),
    // Area 2: NexAgent sessions & recoverable entries + Pi evidence
    ("app.cli_agent_sessions", DomainArea::NexAgentSessions),
    ("app.cli_agent_workbench", DomainArea::NexAgentSessions),
    ("app.cli_agent_turns", DomainArea::NexAgentSessions),
    ("app.cli_agent_items", DomainArea::NexAgentSessions),
    ("app.cli_agent_spans", DomainArea::NexAgentSessions),
    ("app.cli_agent_requests", DomainArea::NexAgentSessions),
    ("app.runtime_sessions", DomainArea::NexAgentSessions),
    ("forward.pi_projections", DomainArea::NexAgentSessions),
    (
        "forward.pi_projection_entries",
        DomainArea::NexAgentSessions,
    ),
    (
        "forward.pi_context_checkpoints",
        DomainArea::NexAgentSessions,
    ),
    (
        "forward.pi_conversation_handovers",
        DomainArea::NexAgentSessions,
    ),
    // Area 3: Tools, approvals, tasks, and receipts
    ("app.tool_calls", DomainArea::ToolsApprovalsTasks),
    ("app.approvals", DomainArea::ToolsApprovalsTasks),
    ("forward.approval_proofs", DomainArea::ToolsApprovalsTasks),
    (
        "app.agent_approval_settings",
        DomainArea::ToolsApprovalsTasks,
    ),
    ("app.agent_approval_rules", DomainArea::ToolsApprovalsTasks),
    ("app.tasks", DomainArea::ToolsApprovalsTasks),
    ("app.task_runs", DomainArea::ToolsApprovalsTasks),
    ("app.device_calls", DomainArea::ToolsApprovalsTasks),
    ("app.command_receipts", DomainArea::ToolsApprovalsTasks),
    ("app.call_reconciliations", DomainArea::ToolsApprovalsTasks),
    ("app.runtime_deliveries", DomainArea::ToolsApprovalsTasks),
    ("app.cli_agent_ops", DomainArea::ToolsApprovalsTasks),
    // Area 4: Message deletion & key lists
    ("app.message", DomainArea::MessagesDeletionLists),
    (
        "app.message_deletion_jobs",
        DomainArea::MessagesDeletionLists,
    ),
    ("app.memory_forget_rules", DomainArea::MessagesDeletionLists),
    (
        "app.memory_forgotten_tasks",
        DomainArea::MessagesDeletionLists,
    ),
    (
        "forward.privacy_forget_journal",
        DomainArea::MessagesDeletionLists,
    ),
    ("app.bots", DomainArea::MessagesDeletionLists),
    ("app.conversations", DomainArea::MessagesDeletionLists),
    ("app.agent_topics", DomainArea::MessagesDeletionLists),
    ("app.todos", DomainArea::MessagesDeletionLists),
    ("app.conversation_inputs", DomainArea::MessagesDeletionLists),
    (
        "app.conversation_note_items",
        DomainArea::MessagesDeletionLists,
    ),
    ("app.memory_documents", DomainArea::MessagesDeletionLists),
    // Area 5: Personal identity ownership
    ("control.users", DomainArea::IdentityOwnership),
    ("app.users", DomainArea::IdentityOwnership),
    ("control.workspaces", DomainArea::IdentityOwnership),
    ("control.memberships", DomainArea::IdentityOwnership),
    ("app.memberships", DomainArea::IdentityOwnership),
    ("control.identity_provider", DomainArea::IdentityOwnership),
    ("control.external_identities", DomainArea::IdentityOwnership),
    ("control.deleted_subjects", DomainArea::IdentityOwnership),
    ("control.user_sessions", DomainArea::IdentityOwnership),
    ("app.user_sessions", DomainArea::IdentityOwnership),
    ("control.client_sessions", DomainArea::IdentityOwnership),
    ("app.client_sessions", DomainArea::IdentityOwnership),
    (
        "control.identity_revocations",
        DomainArea::IdentityOwnership,
    ),
    ("control.user_preferences", DomainArea::IdentityOwnership),
    ("app.user_preferences", DomainArea::IdentityOwnership),
    ("forward.sequences", DomainArea::IdentityOwnership),
    ("forward.stock_delegations", DomainArea::IdentityOwnership),
];

pub(super) fn core_projection_area(projection: &str) -> Option<DomainArea> {
    CORE_PROJECTIONS
        .iter()
        .find_map(|&(name, area)| (name == projection).then_some(area))
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ProjectionFingerprint {
    pub rows: u64,
    pub columns_tag: [u8; 32],
    pub content_tag: [u8; 32],
}

pub(super) struct DomainSnapshot {
    pub projections: BTreeMap<String, ProjectionFingerprint>,
    pub devices: DevicesCounts,
    pub nexagent_sessions: NexAgentSessionsCounts,
    pub tools_approvals_tasks: ToolsApprovalsTasksCounts,
    pub messages_deletion_lists: MessagesDeletionListsCounts,
    pub identity_ownership: IdentityOwnershipCounts,
    pub blocks_decrypted: usize,
    pub rows_verified: u64,
}

#[derive(Default)]
struct IdentityScratch {
    provider_connected_ext: Option<(String, String)>,
    provider_count_matched: usize,
    active_identities: Vec<(String, String, String)>,
    deleted_pairs: BTreeSet<(String, String)>,
}

impl IdentityScratch {
    fn evaluate(&self, expected_workspace_key: &str) -> (bool, bool) {
        let Some((base_url, ext_id)) = &self.provider_connected_ext else {
            return (false, false);
        };
        if self.provider_count_matched != 1 || self.active_identities.len() != 1 {
            return (false, false);
        }
        let (id, issuer, subject) = &self.active_identities[0];
        if id != ext_id || issuer != base_url || issuer != ISSUER {
            return (false, false);
        }
        let owner_ok = progress::derive_workspace_key(issuer, subject).as_deref()
            == Ok(expected_workspace_key);
        let not_deleted = !self
            .deleted_pairs
            .contains(&(issuer.clone(), subject.clone()));
        (owner_ok, not_deleted)
    }
}

struct ActiveProjection {
    name: String,
    columns_tag: [u8; 32],
    col_index: BTreeMap<String, usize>,
    row_hmac: hmac::Context,
    rows: u64,
}

pub(super) struct DomainAccumulator {
    expected_workspace_key: String,
    compare_key: hmac::Key,
    finished: BTreeMap<String, ProjectionFingerprint>,
    active: Option<ActiveProjection>,
    devices: DevicesCounts,
    nexagent_sessions: NexAgentSessionsCounts,
    tools_approvals_tasks: ToolsApprovalsTasksCounts,
    messages_deletion_lists: MessagesDeletionListsCounts,
    identity_ownership: IdentityOwnershipCounts,
    identity_scratch: IdentityScratch,
    blocks_decrypted: usize,
    rows_verified: u64,
}

impl DomainAccumulator {
    pub(super) fn new(expected_workspace_key: &str, key: &[u8; 32]) -> Self {
        let master = hmac::Key::new(hmac::HMAC_SHA256, key);
        let derived = Zeroizing::new(hmac::sign(&master, COMPARE_KEY_DOMAIN).as_ref().to_vec());
        Self {
            expected_workspace_key: expected_workspace_key.to_owned(),
            compare_key: hmac::Key::new(hmac::HMAC_SHA256, &derived),
            finished: BTreeMap::new(),
            active: None,
            devices: DevicesCounts::default(),
            nexagent_sessions: NexAgentSessionsCounts::default(),
            tools_approvals_tasks: ToolsApprovalsTasksCounts::default(),
            messages_deletion_lists: MessagesDeletionListsCounts::default(),
            identity_ownership: IdentityOwnershipCounts::default(),
            identity_scratch: IdentityScratch::default(),
            blocks_decrypted: 0,
            rows_verified: 0,
        }
    }

    pub(super) fn record_decrypted_block(&mut self, rows: u64) -> wire::Result<()> {
        self.blocks_decrypted = self
            .blocks_decrypted
            .checked_add(1)
            .ok_or(Failure::Capacity)?;
        self.rows_verified = self
            .rows_verified
            .checked_add(rows)
            .ok_or(Failure::Capacity)?;
        Ok(())
    }

    pub(super) fn begin_or_continue_projection(
        &mut self,
        projection: &str,
        columns: &[ColumnMeta],
    ) -> wire::Result<()> {
        let cols_tag = hash_columns(&self.compare_key, projection, columns);
        if let Some(active) = &self.active {
            if active.name == projection {
                if constant_time::verify_slices_are_equal(&active.columns_tag, &cols_tag).is_err() {
                    return Err(Failure::Integrity);
                }
                return Ok(());
            }
            self.finish_active_projection()?;
        }
        if self.finished.contains_key(projection) {
            return Err(Failure::Integrity);
        }
        let mut col_index = BTreeMap::new();
        for (i, c) in columns.iter().enumerate() {
            if col_index.insert(c.name.clone(), i).is_some() {
                return Err(Failure::Integrity);
            }
        }
        let mut row_hmac = hmac::Context::with_key(&self.compare_key);
        row_hmac.update(ROW_DIGEST_DOMAIN);
        row_hmac.update(&(projection.len() as u64).to_be_bytes());
        row_hmac.update(projection.as_bytes());
        self.active = Some(ActiveProjection {
            name: projection.to_owned(),
            columns_tag: cols_tag,
            col_index,
            row_hmac,
            rows: 0,
        });
        Ok(())
    }

    pub(super) fn push_row(&mut self, row: &[TypedValue]) -> wire::Result<()> {
        let active = self.active.as_mut().ok_or(Failure::Integrity)?;
        if row.len() != active.col_index.len() {
            return Err(Failure::Integrity);
        }
        hash_typed_row(&mut active.row_hmac, row)?;
        active.rows = active.rows.checked_add(1).ok_or(Failure::Capacity)?;

        let name = active.name.as_str();
        let idx = &active.col_index;
        accumulate_domain_counts(
            name,
            idx,
            row,
            &mut self.devices,
            &mut self.nexagent_sessions,
            &mut self.tools_approvals_tasks,
            &mut self.messages_deletion_lists,
            &mut self.identity_ownership,
            &mut self.identity_scratch,
        )?;
        Ok(())
    }

    pub(super) fn finish_active_projection(&mut self) -> wire::Result<()> {
        let Some(mut active) = self.active.take() else {
            return Ok(());
        };
        active.row_hmac.update(&active.rows.to_be_bytes());
        let tag = active.row_hmac.sign();
        let mut content_tag = [0u8; 32];
        content_tag.copy_from_slice(tag.as_ref());
        let prev = self.finished.insert(
            active.name,
            ProjectionFingerprint {
                rows: active.rows,
                columns_tag: active.columns_tag,
                content_tag,
            },
        );
        if prev.is_some() {
            return Err(Failure::Integrity);
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> wire::Result<DomainSnapshot> {
        self.finish_active_projection()?;
        let (owner_ok, not_deleted) = self.identity_scratch.evaluate(&self.expected_workspace_key);
        self.identity_ownership.owner_binding_verified = owner_ok;
        self.identity_ownership.deleted_subject_absent = not_deleted;
        // Zeroize temporary identity scratch strings on drop.
        drop(self.identity_scratch);
        Ok(DomainSnapshot {
            projections: self.finished,
            devices: self.devices,
            nexagent_sessions: self.nexagent_sessions,
            tools_approvals_tasks: self.tools_approvals_tasks,
            messages_deletion_lists: self.messages_deletion_lists,
            identity_ownership: self.identity_ownership,
            blocks_decrypted: self.blocks_decrypted,
            rows_verified: self.rows_verified,
        })
    }
}

fn hash_columns(key: &hmac::Key, projection: &str, columns: &[ColumnMeta]) -> [u8; 32] {
    let mut ctx = hmac::Context::with_key(key);
    ctx.update(COLUMN_DIGEST_DOMAIN);
    ctx.update(&(projection.len() as u64).to_be_bytes());
    ctx.update(projection.as_bytes());
    ctx.update(&(columns.len() as u64).to_be_bytes());
    for c in columns {
        ctx.update(&(c.name.len() as u64).to_be_bytes());
        ctx.update(c.name.as_bytes());
        ctx.update(&(c.kind.len() as u64).to_be_bytes());
        ctx.update(c.kind.as_bytes());
        ctx.update(&[u8::from(c.encrypted)]);
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(ctx.sign().as_ref());
    out
}

fn hash_typed_row(ctx: &mut hmac::Context, row: &[TypedValue]) -> wire::Result<()> {
    ctx.update(&(row.len() as u64).to_be_bytes());
    for value in row {
        match value {
            TypedValue::Null => {
                ctx.update(&[0u8]);
                ctx.update(&0u64.to_be_bytes());
            }
            TypedValue::Integer(n) => {
                ctx.update(&[1u8]);
                ctx.update(&8u64.to_be_bytes());
                ctx.update(&n.to_be_bytes());
            }
            TypedValue::RealBits(bits) => {
                if !f64::from_bits(*bits).is_finite() {
                    return Err(Failure::Integrity);
                }
                ctx.update(&[2u8]);
                ctx.update(&8u64.to_be_bytes());
                ctx.update(&bits.to_be_bytes());
            }
            TypedValue::Text(s) => {
                ctx.update(&[3u8]);
                ctx.update(&(s.len() as u64).to_be_bytes());
                ctx.update(s.as_bytes());
            }
            TypedValue::BlobBase64(b64) => {
                let raw = STANDARD.decode(b64).map_err(|_| Failure::Integrity)?;
                ctx.update(&[4u8]);
                ctx.update(&(raw.len() as u64).to_be_bytes());
                ctx.update(&raw);
            }
        }
    }
    Ok(())
}

fn cell<'a>(
    idx: &BTreeMap<String, usize>,
    row: &'a [TypedValue],
    name: &str,
) -> wire::Result<&'a TypedValue> {
    let &pos = idx.get(name).ok_or(Failure::Schema)?;
    row.get(pos).ok_or(Failure::Integrity)
}

fn as_text<'a>(
    idx: &BTreeMap<String, usize>,
    row: &'a [TypedValue],
    name: &str,
) -> wire::Result<Option<&'a str>> {
    match cell(idx, row, name)? {
        TypedValue::Text(s) => Ok(Some(s.as_str())),
        TypedValue::Null => Ok(None),
        _ => Err(Failure::Integrity),
    }
}

fn as_int(
    idx: &BTreeMap<String, usize>,
    row: &[TypedValue],
    name: &str,
) -> wire::Result<Option<i64>> {
    match cell(idx, row, name)? {
        TypedValue::Integer(n) => Ok(Some(*n)),
        TypedValue::Null => Ok(None),
        _ => Err(Failure::Integrity),
    }
}

fn is_non_null(
    idx: &BTreeMap<String, usize>,
    row: &[TypedValue],
    name: &str,
) -> wire::Result<bool> {
    Ok(!matches!(cell(idx, row, name)?, TypedValue::Null))
}

#[allow(clippy::too_many_arguments)]
fn accumulate_domain_counts(
    projection: &str,
    idx: &BTreeMap<String, usize>,
    row: &[TypedValue],
    devices: &mut DevicesCounts,
    nexagent: &mut NexAgentSessionsCounts,
    tools: &mut ToolsApprovalsTasksCounts,
    messages: &mut MessagesDeletionListsCounts,
    identity: &mut IdentityOwnershipCounts,
    scratch: &mut IdentityScratch,
) -> wire::Result<()> {
    match projection {
        // Area 1: Devices
        "app.devices" => {
            devices.devices_total += 1;
            let status = as_text(idx, row, "status")?.unwrap_or_default();
            let revoked = is_non_null(idx, row, "revoked_at")? || status == "revoked";
            if revoked {
                devices.devices_revoked += 1;
            } else if status == "active" {
                devices.devices_active += 1;
            }
        }
        "app.device_credentials" => {
            devices.credentials_total += 1;
            if as_text(idx, row, "status")? == Some("active") {
                devices.credentials_active += 1;
            }
        }
        "app.device_enrollments" => {
            devices.enrollments_total += 1;
            if as_text(idx, row, "status")? == Some("pending") {
                devices.enrollments_pending += 1;
            }
        }
        "app.device_grants" => {
            devices.grants_total += 1;
            if as_text(idx, row, "status")? == Some("active") {
                devices.grants_active += 1;
            }
        }
        "app.device_local_grants" => {
            devices.local_grants_total += 1;
            if as_text(idx, row, "status")? == Some("active") {
                devices.local_grants_active += 1;
            }
        }
        "app.device_resource_leases" => {
            devices.resource_leases_total += 1;
        }

        // Area 2: NexAgent sessions & recoverable entries + Pi evidence
        "app.cli_agent_sessions" => {
            nexagent.cli_sessions_total += 1;
            if as_int(idx, row, "hidden")?.unwrap_or(0) != 0 {
                nexagent.cli_sessions_hidden += 1;
            } else {
                nexagent.cli_sessions_visible += 1;
            }
            if matches!(
                as_text(idx, row, "state")?,
                Some("running" | "waiting" | "starting" | "busy")
            ) {
                nexagent.cli_sessions_active_or_waiting += 1;
            }
        }
        "app.cli_agent_workbench" => {
            nexagent.workbench_total += 1;
            let deleted = is_non_null(idx, row, "deleted_at")?;
            let archived = as_int(idx, row, "archived")?.unwrap_or(0) != 0;
            if deleted {
                nexagent.workbench_deleted += 1;
            } else if archived {
                nexagent.workbench_archived += 1;
            } else {
                nexagent.workbench_active += 1;
            }
            if is_non_null(idx, row, "pending_handoff_json")? {
                nexagent.workbench_pending_handoff += 1;
            }
        }
        "app.cli_agent_turns" => {
            nexagent.cli_turns_total += 1;
        }
        "app.cli_agent_items" => {
            nexagent.cli_items_total += 1;
        }
        "app.cli_agent_spans" => {
            nexagent.cli_spans_total += 1;
            if !is_non_null(idx, row, "ended_at")? {
                nexagent.cli_spans_open += 1;
            }
        }
        "app.cli_agent_requests" => {
            nexagent.cli_requests_total += 1;
            if as_text(idx, row, "status")? == Some("pending") {
                nexagent.cli_requests_pending += 1;
            }
        }
        "app.runtime_sessions" => {
            nexagent.runtime_sessions_total += 1;
            if as_text(idx, row, "status")? == Some("active") {
                nexagent.runtime_sessions_active += 1;
            }
        }
        "forward.pi_projections" => {
            nexagent.pi_projections_total += 1;
        }
        "forward.pi_projection_entries" => {
            nexagent.pi_projection_entries_total += 1;
        }
        "forward.pi_context_checkpoints" => {
            nexagent.pi_context_checkpoints_total += 1;
        }
        "forward.pi_conversation_handovers" => {
            nexagent.pi_conversation_handovers_total += 1;
        }

        // Area 3: Tools, approvals, tasks, and receipts
        "app.tool_calls" => {
            tools.tool_calls_total += 1;
            if matches!(
                as_text(idx, row, "status")?,
                Some(
                    "pending"
                        | "awaiting_approval"
                        | "approved"
                        | "running"
                        | "dispatched"
                        | "unknown"
                )
            ) {
                tools.tool_calls_non_terminal += 1;
            }
            if is_non_null(idx, row, "result_hash")? {
                tools.tool_calls_with_result_hash += 1;
            }
        }
        "app.approvals" => {
            tools.approvals_total += 1;
            if as_text(idx, row, "status")? == Some("pending") {
                tools.approvals_pending += 1;
            }
            if is_non_null(idx, row, "decided_at")? {
                tools.approvals_decided += 1;
            }
            if is_non_null(idx, row, "consumed_at")? {
                tools.approvals_consumed += 1;
            }
        }
        "forward.approval_proofs" => {
            tools.approval_proofs_total += 1;
        }
        "app.agent_approval_settings" => {
            tools.approval_settings_total += 1;
        }
        "app.agent_approval_rules" => {
            tools.approval_rules_total += 1;
        }
        "app.tasks" => {
            tools.tasks_total += 1;
            if matches!(
                as_text(idx, row, "status")?,
                Some(
                    "queued"
                        | "pending"
                        | "running"
                        | "waiting"
                        | "waiting_approval"
                        | "blocked"
                        | "unknown"
                )
            ) {
                tools.tasks_non_terminal += 1;
            }
        }
        "app.task_runs" => {
            tools.task_runs_total += 1;
            if !is_non_null(idx, row, "ended_at")? {
                tools.task_runs_open += 1;
            }
        }
        "app.device_calls" => {
            tools.device_calls_total += 1;
            if as_int(idx, row, "legacy_unknown")? == Some(1) {
                tools.device_calls_legacy_unknown += 1;
            }
            if is_non_null(idx, row, "received_at")? {
                tools.device_calls_with_receipt += 1;
            }
        }
        "app.command_receipts" => {
            tools.command_receipts_total += 1;
        }
        "app.call_reconciliations" => {
            tools.call_reconciliations_total += 1;
        }
        "app.runtime_deliveries" => {
            tools.runtime_deliveries_total += 1;
        }
        "app.cli_agent_ops" => {
            tools.cli_ops_total += 1;
            if !is_non_null(idx, row, "finished_at")? {
                tools.cli_ops_unfinished += 1;
            }
        }

        // Area 4: Message deletion & key lists
        "app.message" => {
            messages.messages_total += 1;
            if is_non_null(idx, row, "deleted_ms")? {
                messages.messages_deleted += 1;
            } else {
                messages.messages_active += 1;
            }
        }
        "app.message_deletion_jobs" => {
            messages.deletion_jobs_total += 1;
            if is_non_null(idx, row, "completed_at")? {
                messages.deletion_jobs_completed += 1;
            } else {
                messages.deletion_jobs_pending += 1;
            }
        }
        "app.memory_forget_rules" => {
            messages.forget_rules_total += 1;
            if as_text(idx, row, "status")? == Some("completed")
                && is_non_null(idx, row, "completed_at")?
            {
                messages.forget_rules_completed += 1;
            }
        }
        "app.memory_forgotten_tasks" => {
            messages.forgotten_tasks_total += 1;
        }
        "forward.privacy_forget_journal" => {
            messages.forget_journal_entries_total += 1;
        }
        "app.bots" => {
            messages.bots_total += 1;
            if as_text(idx, row, "status")? == Some("active") {
                messages.bots_active += 1;
            }
        }
        "app.conversations" => {
            messages.conversations_total += 1;
            if as_text(idx, row, "status")? == Some("active") {
                messages.conversations_active += 1;
            }
        }
        "app.agent_topics" => {
            messages.agent_topics_total += 1;
        }
        "app.todos" => {
            messages.todos_total += 1;
            if is_non_null(idx, row, "deleted_at")? {
                messages.todos_deleted += 1;
            } else {
                messages.todos_active += 1;
            }
        }
        "app.conversation_inputs" => {
            messages.conversation_inputs_total += 1;
            if as_text(idx, row, "status")? == Some("discarded")
                && as_text(idx, row, "discarded_reason")? == Some("privacy")
            {
                messages.conversation_inputs_privacy_discarded += 1;
            }
        }
        "app.conversation_note_items" => {
            messages.conversation_notes_total += 1;
            if is_non_null(idx, row, "deleted_at")? {
                messages.conversation_notes_deleted += 1;
            }
        }
        "app.memory_documents" => {
            messages.memory_documents_total += 1;
            if as_text(idx, row, "status")? == Some("deleted") {
                messages.memory_documents_deleted += 1;
            }
        }

        // Area 5: Personal identity ownership
        "control.users" => {
            identity.control_users_total += 1;
            if as_text(idx, row, "status")? == Some("active") {
                identity.control_users_active += 1;
            }
        }
        "app.users" => {
            identity.app_users_total += 1;
            if as_text(idx, row, "status")? == Some("active") {
                identity.app_users_active += 1;
            }
        }
        "control.workspaces" => {
            identity.workspaces_total += 1;
        }
        "control.memberships" => {
            identity.control_memberships_total += 1;
        }
        "app.memberships" => {
            identity.app_memberships_total += 1;
        }
        "control.identity_provider" => {
            identity.provider_rows_total += 1;
            let connected = as_int(idx, row, "connected")? == Some(1);
            if connected {
                identity.provider_connected_total += 1;
            }
            if as_int(idx, row, "id")? == Some(1)
                && connected
                && let (Some(base_url), Some(ext_id)) = (
                    as_text(idx, row, "base_url")?,
                    as_text(idx, row, "external_identity_id")?,
                )
            {
                scratch.provider_count_matched += 1;
                scratch.provider_connected_ext = Some((base_url.to_owned(), ext_id.to_owned()));
            }
        }
        "control.external_identities" => {
            identity.external_identities_total += 1;
            if as_text(idx, row, "status")? == Some("active")
                && !is_non_null(idx, row, "revoked_at")?
            {
                identity.external_identities_active += 1;
                if let (Some(id), Some(issuer), Some(subject)) = (
                    as_text(idx, row, "id")?,
                    as_text(idx, row, "issuer")?,
                    as_text(idx, row, "subject")?,
                ) {
                    scratch.active_identities.push((
                        id.to_owned(),
                        issuer.to_owned(),
                        subject.to_owned(),
                    ));
                }
            }
        }
        "control.deleted_subjects" => {
            identity.deleted_subjects_total += 1;
            if let (Some(issuer), Some(subject)) =
                (as_text(idx, row, "issuer")?, as_text(idx, row, "subject")?)
            {
                scratch
                    .deleted_pairs
                    .insert((issuer.to_owned(), subject.to_owned()));
            }
        }
        "control.user_sessions" => {
            identity.control_user_sessions_total += 1;
            if is_non_null(idx, row, "revoked_at")? {
                identity.control_user_sessions_revoked += 1;
            }
        }
        "app.user_sessions" => {
            identity.app_user_sessions_total += 1;
        }
        "control.client_sessions" => {
            identity.client_sessions_total += 1;
        }
        "app.client_sessions" => {}
        "control.identity_revocations" => {
            identity.identity_revocations_total += 1;
        }
        "control.user_preferences" => {
            identity.control_preferences_total += 1;
        }
        "app.user_preferences" => {
            identity.app_preferences_total += 1;
        }
        "forward.sequences" => {
            identity.sequences_tracked += 1;
        }
        "forward.stock_delegations" => {
            identity.stock_delegations_total += 1;
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn build_report(
    checkpoint: &Checkpoint,
    source: DomainSnapshot,
    shadow: DomainSnapshot,
) -> CompareReport {
    let mut diffs = Vec::new();

    for &(projection, area) in CORE_PROJECTIONS {
        let Some(src) = source.projections.get(projection) else {
            diffs.push(DiffEntry {
                area,
                projection,
                code: DiffCode::ShadowColumnSchemaMismatch,
                source_count: 0,
                shadow_count: shadow.projections.get(projection).map_or(0, |p| p.rows),
            });
            continue;
        };
        let Some(shd) = shadow.projections.get(projection) else {
            diffs.push(DiffEntry {
                area,
                projection,
                code: DiffCode::MissingShadowProjection,
                source_count: src.rows,
                shadow_count: 0,
            });
            continue;
        };
        if constant_time::verify_slices_are_equal(&src.columns_tag, &shd.columns_tag).is_err() {
            diffs.push(DiffEntry {
                area,
                projection,
                code: DiffCode::ShadowColumnSchemaMismatch,
                source_count: src.rows,
                shadow_count: shd.rows,
            });
            continue;
        }
        if src.rows != shd.rows {
            diffs.push(DiffEntry {
                area,
                projection,
                code: DiffCode::ShadowRowCountMismatch,
                source_count: src.rows,
                shadow_count: shd.rows,
            });
        } else if constant_time::verify_slices_are_equal(&src.content_tag, &shd.content_tag)
            .is_err()
        {
            diffs.push(DiffEntry {
                area,
                projection,
                code: DiffCode::ShadowContentDigestMismatch,
                source_count: src.rows,
                shadow_count: shd.rows,
            });
        }
    }

    // Cross-projection semantic invariant checks.
    if source.tools_approvals_tasks.approvals_pending
        != source.tools_approvals_tasks.approval_proofs_total
        || shadow.tools_approvals_tasks.approvals_pending
            != shadow.tools_approvals_tasks.approval_proofs_total
    {
        diffs.push(DiffEntry {
            area: DomainArea::ToolsApprovalsTasks,
            projection: "forward.approval_proofs",
            code: DiffCode::ApprovalProofCountMismatch,
            source_count: source.tools_approvals_tasks.approvals_pending,
            shadow_count: shadow.tools_approvals_tasks.approval_proofs_total,
        });
    }

    if source.messages_deletion_lists.forget_rules_total
        != source.messages_deletion_lists.forget_journal_entries_total
        || shadow.messages_deletion_lists.forget_rules_total
            != shadow.messages_deletion_lists.forget_journal_entries_total
    {
        diffs.push(DiffEntry {
            area: DomainArea::MessagesDeletionLists,
            projection: "forward.privacy_forget_journal",
            code: DiffCode::ForgetJournalCountMismatch,
            source_count: source.messages_deletion_lists.forget_rules_total,
            shadow_count: shadow.messages_deletion_lists.forget_journal_entries_total,
        });
    }

    if source.messages_deletion_lists.deletion_jobs_pending > 0
        || shadow.messages_deletion_lists.deletion_jobs_pending > 0
    {
        diffs.push(DiffEntry {
            area: DomainArea::MessagesDeletionLists,
            projection: "app.message_deletion_jobs",
            code: DiffCode::PendingDeletionJobPresent,
            source_count: source.messages_deletion_lists.deletion_jobs_pending,
            shadow_count: shadow.messages_deletion_lists.deletion_jobs_pending,
        });
    }

    if source.messages_deletion_lists.forget_rules_completed
        != source.messages_deletion_lists.forget_rules_total
        || shadow.messages_deletion_lists.forget_rules_completed
            != shadow.messages_deletion_lists.forget_rules_total
    {
        diffs.push(DiffEntry {
            area: DomainArea::MessagesDeletionLists,
            projection: "app.memory_forget_rules",
            code: DiffCode::UnfinishedForgetRulePresent,
            source_count: source
                .messages_deletion_lists
                .forget_rules_total
                .saturating_sub(source.messages_deletion_lists.forget_rules_completed),
            shadow_count: shadow
                .messages_deletion_lists
                .forget_rules_total
                .saturating_sub(shadow.messages_deletion_lists.forget_rules_completed),
        });
    }

    if !source.identity_ownership.owner_binding_verified
        || !shadow.identity_ownership.owner_binding_verified
    {
        diffs.push(DiffEntry {
            area: DomainArea::IdentityOwnership,
            projection: "control.external_identities",
            code: DiffCode::IdentityOwnershipMismatch,
            source_count: u64::from(source.identity_ownership.owner_binding_verified),
            shadow_count: u64::from(shadow.identity_ownership.owner_binding_verified),
        });
    }

    if !source.identity_ownership.deleted_subject_absent
        || !shadow.identity_ownership.deleted_subject_absent
    {
        diffs.push(DiffEntry {
            area: DomainArea::IdentityOwnership,
            projection: "control.deleted_subjects",
            code: DiffCode::DeletedSubjectPresent,
            source_count: u64::from(!source.identity_ownership.deleted_subject_absent),
            shadow_count: u64::from(!shadow.identity_ownership.deleted_subject_absent),
        });
    }

    let area_ok = |area: DomainArea| !diffs.iter().any(|d| d.area == area);

    let devices = DevicesComparison {
        matched: area_ok(DomainArea::Devices) && source.devices == shadow.devices,
        source: source.devices,
        shadow: shadow.devices,
    };
    let nexagent_sessions = NexAgentSessionsComparison {
        matched: area_ok(DomainArea::NexAgentSessions)
            && source.nexagent_sessions == shadow.nexagent_sessions,
        source: source.nexagent_sessions,
        shadow: shadow.nexagent_sessions,
    };
    let tools_approvals_tasks = ToolsApprovalsTasksComparison {
        matched: area_ok(DomainArea::ToolsApprovalsTasks)
            && source.tools_approvals_tasks == shadow.tools_approvals_tasks,
        source: source.tools_approvals_tasks,
        shadow: shadow.tools_approvals_tasks,
    };
    let messages_deletion_lists = MessagesDeletionListsComparison {
        matched: area_ok(DomainArea::MessagesDeletionLists)
            && source.messages_deletion_lists == shadow.messages_deletion_lists,
        source: source.messages_deletion_lists,
        shadow: shadow.messages_deletion_lists,
    };
    let identity_ownership = IdentityOwnershipComparison {
        matched: area_ok(DomainArea::IdentityOwnership)
            && source.identity_ownership == shadow.identity_ownership,
        source: source.identity_ownership,
        shadow: shadow.identity_ownership,
    };

    let matched = diffs.is_empty()
        && devices.matched
        && nexagent_sessions.matched
        && tools_approvals_tasks.matched
        && messages_deletion_lists.matched
        && identity_ownership.matched;

    CompareReport {
        matched,
        read_only_static_only: true,
        live_execution_performed: false,
        device_live_online_verified: false,
        device_only_native_sessions_excluded: true,
        app_activation_permitted: false,
        core_schema_version: checkpoint.core.schema_version,
        runtime_schema_version: checkpoint.runtime.schema_version,
        core_seq: checkpoint.core.seq,
        runtime_seq: checkpoint.runtime.seq,
        shadow_blocks_decrypted: shadow.blocks_decrypted,
        shadow_rows_verified: shadow.rows_verified,
        devices,
        nexagent_sessions,
        tools_approvals_tasks,
        messages_deletion_lists,
        identity_ownership,
        diffs,
    }
}

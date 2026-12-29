//! Protected evidence projections and mandatory privacy/authority guards.
//!
//! Preserves same-watermark verifiable encrypted evidence for non-ordinary
//! rebuild tables (Pi sessions), sequence high-water marks, forget journals,
//! pending approval proofs, and stock delegation bindings without executing
//! any actions or leaking sensitive material.
use super::super::{
    progress,
    wire::{self, Failure},
};
use super::{
    crypto::{BatchSink, ColumnMeta, TypedValue},
    map_import_error,
};
use crate::import::{Mapping, Secrets, forward as bridge};
use core_domain::site::config::ISSUER;
use ring::digest::{SHA256, digest};
use rusqlite::{Connection, params};
use std::{collections::BTreeMap, path::Path};
use zeroize::Zeroizing;

pub(super) const PROJECTION_APPROVAL_PROOFS: &str = "forward.approval_proofs";
pub(super) const PROJECTION_FORGET_JOURNAL: &str = "forward.privacy_forget_journal";
pub(super) const PROJECTION_PI_CONTEXT_CHECKPOINTS: &str = "forward.pi_context_checkpoints";
pub(super) const PROJECTION_PI_CONVERSATION_HANDOVERS: &str = "forward.pi_conversation_handovers";
pub(super) const PROJECTION_PI_PROJECTION_ENTRIES: &str = "forward.pi_projection_entries";
pub(super) const PROJECTION_PI_PROJECTIONS: &str = "forward.pi_projections";
pub(super) const PROJECTION_SEQUENCES: &str = "forward.sequences";
pub(super) const PROJECTION_STOCK_DELEGATIONS: &str = "forward.stock_delegations";

const EVIDENCE_PAGE_LIMIT: i64 = 256;

pub(super) struct VerifiedApprovalProof {
    approval_id: String,
    tool_call_id: String,
    arguments_json: String,
    canonical_envelope: String,
    argument_hash: String,
    authorization_snapshot_json: Option<String>,
    workspace_id: String,
    owner_user_id: String,
    approval_version: i64,
    tool_version: i64,
    bot_policy_version: i64,
    device_grant_id: Option<String>,
    grant_version: Option<i64>,
    local_policy_version: Option<i64>,
}

pub(super) struct VerifiedStockDelegation {
    session_id: String,
    instance_id: String,
    grant_id: String,
    session_version: i64,
    session_created: i64,
    session_expires: i64,
    token_pin: Vec<u8>,
    issuer: String,
    subject: String,
    external_id: String,
    provider_version: i64,
    connector_id: String,
    connector_version: i64,
    binding_expires: i64,
    owner_versions: (i64, i64, i64),
    active_chain: bool,
}

pub(super) struct WorkspaceGuards {
    pub forget_entries: Vec<(String, String, String, String)>,
    pub approvals: Vec<VerifiedApprovalProof>,
    pub stock_delegations: Vec<VerifiedStockDelegation>,
}

pub(super) fn verify_workspace_guards(
    core_db: &Connection,
    dir: &Path,
    expected_workspace_key: &str,
    secrets: &Secrets,
) -> wire::Result<WorkspaceGuards> {
    verify_workspace_identity(core_db, expected_workspace_key)?;
    let forget_entries =
        bridge::verified_forget_entries(core_db, dir, secrets).map_err(|_| Failure::Privacy)?;
    let approvals = scan_and_verify_approval_proofs(core_db)?;
    let stock_delegations =
        scan_and_verify_stock_delegations(core_db, expected_workspace_key, secrets)?;
    Ok(WorkspaceGuards {
        forget_entries,
        approvals,
        stock_delegations,
    })
}

fn verify_workspace_identity(
    core_db: &Connection,
    expected_workspace_key: &str,
) -> wire::Result<()> {
    let subject: String = core_db
        .query_row(
            "SELECT e.subject FROM main.identity_provider p
             JOIN main.external_identities e ON e.id = p.external_identity_id
             WHERE p.id = 1 AND p.connected = 1 AND p.base_url = ?1
               AND e.issuer = ?1 AND e.status = 'active' AND e.revoked_at IS NULL
               AND (SELECT count(*) FROM main.external_identities
                    WHERE status = 'active' AND revoked_at IS NULL) = 1",
            [ISSUER],
            |row| row.get(0),
        )
        .map_err(|_| Failure::Permission)?;

    if progress::derive_workspace_key(ISSUER, &subject).as_deref() != Ok(expected_workspace_key) {
        return Err(Failure::Binding);
    }

    let deleted: bool = core_db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM main.deleted_subjects WHERE issuer = ?1 AND subject = ?2)",
            [ISSUER, &subject],
            |row| row.get(0),
        )
        .map_err(|_| Failure::Privacy)?;
    if deleted {
        return Err(Failure::Privacy);
    }
    Ok(())
}

fn scan_and_verify_approval_proofs(
    core_db: &Connection,
) -> wire::Result<Vec<VerifiedApprovalProof>> {
    let mut stmt = core_db
        .prepare(
            "SELECT a.id, a.tool_call_id, t.arguments_json, t.canonical_envelope,
                    t.argument_hash, t.authorization_snapshot_json,
                    a.workspace_id, a.owner_user_id, a.version, t.version,
                    a.bot_policy_version, a.device_grant_id, a.grant_version,
                    a.local_policy_version, t.digest_version
             FROM main.approvals a
             LEFT JOIN main.tool_calls t
               ON (t.id, t.workspace_id, t.owner_user_id, t.argument_hash) =
                  (a.tool_call_id, a.workspace_id, a.owner_user_id, a.argument_hash)
             WHERE a.status = 'pending' AND (?1 IS NULL OR a.id COLLATE BINARY > ?1)
             ORDER BY a.id COLLATE BINARY
             LIMIT ?2",
        )
        .map_err(|_| Failure::Source)?;

    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut rows = stmt
            .query(params![cursor.as_deref(), EVIDENCE_PAGE_LIMIT])
            .map_err(|_| Failure::Source)?;
        let mut page_count = 0usize;
        while let Some(r) = rows.next().map_err(|_| Failure::Source)? {
            page_count += 1;
            let approval_id: String = r.get(0).map_err(|_| Failure::Integrity)?;
            let tool_call_id: String = r.get(1).map_err(|_| Failure::Integrity)?;
            let arguments_json: String = r.get(2).map_err(|_| Failure::Integrity)?;
            let canonical_envelope: String = r.get(3).map_err(|_| Failure::Integrity)?;
            let argument_hash: String = r.get(4).map_err(|_| Failure::Integrity)?;
            let authorization_snapshot_json: Option<String> =
                r.get(5).map_err(|_| Failure::Integrity)?;
            let workspace_id: String = r.get(6).map_err(|_| Failure::Integrity)?;
            let owner_user_id: String = r.get(7).map_err(|_| Failure::Integrity)?;
            let approval_version: i64 = r.get(8).map_err(|_| Failure::Integrity)?;
            let tool_version: i64 = r.get(9).map_err(|_| Failure::Integrity)?;
            let bot_policy_version: i64 = r.get(10).map_err(|_| Failure::Integrity)?;
            let device_grant_id: Option<String> = r.get(11).map_err(|_| Failure::Integrity)?;
            let grant_version: Option<i64> = r.get(12).map_err(|_| Failure::Integrity)?;
            let local_policy_version: Option<i64> = r.get(13).map_err(|_| Failure::Integrity)?;
            let digest_version: i64 = r.get(14).map_err(|_| Failure::Integrity)?;

            let grant_ok = match (&device_grant_id, grant_version, local_policy_version) {
                (None, None, None) => true,
                (Some(id), Some(gv), Some(lpv)) => !id.trim().is_empty() && gv > 0 && lpv > 0,
                _ => false,
            };
            if !grant_ok
                || workspace_id != "personal"
                || owner_user_id != "local-owner"
                || approval_version < 1
                || tool_version < 1
                || bot_policy_version < 1
                || digest_version != 1
                || approval_id.trim().is_empty()
                || tool_call_id.trim().is_empty()
                || !progress::valid_hex(&argument_hash, 64)
            {
                return Err(Failure::Integrity);
            }
            cursor = Some(approval_id.clone());
            out.push(VerifiedApprovalProof {
                approval_id,
                tool_call_id,
                arguments_json,
                canonical_envelope,
                argument_hash,
                authorization_snapshot_json,
                workspace_id,
                owner_user_id,
                approval_version,
                tool_version,
                bot_policy_version,
                device_grant_id,
                grant_version,
                local_policy_version,
            });
        }
        if page_count == 0 {
            break;
        }
    }
    Ok(out)
}

fn scan_and_verify_stock_delegations(
    core_db: &Connection,
    expected_workspace_key: &str,
    secrets: &Secrets,
) -> wire::Result<Vec<VerifiedStockDelegation>> {
    let mut stmt = core_db
        .prepare(
            "SELECT f.session_id, f.instance_id, f.grant_id, f.lease,
                    s.token_hash, s.version, s.created_at, s.expires_at,
                    s.protocol, s.revocation_mode, s.external_identity_id,
                    s.workspace_id, s.user_id, b.issuer, b.subject, b.connector_id,
                    b.grant_id, b.lease, b.expires_at,
                    coalesce(p.external_identity_id, ''), coalesce(p.version, 0),
                    coalesce(c.version, 0), coalesce(u.version, 0),
                    coalesce(m.version, 0), coalesce(w.version, 0),
                    coalesce(
                        s.revoked_at IS NULL AND b.grant_id = f.grant_id
                        AND u.status = 'active' AND w.status = 'active' AND m.status = 'active'
                        AND p.connected = 1 AND p.base_url = b.issuer
                        AND e.protocol = 'native-v1' AND e.issuer = b.issuer AND e.subject = b.subject
                        AND e.status = 'active' AND e.revoked_at IS NULL
                        AND c.kind = 'stock-finance' AND c.enabled = 1 AND c.version > 0
                        AND NOT EXISTS(SELECT 1 FROM main.deleted_subjects d WHERE d.issuer = b.issuer AND d.subject = b.subject)
                        AND NOT EXISTS(SELECT 1 FROM main.identity_revocations v WHERE v.session_id = s.id),
                        0
                    ),
                    s.upstream_session_ref IS NULL
             FROM main.stock_finance_sessions f
             LEFT JOIN main.user_sessions s ON s.id = f.session_id
             LEFT JOIN main.stock_finance_bindings b ON b.instance_id = f.instance_id
             LEFT JOIN main.users u ON u.id = s.user_id
             LEFT JOIN main.workspaces w ON w.id = s.workspace_id AND w.owner_user_id = u.id
             LEFT JOIN main.memberships m ON m.workspace_id = w.id AND m.user_id = u.id
             LEFT JOIN main.identity_provider p ON p.id = 1
             LEFT JOIN main.external_identities e ON e.id = p.external_identity_id AND e.user_id = u.id
             LEFT JOIN main.personal_connectors c
               ON c.id = b.connector_id AND c.owner_user_id = s.user_id AND c.workspace_id = s.workspace_id
             WHERE ?1 IS NULL OR f.session_id COLLATE BINARY > ?1
             ORDER BY f.session_id COLLATE BINARY
             LIMIT ?2",
        )
        .map_err(|_| Failure::Source)?;

    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut rows = stmt
            .query(params![cursor.as_deref(), EVIDENCE_PAGE_LIMIT])
            .map_err(|_| Failure::Source)?;
        let mut page_count = 0usize;
        while let Some(r) = rows.next().map_err(|_| Failure::Source)? {
            page_count += 1;
            let session_id: String = r.get(0).map_err(|_| Failure::Integrity)?;
            let instance_id: String = r.get(1).map_err(|_| Failure::Integrity)?;
            let grant_id: String = r.get(2).map_err(|_| Failure::Integrity)?;
            let original_lease =
                Zeroizing::new(r.get::<_, String>(3).map_err(|_| Failure::Integrity)?);
            let token_hash = Zeroizing::new(r.get::<_, String>(4).map_err(|_| Failure::Integrity)?);
            let session_version: i64 = r.get(5).map_err(|_| Failure::Integrity)?;
            let session_created: i64 = r.get(6).map_err(|_| Failure::Integrity)?;
            let session_expires: i64 = r.get(7).map_err(|_| Failure::Integrity)?;
            let protocol: String = r.get(8).map_err(|_| Failure::Integrity)?;
            let revocation_mode: String = r.get(9).map_err(|_| Failure::Integrity)?;
            let session_ext_id: Option<String> = r.get(10).map_err(|_| Failure::Integrity)?;
            let workspace_id: String = r.get(11).map_err(|_| Failure::Integrity)?;
            let user_id: String = r.get(12).map_err(|_| Failure::Integrity)?;
            let issuer: String = r.get(13).map_err(|_| Failure::Integrity)?;
            let subject: String = r.get(14).map_err(|_| Failure::Integrity)?;
            let connector_id: String = r.get(15).map_err(|_| Failure::Integrity)?;
            let binding_grant_id: String = r.get(16).map_err(|_| Failure::Integrity)?;
            let current_lease =
                Zeroizing::new(r.get::<_, String>(17).map_err(|_| Failure::Integrity)?);
            let binding_expires: i64 = r.get(18).map_err(|_| Failure::Integrity)?;
            let external_id: String = r.get(19).map_err(|_| Failure::Integrity)?;
            let provider_version: i64 = r.get(20).map_err(|_| Failure::Integrity)?;
            let connector_version: i64 = r.get(21).map_err(|_| Failure::Integrity)?;
            let user_version: i64 = r.get(22).map_err(|_| Failure::Integrity)?;
            let membership_version: i64 = r.get(23).map_err(|_| Failure::Integrity)?;
            let workspace_version: i64 = r.get(24).map_err(|_| Failure::Integrity)?;
            let chain_ok: bool = r.get(25).map_err(|_| Failure::Integrity)?;
            let no_upstream_ref: bool = r.get(26).map_err(|_| Failure::Integrity)?;

            if session_id == "desktop-owner"
                || [&session_id, &instance_id, &grant_id, &issuer, &subject]
                    .iter()
                    .any(|s| s.trim().is_empty())
                || session_version < 1
                || session_created <= 0
                || session_expires <= session_created
                || protocol != "local"
                || revocation_mode != "local"
                || session_ext_id.is_some()
                || workspace_id != "personal"
                || user_id != "local-owner"
                || !no_upstream_ref
                || !progress::valid_hex(&token_hash, 64)
            {
                return Err(Failure::Integrity);
            }
            if !secrets.verify(&original_lease) || !secrets.verify(&current_lease) {
                return Err(Failure::Permission);
            }
            let same_account = issuer == ISSUER
                && progress::derive_workspace_key(&issuer, &subject).as_deref()
                    == Ok(expected_workspace_key);
            let active_chain = chain_ok
                && same_account
                && binding_grant_id == grant_id
                && !connector_id.trim().is_empty()
                && !external_id.trim().is_empty()
                && provider_version > 0;
            let token_pin = digest(&SHA256, token_hash.as_bytes()).as_ref().to_vec();
            cursor = Some(session_id.clone());
            out.push(VerifiedStockDelegation {
                session_id,
                instance_id,
                grant_id,
                session_version,
                session_created,
                session_expires,
                token_pin,
                issuer,
                subject,
                external_id,
                provider_version,
                connector_id,
                connector_version,
                binding_expires,
                owner_versions: (user_version, membership_version, workspace_version),
                active_chain,
            });
        }
        if page_count == 0 {
            break;
        }
    }
    Ok(out)
}

fn col(name: &str, kind: &str, encrypted: bool) -> ColumnMeta {
    ColumnMeta {
        name: name.to_owned(),
        kind: kind.to_owned(),
        encrypted,
    }
}

pub(super) fn emit_pi_projections(
    sink: &mut BatchSink<'_>,
    runtime_db: &Connection,
) -> wire::Result<()> {
    let mut builder = sink.begin_projection(
        PROJECTION_PI_PROJECTIONS,
        vec![col("id", "text", false), col("entries", "jsonb", false)],
    )?;
    let mut stmt = runtime_db
        .prepare(
            "SELECT id, entries FROM main.projections
             WHERE ?1 IS NULL OR id COLLATE BINARY > ?1
             ORDER BY id COLLATE BINARY
             LIMIT ?2",
        )
        .map_err(|_| Failure::Source)?;
    let mut cursor: Option<String> = None;
    loop {
        let mut rows = stmt
            .query(params![cursor.as_deref(), EVIDENCE_PAGE_LIMIT])
            .map_err(|_| Failure::Source)?;
        let mut count = 0usize;
        while let Some(r) = rows.next().map_err(|_| Failure::Source)? {
            count += 1;
            let id: String = r.get(0).map_err(|_| Failure::Integrity)?;
            let entries: String = r.get(1).map_err(|_| Failure::Integrity)?;
            if id.is_empty() {
                return Err(Failure::Integrity);
            }
            let parsed: serde_json::Value =
                serde_json::from_str(&entries).map_err(|_| Failure::Integrity)?;
            if !parsed.is_array() {
                return Err(Failure::Integrity);
            }
            cursor = Some(id.clone());
            builder.push_row(vec![TypedValue::text(id)?, TypedValue::text(entries)?])?;
        }
        if count == 0 {
            break;
        }
    }
    builder.finish()
}

pub(super) fn emit_pi_projection_entries(
    sink: &mut BatchSink<'_>,
    runtime_db: &Connection,
) -> wire::Result<()> {
    let mut builder = sink.begin_projection(
        PROJECTION_PI_PROJECTION_ENTRIES,
        vec![
            col("runtime_id", "text", false),
            col("seq", "integer", false),
            col("entry_id", "text", false),
            col("json", "jsonb", false),
        ],
    )?;
    let mut stmt = runtime_db
        .prepare(
            "SELECT runtime_id, seq, entry_id, json FROM main.projection_entries
             WHERE (runtime_id COLLATE BINARY > ?1)
                OR (runtime_id COLLATE BINARY = ?1 AND seq > ?2)
             ORDER BY runtime_id COLLATE BINARY, seq ASC
             LIMIT ?3",
        )
        .map_err(|_| Failure::Source)?;

    let mut last_runtime = String::new();
    let mut last_seq: i64 = -1;
    let mut expected_seq: BTreeMap<String, i64> = BTreeMap::new();
    loop {
        let mut rows = stmt
            .query(params![last_runtime, last_seq, EVIDENCE_PAGE_LIMIT])
            .map_err(|_| Failure::Source)?;
        let mut count = 0usize;
        while let Some(r) = rows.next().map_err(|_| Failure::Source)? {
            count += 1;
            let runtime_id: String = r.get(0).map_err(|_| Failure::Integrity)?;
            let seq: i64 = r.get(1).map_err(|_| Failure::Integrity)?;
            let entry_id: String = r.get(2).map_err(|_| Failure::Integrity)?;
            let json: String = r.get(3).map_err(|_| Failure::Integrity)?;

            if runtime_id.is_empty() || entry_id.is_empty() || seq < 0 {
                return Err(Failure::Integrity);
            }
            let expected = expected_seq.entry(runtime_id.clone()).or_insert(0);
            if seq != *expected {
                return Err(Failure::Integrity);
            }
            *expected = expected.checked_add(1).ok_or(Failure::Integrity)?;

            let parsed: serde_json::Value =
                serde_json::from_str(&json).map_err(|_| Failure::Integrity)?;
            if parsed.get("id").and_then(serde_json::Value::as_str) != Some(entry_id.as_str()) {
                return Err(Failure::Integrity);
            }

            last_runtime = runtime_id.clone();
            last_seq = seq;
            builder.push_row(vec![
                TypedValue::text(runtime_id)?,
                TypedValue::Integer(seq),
                TypedValue::text(entry_id)?,
                TypedValue::text(json)?,
            ])?;
        }
        if count == 0 {
            break;
        }
    }
    builder.finish()
}

pub(super) fn emit_pi_context_checkpoints(
    sink: &mut BatchSink<'_>,
    core_db: &Connection,
) -> wire::Result<()> {
    let mut builder = sink.begin_projection(
        PROJECTION_PI_CONTEXT_CHECKPOINTS,
        vec![
            col("id", "text", false),
            col("bot_id", "text", false),
            col("task_id", "text", false),
            col("conversation_id", "text", false),
            col("summary", "text", false),
            col("first_entry", "text", false),
            col("last_entry", "text", false),
            col("tokens_before", "integer", false),
            col("created_at", "integer", false),
        ],
    )?;
    let mut stmt = core_db
        .prepare(
            "SELECT id, bot_id, task_id, conversation_id, summary,
                    first_entry, last_entry, tokens_before, created_at
             FROM main.context_checkpoints
             WHERE ?1 IS NULL OR id COLLATE BINARY > ?1
             ORDER BY id COLLATE BINARY
             LIMIT ?2",
        )
        .map_err(|_| Failure::Source)?;
    let mut cursor: Option<String> = None;
    loop {
        let mut rows = stmt
            .query(params![cursor.as_deref(), EVIDENCE_PAGE_LIMIT])
            .map_err(|_| Failure::Source)?;
        let mut count = 0usize;
        while let Some(r) = rows.next().map_err(|_| Failure::Source)? {
            count += 1;
            let id: String = r.get(0).map_err(|_| Failure::Integrity)?;
            if id.is_empty() {
                return Err(Failure::Integrity);
            }
            let mut row = Vec::with_capacity(9);
            row.push(TypedValue::text(id.clone())?);
            for i in 1..9 {
                let raw = r.get_ref(i).map_err(|_| Failure::Integrity)?;
                row.push(TypedValue::from_value_ref(raw, false)?);
            }
            cursor = Some(id);
            builder.push_row(row)?;
        }
        if count == 0 {
            break;
        }
    }
    builder.finish()
}

pub(super) fn emit_pi_conversation_handovers(
    sink: &mut BatchSink<'_>,
    core_db: &Connection,
) -> wire::Result<()> {
    let mut builder = sink.begin_projection(
        PROJECTION_PI_CONVERSATION_HANDOVERS,
        vec![
            col("conversation_id", "text", false),
            col("bot_id", "text", false),
            col("first_entry", "text", false),
            col("last_entry", "text", false),
            col("started_at", "integer", false),
            col("ended_at", "integer", false),
            col("body", "text", false),
            col("model", "text", false),
            col("input_tokens", "integer", false),
            col("output_tokens", "integer", false),
            col("cache_read", "integer", false),
            col("cache_write", "integer", false),
            col("duration_ms", "integer", false),
            col("notes_snapshot_json", "jsonb", false),
            col("gathered_at", "integer", false),
            col("created_at", "integer", false),
        ],
    )?;
    let mut stmt = core_db
        .prepare(
            "SELECT conversation_id, bot_id, first_entry, last_entry, started_at, ended_at,
                    body, model, input_tokens, output_tokens, cache_read, cache_write,
                    duration_ms, notes_snapshot_json, gathered_at, created_at
             FROM main.conversation_handovers
             WHERE ?1 IS NULL OR conversation_id COLLATE BINARY > ?1
             ORDER BY conversation_id COLLATE BINARY
             LIMIT ?2",
        )
        .map_err(|_| Failure::Source)?;
    let mut cursor: Option<String> = None;
    loop {
        let mut rows = stmt
            .query(params![cursor.as_deref(), EVIDENCE_PAGE_LIMIT])
            .map_err(|_| Failure::Source)?;
        let mut count = 0usize;
        while let Some(r) = rows.next().map_err(|_| Failure::Source)? {
            count += 1;
            let conv_id: String = r.get(0).map_err(|_| Failure::Integrity)?;
            if conv_id.is_empty() {
                return Err(Failure::Integrity);
            }
            if let Some(notes_json) = r
                .get::<_, Option<String>>(13)
                .map_err(|_| Failure::Integrity)?
            {
                serde_json::from_str::<serde_json::Value>(&notes_json)
                    .map_err(|_| Failure::Integrity)?;
            }
            let mut row = Vec::with_capacity(16);
            row.push(TypedValue::text(conv_id.clone())?);
            for i in 1..16 {
                let raw = r.get_ref(i).map_err(|_| Failure::Integrity)?;
                row.push(TypedValue::from_value_ref(raw, false)?);
            }
            cursor = Some(conv_id);
            builder.push_row(row)?;
        }
        if count == 0 {
            break;
        }
    }
    builder.finish()
}

pub(super) fn emit_sequences(
    sink: &mut BatchSink<'_>,
    core: &bridge::OpenedSource,
    core_maps: &[Mapping],
) -> wire::Result<()> {
    let mut entries: BTreeMap<String, (&Mapping, &str)> = BTreeMap::new();
    for m in core_maps {
        if let Some(seq_col) = m.sequence_source()
            && !m.omitted()
        {
            let target = bridge::canonical_target(m).map_err(map_import_error)?;
            entries.insert(target, (m, seq_col));
        }
    }

    let mut builder = sink.begin_projection(
        PROJECTION_SEQUENCES,
        vec![
            col("projection", "text", false),
            col("source_table", "text", false),
            col("sequence_column", "text", false),
            col("source_rows", "integer", false),
            col("max_value", "integer", false),
            col("high_seq", "integer", false),
        ],
    )?;
    for (target, (m, seq_col)) in entries {
        let (rows, max_val, high_seq) = core.stats(m).map_err(map_import_error)?;
        builder.push_row(vec![
            TypedValue::text(target)?,
            TypedValue::text(m.source.to_owned())?,
            TypedValue::text(seq_col.to_owned())?,
            TypedValue::Integer(rows),
            TypedValue::Integer(max_val),
            TypedValue::Integer(high_seq),
        ])?;
    }
    builder.finish()
}

pub(super) fn emit_forget_journal(
    sink: &mut BatchSink<'_>,
    entries: &[(String, String, String, String)],
) -> wire::Result<()> {
    let mut builder = sink.begin_projection(
        PROJECTION_FORGET_JOURNAL,
        vec![
            col("id", "text", false),
            col("selector_hash", "text", false),
            col("revision", "text", false),
            col("plan_json", "jsonb", false),
        ],
    )?;
    for (id, selector_hash, revision, plan_json) in entries {
        builder.push_row(vec![
            TypedValue::text(id.clone())?,
            TypedValue::text(selector_hash.clone())?,
            TypedValue::text(revision.clone())?,
            TypedValue::text(plan_json.clone())?,
        ])?;
    }
    builder.finish()
}

pub(super) fn emit_approval_proofs(
    sink: &mut BatchSink<'_>,
    proofs: &[VerifiedApprovalProof],
) -> wire::Result<()> {
    let mut builder = sink.begin_projection(
        PROJECTION_APPROVAL_PROOFS,
        vec![
            col("approval_id", "text", false),
            col("tool_call_id", "text", false),
            col("arguments_json", "text", false),
            col("canonical_envelope", "text", false),
            col("argument_hash", "text", false),
            col("authorization_snapshot_json", "text", false),
            col("workspace_id", "text", false),
            col("owner_user_id", "text", false),
            col("approval_version", "integer", false),
            col("tool_version", "integer", false),
            col("bot_policy_version", "integer", false),
            col("device_grant_id", "text", false),
            col("grant_version", "integer", false),
            col("local_policy_version", "integer", false),
        ],
    )?;
    for p in proofs {
        builder.push_row(vec![
            TypedValue::text(p.approval_id.clone())?,
            TypedValue::text(p.tool_call_id.clone())?,
            TypedValue::text(p.arguments_json.clone())?,
            TypedValue::text(p.canonical_envelope.clone())?,
            TypedValue::text(p.argument_hash.clone())?,
            TypedValue::opt_text(p.authorization_snapshot_json.clone())?,
            TypedValue::text(p.workspace_id.clone())?,
            TypedValue::text(p.owner_user_id.clone())?,
            TypedValue::Integer(p.approval_version),
            TypedValue::Integer(p.tool_version),
            TypedValue::Integer(p.bot_policy_version),
            TypedValue::opt_text(p.device_grant_id.clone())?,
            p.grant_version
                .map_or(TypedValue::Null, TypedValue::Integer),
            p.local_policy_version
                .map_or(TypedValue::Null, TypedValue::Integer),
        ])?;
    }
    builder.finish()
}

pub(super) fn emit_stock_delegations(
    sink: &mut BatchSink<'_>,
    delegations: &[VerifiedStockDelegation],
) -> wire::Result<()> {
    let mut builder = sink.begin_projection(
        PROJECTION_STOCK_DELEGATIONS,
        vec![
            col("session_id", "text", false),
            col("instance_id", "text", false),
            col("grant_id", "text", false),
            col("session_version", "integer", false),
            col("session_created", "integer", false),
            col("session_expires", "integer", false),
            col("token_pin", "bytes", false),
            col("issuer", "text", false),
            col("subject", "text", false),
            col("external_id", "text", false),
            col("provider_version", "integer", false),
            col("connector_id", "text", false),
            col("connector_version", "integer", false),
            col("binding_expires", "integer", false),
            col("user_version", "integer", false),
            col("membership_version", "integer", false),
            col("workspace_version", "integer", false),
            col("active_chain", "boolean", false),
        ],
    )?;
    for d in delegations {
        builder.push_row(vec![
            TypedValue::text(d.session_id.clone())?,
            TypedValue::text(d.instance_id.clone())?,
            TypedValue::text(d.grant_id.clone())?,
            TypedValue::Integer(d.session_version),
            TypedValue::Integer(d.session_created),
            TypedValue::Integer(d.session_expires),
            TypedValue::blob(&d.token_pin),
            TypedValue::text(d.issuer.clone())?,
            TypedValue::text(d.subject.clone())?,
            TypedValue::text(d.external_id.clone())?,
            TypedValue::Integer(d.provider_version),
            TypedValue::text(d.connector_id.clone())?,
            TypedValue::Integer(d.connector_version),
            TypedValue::Integer(d.binding_expires),
            TypedValue::Integer(d.owner_versions.0),
            TypedValue::Integer(d.owner_versions.1),
            TypedValue::Integer(d.owner_versions.2),
            TypedValue::Integer(i64::from(d.active_chain)),
        ])?;
    }
    builder.finish()
}

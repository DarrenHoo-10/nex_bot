//! Offline frozen-snapshot reader for C2 comparison.
//!
//! Verifies the frozen offline directory through `forward::baseline::recover`,
//! then runs production `import::source::Source::open/page` filtering and
//! normalization across all core comparison projections plus Pi/evidence tables.
//! Every SQLite connection is cleanly closed before returning so no local
//! transaction stays open during PostgreSQL I/O.
use super::super::{
    Checkpoint, Source,
    baseline::{self, BASELINE_PLAN_FILENAME, BaselinePlan},
    catalog::{Catalog, CdcTablesPolicy},
    progress,
    project::{ColumnMeta, TypedValue},
    wire::{self, Binding, Failure},
};
use super::domains::{DomainAccumulator, DomainSnapshot, core_projection_area};
use crate::import::{self, Error as ImportError, Mapping, Secrets, Value, forward as bridge};
use core_domain::site::config::ISSUER;
use ring::digest::{SHA256, digest};
use rusqlite::{Connection, params};
use std::{collections::BTreeMap, path::Path};
use zeroize::Zeroizing;

const MAX_PLAN_BYTES: usize = 4 * 1024 * 1024;
const PAGE_LIMIT: i64 = 256;

pub(super) fn collect_from_frozen(
    snapshot_dir: &Path,
    binding: &Binding,
    checkpoint: &Checkpoint,
    secrets: &Secrets,
    key: &[u8; 32],
) -> wire::Result<DomainSnapshot> {
    // 1. Read and bind baseline.json, then run full F/baseline offline verification.
    let plan_pin = bridge::PinnedFile::open(&snapshot_dir.join(BASELINE_PLAN_FILENAME))
        .map_err(|_| Failure::Source)?;
    let raw_plan = plan_pin
        .read_bounded(MAX_PLAN_BYTES)
        .map_err(|_| Failure::Source)?;
    let plan: BaselinePlan = serde_json::from_slice(&raw_plan).map_err(|_| Failure::Integrity)?;
    if plan.binding != *binding {
        return Err(Failure::Binding);
    }
    if plan.checkpoint != *checkpoint {
        return Err(Failure::Conflict);
    }

    let verified = baseline::recover(
        snapshot_dir,
        binding.clone(),
        secrets,
        plan.kind,
        plan.prior.as_ref(),
        checkpoint,
        Some(&plan.plan_digest),
        |_, _, _| Ok(()),
    )?;
    verified.close()?;

    // 2. Pin core.db and runtime.db, open via production Source::open (reusing
    //    real filters, GroupPrivacy, Rebuildable parent checks, and ciphertext
    //    verification), accumulate all 5 semantic query areas, then close DBs.
    let core_path = snapshot_dir.join(Source::Core.filename());
    let runtime_path = snapshot_dir.join(Source::Runtime.filename());
    let core_pin = bridge::PinnedFile::open(&core_path).map_err(|_| Failure::Source)?;
    let runtime_pin = bridge::PinnedFile::open(&runtime_path).map_err(|_| Failure::Source)?;

    let catalog = Catalog::production().map_err(|_| Failure::Schema)?;
    let (core_maps, runtime_maps) = bridge::production_tables().map_err(map_import_error)?;

    let core = bridge::OpenedSource::open(&core_path, &core_maps).map_err(map_import_error)?;
    let runtime =
        bridge::OpenedSource::open(&runtime_path, &runtime_maps).map_err(map_import_error)?;

    catalog
        .verify_connection(core.conn(), Source::Core, CdcTablesPolicy::Forbidden)
        .map_err(|_| Failure::Schema)?;
    catalog
        .verify_connection(runtime.conn(), Source::Runtime, CdcTablesPolicy::Forbidden)
        .map_err(|_| Failure::Schema)?;

    let mut acc = DomainAccumulator::new(&binding.workspace_key, key);

    let mut selected_mappings: BTreeMap<String, &Mapping> = BTreeMap::new();
    for m in &core_maps {
        if m.omitted() {
            continue;
        }
        let target = bridge::canonical_target(m).map_err(map_import_error)?;
        if core_projection_area(&target).is_some() && selected_mappings.insert(target, m).is_some()
        {
            return Err(Failure::Schema);
        }
    }

    for (projection, m) in selected_mappings {
        collect_mapping(&mut acc, &projection, &core, m, secrets)?;
    }

    collect_pi_projections(&mut acc, runtime.conn())?;
    collect_pi_projection_entries(&mut acc, runtime.conn())?;
    collect_pi_context_checkpoints(&mut acc, core.conn())?;
    collect_pi_conversation_handovers(&mut acc, core.conn())?;
    collect_approval_proofs(&mut acc, core.conn())?;
    collect_forget_journal(&mut acc, core.conn(), snapshot_dir, secrets)?;
    collect_sequences(&mut acc, &core, &core_maps)?;
    collect_stock_delegations(&mut acc, core.conn(), &binding.workspace_key, secrets)?;

    drop(runtime);
    drop(core);
    core_pin.check().map_err(|_| Failure::Integrity)?;
    runtime_pin.check().map_err(|_| Failure::Integrity)?;
    plan_pin.check().map_err(|_| Failure::Integrity)?;

    acc.finish()
}

fn col(name: &str, kind: &str, encrypted: bool) -> ColumnMeta {
    ColumnMeta {
        name: name.to_owned(),
        kind: kind.to_owned(),
        encrypted,
    }
}

fn collect_mapping(
    acc: &mut DomainAccumulator,
    projection: &str,
    source: &bridge::OpenedSource,
    mapping: &Mapping,
    secrets: &Secrets,
) -> wire::Result<()> {
    let columns: Vec<ColumnMeta> = mapping
        .columns
        .iter()
        .map(|c| ColumnMeta {
            name: c.target.to_owned(),
            kind: bridge::kind_tag(c.kind).to_owned(),
            encrypted: bridge::kind_encrypted(c.kind),
        })
        .collect();
    acc.begin_or_continue_projection(projection, &columns)?;

    let check_user_pref_cipher = mapping.source == "user_preferences";
    let key_col = mapping.columns.iter().position(|c| c.target == "key");
    let value_col = mapping
        .columns
        .iter()
        .position(|c| c.target == "value_json");

    let mut after: Vec<Value> = Vec::new();
    loop {
        let page = source
            .page(mapping, &after, PAGE_LIMIT, secrets)
            .map_err(map_import_error)?;
        if page.scanned == 0 {
            break;
        }
        for row in page.rows {
            if check_user_pref_cipher {
                verify_user_preference_ciphertext(&row, key_col, value_col, secrets)?;
            }
            let typed = row
                .iter()
                .zip(mapping.columns.iter())
                .map(|(v, c)| TypedValue::from_sqlite(v, c.kind == import::Kind::InternalI64))
                .collect::<wire::Result<Vec<_>>>()?;
            acc.push_row(&typed)?;
        }
        if page.last.is_empty() {
            return Err(Failure::Integrity);
        }
        after = page.last;
    }
    acc.finish_active_projection()
}

fn verify_user_preference_ciphertext(
    row: &[Value],
    key_col: Option<usize>,
    value_col: Option<usize>,
    secrets: &Secrets,
) -> wire::Result<()> {
    let (Some(ki), Some(vi)) = (key_col, value_col) else {
        return Ok(());
    };
    if !matches!(row.get(ki), Some(Value::Text(k)) if k == "memory.reminders") {
        return Ok(());
    }
    let Some(Value::Text(raw)) = row.get(vi) else {
        return Err(Failure::Integrity);
    };
    let parsed: serde_json::Value = serde_json::from_str(raw).map_err(|_| Failure::Integrity)?;
    let Some(obj) = parsed.as_object() else {
        return Err(Failure::Integrity);
    };
    if let Some(enc) = obj.get("encryptedInterests").filter(|v| !v.is_null())
        && !enc
            .as_str()
            .is_some_and(|v| v.is_empty() || secrets.verify(v))
    {
        return Err(Failure::Integrity);
    }
    Ok(())
}

fn collect_pi_projections(
    acc: &mut DomainAccumulator,
    runtime_db: &Connection,
) -> wire::Result<()> {
    let columns = vec![col("id", "text", false), col("entries", "jsonb", false)];
    acc.begin_or_continue_projection("forward.pi_projections", &columns)?;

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
            .query(params![cursor.as_deref(), PAGE_LIMIT])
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
            acc.push_row(&[TypedValue::text(id)?, TypedValue::text(entries)?])?;
        }
        if count == 0 {
            break;
        }
    }
    acc.finish_active_projection()
}

fn collect_pi_projection_entries(
    acc: &mut DomainAccumulator,
    runtime_db: &Connection,
) -> wire::Result<()> {
    let columns = vec![
        col("runtime_id", "text", false),
        col("seq", "integer", false),
        col("entry_id", "text", false),
        col("json", "jsonb", false),
    ];
    acc.begin_or_continue_projection("forward.pi_projection_entries", &columns)?;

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
            .query(params![last_runtime, last_seq, PAGE_LIMIT])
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
            acc.push_row(&[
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
    acc.finish_active_projection()
}

fn collect_pi_context_checkpoints(
    acc: &mut DomainAccumulator,
    core_db: &Connection,
) -> wire::Result<()> {
    let columns = vec![
        col("id", "text", false),
        col("bot_id", "text", false),
        col("task_id", "text", false),
        col("conversation_id", "text", false),
        col("summary", "text", false),
        col("first_entry", "text", false),
        col("last_entry", "text", false),
        col("tokens_before", "integer", false),
        col("created_at", "integer", false),
    ];
    acc.begin_or_continue_projection("forward.pi_context_checkpoints", &columns)?;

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
            .query(params![cursor.as_deref(), PAGE_LIMIT])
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
            acc.push_row(&row)?;
        }
        if count == 0 {
            break;
        }
    }
    acc.finish_active_projection()
}

fn collect_pi_conversation_handovers(
    acc: &mut DomainAccumulator,
    core_db: &Connection,
) -> wire::Result<()> {
    let columns = vec![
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
    ];
    acc.begin_or_continue_projection("forward.pi_conversation_handovers", &columns)?;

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
            .query(params![cursor.as_deref(), PAGE_LIMIT])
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
            acc.push_row(&row)?;
        }
        if count == 0 {
            break;
        }
    }
    acc.finish_active_projection()
}

fn collect_approval_proofs(acc: &mut DomainAccumulator, core_db: &Connection) -> wire::Result<()> {
    let columns = vec![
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
    ];
    acc.begin_or_continue_projection("forward.approval_proofs", &columns)?;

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

    let mut cursor: Option<String> = None;
    loop {
        let mut rows = stmt
            .query(params![cursor.as_deref(), PAGE_LIMIT])
            .map_err(|_| Failure::Source)?;
        let mut count = 0usize;
        while let Some(r) = rows.next().map_err(|_| Failure::Source)? {
            count += 1;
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
            acc.push_row(&[
                TypedValue::text(approval_id)?,
                TypedValue::text(tool_call_id)?,
                TypedValue::text(arguments_json)?,
                TypedValue::text(canonical_envelope)?,
                TypedValue::text(argument_hash)?,
                TypedValue::opt_text(authorization_snapshot_json)?,
                TypedValue::text(workspace_id)?,
                TypedValue::text(owner_user_id)?,
                TypedValue::Integer(approval_version),
                TypedValue::Integer(tool_version),
                TypedValue::Integer(bot_policy_version),
                TypedValue::opt_text(device_grant_id)?,
                grant_version.map_or(TypedValue::Null, TypedValue::Integer),
                local_policy_version.map_or(TypedValue::Null, TypedValue::Integer),
            ])?;
        }
        if count == 0 {
            break;
        }
    }
    acc.finish_active_projection()
}

fn collect_forget_journal(
    acc: &mut DomainAccumulator,
    core_db: &Connection,
    dir: &Path,
    secrets: &Secrets,
) -> wire::Result<()> {
    let entries =
        bridge::verified_forget_entries(core_db, dir, secrets).map_err(|_| Failure::Privacy)?;
    let columns = vec![
        col("id", "text", false),
        col("selector_hash", "text", false),
        col("revision", "text", false),
        col("plan_json", "jsonb", false),
    ];
    acc.begin_or_continue_projection("forward.privacy_forget_journal", &columns)?;
    for (id, selector_hash, revision, plan_json) in entries {
        acc.push_row(&[
            TypedValue::text(id)?,
            TypedValue::text(selector_hash)?,
            TypedValue::text(revision)?,
            TypedValue::text(plan_json)?,
        ])?;
    }
    acc.finish_active_projection()
}

fn collect_sequences(
    acc: &mut DomainAccumulator,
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
    let columns = vec![
        col("projection", "text", false),
        col("source_table", "text", false),
        col("sequence_column", "text", false),
        col("source_rows", "integer", false),
        col("max_value", "integer", false),
        col("high_seq", "integer", false),
    ];
    acc.begin_or_continue_projection("forward.sequences", &columns)?;
    for (target, (m, seq_col)) in entries {
        let (rows, max_val, high_seq) = core.stats(m).map_err(map_import_error)?;
        acc.push_row(&[
            TypedValue::text(target)?,
            TypedValue::text(m.source.to_owned())?,
            TypedValue::text(seq_col.to_owned())?,
            TypedValue::Integer(rows),
            TypedValue::Integer(max_val),
            TypedValue::Integer(high_seq),
        ])?;
    }
    acc.finish_active_projection()
}

fn collect_stock_delegations(
    acc: &mut DomainAccumulator,
    core_db: &Connection,
    expected_workspace_key: &str,
    secrets: &Secrets,
) -> wire::Result<()> {
    let columns = vec![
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
    ];
    acc.begin_or_continue_projection("forward.stock_delegations", &columns)?;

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

    let mut cursor: Option<String> = None;
    loop {
        let mut rows = stmt
            .query(params![cursor.as_deref(), PAGE_LIMIT])
            .map_err(|_| Failure::Source)?;
        let mut count = 0usize;
        while let Some(r) = rows.next().map_err(|_| Failure::Source)? {
            count += 1;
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
            acc.push_row(&[
                TypedValue::text(session_id)?,
                TypedValue::text(instance_id)?,
                TypedValue::text(grant_id)?,
                TypedValue::Integer(session_version),
                TypedValue::Integer(session_created),
                TypedValue::Integer(session_expires),
                TypedValue::blob(&token_pin),
                TypedValue::text(issuer)?,
                TypedValue::text(subject)?,
                TypedValue::text(external_id)?,
                TypedValue::Integer(provider_version),
                TypedValue::text(connector_id)?,
                TypedValue::Integer(connector_version),
                TypedValue::Integer(binding_expires),
                TypedValue::Integer(user_version),
                TypedValue::Integer(membership_version),
                TypedValue::Integer(workspace_version),
                TypedValue::Integer(i64::from(active_chain)),
            ])?;
        }
        if count == 0 {
            break;
        }
    }
    acc.finish_active_projection()
}

fn map_import_error(err: ImportError) -> Failure {
    match err {
        ImportError::Source | ImportError::WalPresent => Failure::Source,
        ImportError::Unmapped | ImportError::Mapping => Failure::Schema,
        ImportError::Invalid | ImportError::InvalidSource { .. } | ImportError::Integrity => {
            Failure::Integrity
        }
        ImportError::Key => Failure::Permission,
        ImportError::Busy => Failure::Busy,
        ImportError::AlreadyRunning
        | ImportError::BatchConflict
        | ImportError::NewDatabaseRequired
        | ImportError::AlreadySealed
        | ImportError::Database
        | ImportError::Interrupted => Failure::Storage,
    }
}

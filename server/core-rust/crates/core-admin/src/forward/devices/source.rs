//! Read-only frozen SQLite (`core.db`) inspector for D3 device, NexAgent,
//! receipt, and external execution-authority verification.

use super::{
    BlockerCode, DigestBuilder, DrainEvidence, ExternalDisposition, ExternalSurfaceStatus,
    HandoffBlocker, HandoffScope, ParityDigests, RoutableCredential, SourceDeviceAudit,
    SourceSummary, decode_hex_32, push_blocker, valid_id,
};
use crate::forward::{
    progress,
    wire::{self, Failure},
};
use crate::mapping::devices::receipts::{ReceiptError, check_receipts};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet};

const PHONE_CREDENTIAL_LIFETIME_MS: i64 = 60_000;
const MAX_VERSION: i64 = 9_007_199_254_740_991;

const REQUIRED_SOURCE_TABLES: &[&str] = &[
    "identity_provider",
    "external_identities",
    "users",
    "memberships",
    "workspaces",
    "deleted_subjects",
    "devices",
    "device_credentials",
    "device_local_grants",
    "device_grants",
    "device_calls",
    "device_resource_leases",
];

pub(super) fn inspect(
    db: &Connection,
    scope: &HandoffScope,
    evidence: &DrainEvidence,
) -> wire::Result<SourceDeviceAudit> {
    let tables = list_tables(db)?;
    for &required in REQUIRED_SOURCE_TABLES {
        if !tables.contains(required) {
            return Err(Failure::Schema);
        }
    }

    let mut blockers = Vec::new();
    let mut external_surfaces = Vec::new();

    // 1. Verify single-account owner provenance and derived workspace_key.
    let (verified_subject, external_identity_id) = verify_owner(db, scope)?;

    // 2. Reuse mapping::devices::receipts::check_receipts directly.
    let superseded_receipts = match check_receipts(db) {
        Ok(stats) => stats.superseded_receipts,
        Err(ReceiptError::MissingToolBodies { count }) => {
            push_blocker(
                &mut blockers,
                BlockerCode::MissingToolResultBodies,
                "device_calls",
                count,
            );
            0
        }
        Err(ReceiptError::Source) => return Err(Failure::Source),
    };

    // 3. Devices inventory & owner verification.
    let (
        device_statuses,
        bound_devices,
        enrolling_devices,
        revoked_devices,
        devices_digest,
        bound_device_meta,
    ) = inspect_devices(db, &mut blockers)?;

    // 4. Device credentials & routable active credentials (desktop + Android phone session proof).
    let (active_credentials, credentials_digest, routable_credentials) = inspect_credentials(
        db,
        &tables,
        scope.at_ms,
        &external_identity_id,
        &device_statuses,
        &bound_device_meta,
        &mut blockers,
    )?;

    // 5. Device local grants & bot grants.
    let (active_local_grants, local_grants_digest) =
        inspect_local_grants(db, &device_statuses, &mut blockers)?;
    let (active_bot_grants, bot_grants_digest) =
        inspect_bot_grants(db, &device_statuses, &mut blockers)?;

    // 6. Pending enrollments, device calls, and resource leases.
    if tables.contains("device_enrollments") {
        let pending_enrollments: u64 = db
            .query_row(
                "SELECT count(*) FROM main.device_enrollments
                 WHERE status IN ('pending', 'approved')",
                [],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Source)?;
        push_blocker(
            &mut blockers,
            BlockerCode::PendingDeviceEnrollments,
            "device_enrollments",
            pending_enrollments,
        );
    }

    let (terminal_device_calls, unknown_device_calls, device_calls_digest) =
        inspect_device_calls(db, &device_statuses, &mut blockers)?;

    let active_leases: u64 = db
        .query_row(
            "SELECT count(*) FROM main.device_resource_leases",
            [],
            |r| r.get(0),
        )
        .map_err(|_| Failure::Source)?;
    push_blocker(
        &mut blockers,
        BlockerCode::ActiveDeviceResourceLeases,
        "device_resource_leases",
        active_leases,
    );

    // 7. NexAgent (`cli_agent_*`) continuity: sessions, workbenches, ops, outbox, approvals, abandoned starts.
    let agent = inspect_agent_sessions(db, &tables, scope.at_ms, &device_statuses, &mut blockers)?;

    // 8. External execution surfaces (routines, private/shared Feishu, WeCom, APNs, OAuth/connectors,
    //    Stock, auto summaries, generic pending outbox/deliveries).
    let apns_token_hashes =
        inspect_external_surfaces(db, &tables, evidence, &mut blockers, &mut external_surfaces)?;

    Ok(SourceDeviceAudit {
        summary: SourceSummary {
            bound_devices,
            enrolling_devices,
            revoked_devices,
            active_credentials,
            routable_credentials: routable_credentials.len() as u64,
            active_local_grants,
            active_bot_grants,
            terminal_device_calls,
            unknown_device_calls,
            superseded_receipts,
            agent_sessions: agent.sessions,
            agent_sessions_needing_resync: agent.sessions_needing_resync,
            agent_terminal_ops: agent.terminal_ops,
            agent_unknown_ops: agent.unknown_ops,
            agent_send_receipts: agent.send_receipts,
            agent_pending_approvals: agent.pending_approvals,
        },
        external_surfaces,
        blockers,
        verified_subject,
        digests: ParityDigests {
            devices: devices_digest,
            credentials: credentials_digest,
            local_grants: local_grants_digest,
            bot_grants: bot_grants_digest,
            device_calls: device_calls_digest,
            agent_sessions: agent.sessions_digest,
            agent_ops: agent.ops_digest,
            agent_send_requests: agent.send_requests_digest,
            agent_requests: agent.requests_digest,
        },
        routable_credentials,
        apns_token_hashes,
    })
}

fn list_tables(db: &Connection) -> wire::Result<BTreeSet<String>> {
    let mut stmt = db
        .prepare("SELECT name FROM pragma_table_list WHERE schema='main' AND type='table'")
        .map_err(|_| Failure::Source)?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|_| Failure::Source)?
        .collect::<rusqlite::Result<BTreeSet<_>>>()
        .map_err(|_| Failure::Source)?;
    Ok(rows)
}

fn verify_owner(db: &Connection, scope: &HandoffScope) -> wire::Result<(String, String)> {
    let mut stmt = db
        .prepare(
            "SELECT e.subject, e.id
             FROM main.identity_provider p
             JOIN main.external_identities e ON e.id = p.external_identity_id
             JOIN main.workspaces w ON w.owner_user_id = e.user_id
             JOIN main.memberships m ON m.workspace_id = w.id AND m.user_id = e.user_id
             JOIN main.users u ON u.id = e.user_id
             WHERE p.connected = 1
               AND p.base_url = e.issuer
               AND e.issuer = ?1
               AND e.status = 'active'
               AND e.revoked_at IS NULL
               AND u.status = 'active'
               AND m.status = 'active'
               AND w.status = 'active'
               AND u.id = 'local-owner'
               AND w.id = 'personal'
               AND NOT EXISTS(
                 SELECT 1 FROM main.deleted_subjects ds
                 WHERE ds.issuer = e.issuer AND ds.subject = e.subject
               )",
        )
        .map_err(|_| Failure::Source)?;
    let mut rows = stmt.query([&scope.issuer]).map_err(|_| Failure::Source)?;
    let Some(first) = rows.next().map_err(|_| Failure::Source)? else {
        return Err(Failure::Binding);
    };
    let subject: String = first.get(0).map_err(|_| Failure::Source)?;
    let ext_id: String = first.get(1).map_err(|_| Failure::Source)?;
    if rows.next().map_err(|_| Failure::Source)?.is_some() {
        return Err(Failure::Binding);
    }
    let derived =
        progress::derive_workspace_key(&scope.issuer, &subject).map_err(|_| Failure::Binding)?;
    if derived != scope.workspace_key {
        return Err(Failure::Binding);
    }
    Ok((subject, ext_id))
}

struct BoundDeviceMeta {
    platform: String,
    version: i64,
    session_id: Option<String>,
    machine_id: Option<String>,
}

type DevicesInspectResult = (
    BTreeMap<String, String>,
    u64,
    u64,
    u64,
    String,
    BTreeMap<String, BoundDeviceMeta>,
);

fn inspect_devices(
    db: &Connection,
    blockers: &mut Vec<HandoffBlocker>,
) -> wire::Result<DevicesInspectResult> {
    let mut stmt = db
        .prepare(
            "SELECT id, workspace_id, owner_user_id, platform, status, revoked_at, version, session_id, machine_id
             FROM main.devices
             ORDER BY id",
        )
        .map_err(|_| Failure::Source)?;
    let mut rows = stmt.query([]).map_err(|_| Failure::Source)?;

    let mut statuses = BTreeMap::new();
    let mut bound_meta = BTreeMap::new();
    let mut bound = 0u64;
    let mut enrolling = 0u64;
    let mut revoked = 0u64;
    let mut digest = DigestBuilder::new(b"nex.d3.devices.v1");

    while let Some(row) = rows.next().map_err(|_| Failure::Source)? {
        let id: String = row.get(0).map_err(|_| Failure::Source)?;
        let ws: String = row.get(1).map_err(|_| Failure::Source)?;
        let owner: String = row.get(2).map_err(|_| Failure::Source)?;
        let platform: String = row.get(3).map_err(|_| Failure::Source)?;
        let status: String = row.get(4).map_err(|_| Failure::Source)?;
        let revoked_at: Option<i64> = row.get(5).map_err(|_| Failure::Source)?;
        let version: i64 = row.get(6).map_err(|_| Failure::Source)?;
        let session_id: Option<String> = row.get(7).map_err(|_| Failure::Source)?;
        let machine_id: Option<String> = row.get(8).map_err(|_| Failure::Source)?;

        if !valid_id(&id)
            || ws != "personal"
            || owner != "local-owner"
            || !(1..=MAX_VERSION).contains(&version)
            || !matches!(platform.as_str(), "windows" | "macos" | "linux" | "android")
            || (status == "revoked") != revoked_at.is_some()
        {
            push_blocker(blockers, BlockerCode::DeviceOwnerMismatch, "devices", 1);
            continue;
        }
        match status.as_str() {
            "bound" => {
                bound += 1;
                bound_meta.insert(
                    id.clone(),
                    BoundDeviceMeta {
                        platform: platform.clone(),
                        version,
                        session_id: session_id.clone(),
                        machine_id: machine_id.clone(),
                    },
                );
            }
            "enrolling" => enrolling += 1,
            "revoked" => revoked += 1,
            _ => {
                push_blocker(blockers, BlockerCode::DeviceOwnerMismatch, "devices", 1);
                continue;
            }
        }
        let ver_str = version.to_string();
        let rev_str = revoked_at.map(|v| v.to_string()).unwrap_or_default();
        let sess_str = session_id.as_deref().unwrap_or("");
        let mach_str = machine_id.as_deref().unwrap_or("");
        digest.record(&[
            &id, &ws, &owner, &platform, &status, &rev_str, &ver_str, sess_str, mach_str,
        ]);
        statuses.insert(id, status);
    }

    Ok((
        statuses,
        bound,
        enrolling,
        revoked,
        digest.finish()?,
        bound_meta,
    ))
}

fn inspect_credentials(
    db: &Connection,
    tables: &BTreeSet<String>,
    at_ms: i64,
    external_identity_id: &str,
    device_statuses: &BTreeMap<String, String>,
    bound_meta: &BTreeMap<String, BoundDeviceMeta>,
    blockers: &mut Vec<HandoffBlocker>,
) -> wire::Result<(u64, String, Vec<RoutableCredential>)> {
    let mut stmt = db
        .prepare(
            "SELECT id, device_id, family_id, generation, access_hash, refresh_hash, status, issued_at, access_expires_at
             FROM main.device_credentials
             ORDER BY id",
        )
        .map_err(|_| Failure::Source)?;
    let mut rows = stmt.query([]).map_err(|_| Failure::Source)?;

    let mut active_count = 0u64;
    let mut active_per_device = BTreeSet::new();
    let mut routable = Vec::new();
    let mut digest = DigestBuilder::new(b"nex.d3.device_credentials.v1");

    while let Some(row) = rows.next().map_err(|_| Failure::Source)? {
        let id: String = row.get(0).map_err(|_| Failure::Source)?;
        let device_id: String = row.get(1).map_err(|_| Failure::Source)?;
        let family_id: String = row.get(2).map_err(|_| Failure::Source)?;
        let generation: i64 = row.get(3).map_err(|_| Failure::Source)?;
        let access_hash: String = row.get(4).map_err(|_| Failure::Source)?;
        let refresh_hash: String = row.get(5).map_err(|_| Failure::Source)?;
        let status: String = row.get(6).map_err(|_| Failure::Source)?;
        let issued_at: i64 = row.get(7).map_err(|_| Failure::Source)?;
        let access_expires_at: i64 = row.get(8).map_err(|_| Failure::Source)?;

        if !valid_id(&id)
            || !device_statuses.contains_key(&device_id)
            || !(1..=MAX_VERSION).contains(&generation)
            || !progress::valid_hex(&access_hash, 64)
            || !progress::valid_hex(&refresh_hash, 64)
            || issued_at <= 0
            || access_expires_at <= issued_at
            || !matches!(status.as_str(), "active" | "revoked" | "rotated")
        {
            push_blocker(
                blockers,
                BlockerCode::DeviceOwnerMismatch,
                "device_credentials",
                1,
            );
            continue;
        }

        let gen_str = generation.to_string();
        let iss_str = issued_at.to_string();
        let exp_str = access_expires_at.to_string();
        digest.record(&[
            &id,
            &device_id,
            &family_id,
            &gen_str,
            &access_hash,
            &refresh_hash,
            &status,
            &iss_str,
            &exp_str,
        ]);

        if status == "active" {
            active_count += 1;
            if !active_per_device.insert(device_id.clone()) {
                push_blocker(
                    blockers,
                    BlockerCode::CredentialParityMismatch,
                    "device_credentials",
                    1,
                );
                continue;
            }
            if access_expires_at > at_ms
                && let Some(meta) = bound_meta.get(&device_id)
            {
                let eligible = if meta.platform == "android" {
                    android_session_valid(
                        db,
                        tables,
                        meta,
                        external_identity_id,
                        at_ms,
                        issued_at,
                        access_expires_at,
                        blockers,
                    )?
                } else {
                    true
                };
                if eligible {
                    routable.push(RoutableCredential {
                        device_id,
                        access_hash: decode_hex_32(&access_hash)?,
                        version: meta.version,
                        expires_at: access_expires_at,
                    });
                }
            }
        }
    }

    routable.sort_by(|a, b| a.device_id.cmp(&b.device_id));
    Ok((active_count, digest.finish()?, routable))
}

#[allow(clippy::too_many_arguments)]
fn android_session_valid(
    db: &Connection,
    tables: &BTreeSet<String>,
    meta: &BoundDeviceMeta,
    external_identity_id: &str,
    at_ms: i64,
    issued_at: i64,
    access_expires_at: i64,
    blockers: &mut Vec<HandoffBlocker>,
) -> wire::Result<bool> {
    let Some(login_id) = meta.session_id.as_deref() else {
        push_blocker(blockers, BlockerCode::DeviceOwnerMismatch, "devices", 1);
        return Ok(false);
    };
    if !valid_id(login_id)
        || login_id == "desktop-owner"
        || meta.machine_id.is_some()
        || access_expires_at - issued_at > PHONE_CREDENTIAL_LIFETIME_MS
    {
        push_blocker(blockers, BlockerCode::DeviceOwnerMismatch, "devices", 1);
        return Ok(false);
    }
    if !tables.contains("user_sessions") || !tables.contains("client_sessions") {
        return Ok(false);
    }
    let rev_filter = if tables.contains("identity_revocations") {
        "AND NOT EXISTS(SELECT 1 FROM main.identity_revocations v WHERE v.session_id = s.id)"
    } else {
        ""
    };
    let stock_filter = if tables.contains("stock_finance_sessions") {
        "AND NOT EXISTS(SELECT 1 FROM main.stock_finance_sessions f WHERE f.session_id = s.id)"
    } else {
        ""
    };
    let sql = format!(
        "SELECT EXISTS(
            SELECT 1 FROM main.user_sessions s
            JOIN main.client_sessions c ON c.session_id = s.id
            JOIN main.external_identities e ON e.id = s.external_identity_id AND e.user_id = s.user_id
            WHERE s.id = ?1
              AND s.workspace_id = 'personal'
              AND s.user_id = 'local-owner'
              AND s.protocol = 'native-v1'
              AND s.revocation_mode = 'native_status'
              AND s.external_identity_id = ?2
              AND e.protocol = s.protocol
              AND s.revoked_at IS NULL
              AND s.expires_at > ?3
              AND s.created_at <= ?4
              AND s.expires_at > ?4
              AND length(c.name) > 0
              {rev_filter}
              {stock_filter}
        )"
    );
    let ok: bool = db
        .query_row(
            &sql,
            params![login_id, external_identity_id, at_ms, issued_at],
            |r| r.get(0),
        )
        .map_err(|_| Failure::Source)?;
    Ok(ok)
}

fn inspect_local_grants(
    db: &Connection,
    device_statuses: &BTreeMap<String, String>,
    blockers: &mut Vec<HandoffBlocker>,
) -> wire::Result<(u64, String)> {
    let mut stmt = db
        .prepare(
            "SELECT device_id, local_grant_id, workspace_id, owner_user_id, policy_version, status
             FROM main.device_local_grants
             ORDER BY device_id, local_grant_id",
        )
        .map_err(|_| Failure::Source)?;
    let mut rows = stmt.query([]).map_err(|_| Failure::Source)?;
    let mut active = 0u64;
    let mut digest = DigestBuilder::new(b"nex.d3.device_local_grants.v1");
    while let Some(row) = rows.next().map_err(|_| Failure::Source)? {
        let device_id: String = row.get(0).map_err(|_| Failure::Source)?;
        let local_grant_id: String = row.get(1).map_err(|_| Failure::Source)?;
        let ws: String = row.get(2).map_err(|_| Failure::Source)?;
        let owner: String = row.get(3).map_err(|_| Failure::Source)?;
        let policy_version: i64 = row.get(4).map_err(|_| Failure::Source)?;
        let status: String = row.get(5).map_err(|_| Failure::Source)?;
        if !device_statuses.contains_key(&device_id)
            || ws != "personal"
            || owner != "local-owner"
            || policy_version <= 0
            || !matches!(status.as_str(), "active" | "revoked")
        {
            push_blocker(
                blockers,
                BlockerCode::DeviceOwnerMismatch,
                "device_local_grants",
                1,
            );
            continue;
        }
        if status == "active" {
            active += 1;
        }
        let ver_str = policy_version.to_string();
        digest.record(&[&device_id, &local_grant_id, &ws, &owner, &ver_str, &status]);
    }
    Ok((active, digest.finish()?))
}

fn inspect_bot_grants(
    db: &Connection,
    device_statuses: &BTreeMap<String, String>,
    blockers: &mut Vec<HandoffBlocker>,
) -> wire::Result<(u64, String)> {
    let mut stmt = db
        .prepare(
            "SELECT id, workspace_id, owner_user_id, bot_id, device_id, local_grant_id,
                    local_policy_version, status, expires_at, version
             FROM main.device_grants
             ORDER BY id",
        )
        .map_err(|_| Failure::Source)?;
    let mut rows = stmt.query([]).map_err(|_| Failure::Source)?;
    let mut active = 0u64;
    let mut digest = DigestBuilder::new(b"nex.d3.device_grants.v1");
    while let Some(row) = rows.next().map_err(|_| Failure::Source)? {
        let id: String = row.get(0).map_err(|_| Failure::Source)?;
        let ws: String = row.get(1).map_err(|_| Failure::Source)?;
        let owner: String = row.get(2).map_err(|_| Failure::Source)?;
        let bot_id: String = row.get(3).map_err(|_| Failure::Source)?;
        let device_id: String = row.get(4).map_err(|_| Failure::Source)?;
        let local_grant_id: String = row.get(5).map_err(|_| Failure::Source)?;
        let local_policy_version: i64 = row.get(6).map_err(|_| Failure::Source)?;
        let status: String = row.get(7).map_err(|_| Failure::Source)?;
        let expires_at: i64 = row.get(8).map_err(|_| Failure::Source)?;
        let version: i64 = row.get(9).map_err(|_| Failure::Source)?;
        if !device_statuses.contains_key(&device_id)
            || ws != "personal"
            || owner != "local-owner"
            || local_policy_version <= 0
            || version <= 0
            || !matches!(status.as_str(), "active" | "revoked" | "stale")
        {
            push_blocker(
                blockers,
                BlockerCode::DeviceOwnerMismatch,
                "device_grants",
                1,
            );
            continue;
        }
        if status == "active" {
            active += 1;
        }
        let lp_str = local_policy_version.to_string();
        let exp_str = expires_at.to_string();
        let ver_str = version.to_string();
        digest.record(&[
            &id,
            &ws,
            &owner,
            &bot_id,
            &device_id,
            &local_grant_id,
            &lp_str,
            &status,
            &exp_str,
            &ver_str,
        ]);
    }
    Ok((active, digest.finish()?))
}

fn inspect_device_calls(
    db: &Connection,
    device_statuses: &BTreeMap<String, String>,
    blockers: &mut Vec<HandoffBlocker>,
) -> wire::Result<(u64, u64, String)> {
    let mut stmt = db
        .prepare(
            "SELECT id, workspace_id, owner_user_id, device_id, status, result_hash, received_at, wire_hash
             FROM main.device_calls
             ORDER BY id",
        )
        .map_err(|_| Failure::Source)?;
    let mut rows = stmt.query([]).map_err(|_| Failure::Source)?;
    let mut terminal = 0u64;
    let mut unknown = 0u64;
    let mut digest = DigestBuilder::new(b"nex.d3.device_calls.v1");

    while let Some(row) = rows.next().map_err(|_| Failure::Source)? {
        let id: String = row.get(0).map_err(|_| Failure::Source)?;
        let ws: String = row.get(1).map_err(|_| Failure::Source)?;
        let owner: String = row.get(2).map_err(|_| Failure::Source)?;
        let device_id: String = row.get(3).map_err(|_| Failure::Source)?;
        let status: String = row.get(4).map_err(|_| Failure::Source)?;
        let result_hash: Option<String> = row.get(5).map_err(|_| Failure::Source)?;
        let received_at: Option<i64> = row.get(6).map_err(|_| Failure::Source)?;
        let wire_hash: Option<String> = row.get(7).map_err(|_| Failure::Source)?;

        if !device_statuses.contains_key(&device_id) || ws != "personal" || owner != "local-owner" {
            push_blocker(
                blockers,
                BlockerCode::DeviceOwnerMismatch,
                "device_calls",
                1,
            );
            continue;
        }
        match status.as_str() {
            "queued" | "delivered" | "running" => {
                push_blocker(blockers, BlockerCode::ActiveDeviceCalls, "device_calls", 1);
            }
            "succeeded" | "failed" | "cancelled" => terminal += 1,
            "unknown" => unknown += 1,
            _ => {
                push_blocker(blockers, BlockerCode::ActiveDeviceCalls, "device_calls", 1);
            }
        }
        let rh = result_hash.as_deref().unwrap_or("");
        let rec = received_at.map(|v| v.to_string()).unwrap_or_default();
        let wh = wire_hash.as_deref().unwrap_or("");
        digest.record(&[&id, &device_id, &status, rh, &rec, wh]);
    }
    Ok((terminal, unknown, digest.finish()?))
}

struct AgentSourceAudit {
    sessions: u64,
    sessions_needing_resync: u64,
    terminal_ops: u64,
    unknown_ops: u64,
    send_receipts: u64,
    pending_approvals: u64,
    sessions_digest: String,
    ops_digest: String,
    send_requests_digest: String,
    requests_digest: String,
}

fn inspect_agent_sessions(
    db: &Connection,
    tables: &BTreeSet<String>,
    at_ms: i64,
    device_statuses: &BTreeMap<String, String>,
    blockers: &mut Vec<HandoffBlocker>,
) -> wire::Result<AgentSourceAudit> {
    let mut sessions_count = 0u64;
    let mut sessions_resync = 0u64;
    let mut known_sessions = BTreeSet::new();
    let mut sessions_digest = DigestBuilder::new(b"nex.d3.cli_agent_sessions.v1");

    if tables.contains("cli_agent_sessions") {
        let mut stmt = db
            .prepare(
                "SELECT key, device_id, engine, state FROM main.cli_agent_sessions ORDER BY key",
            )
            .map_err(|_| Failure::Source)?;
        let mut rows = stmt.query([]).map_err(|_| Failure::Source)?;
        while let Some(row) = rows.next().map_err(|_| Failure::Source)? {
            let key: String = row.get(0).map_err(|_| Failure::Source)?;
            let device_id: String = row.get(1).map_err(|_| Failure::Source)?;
            let engine: String = row.get(2).map_err(|_| Failure::Source)?;
            let state: String = row.get(3).map_err(|_| Failure::Source)?;
            if !valid_id(&key) || !device_statuses.contains_key(&device_id) {
                push_blocker(
                    blockers,
                    BlockerCode::AgentSessionOwnerMismatch,
                    "cli_agent_sessions",
                    1,
                );
                continue;
            }
            if matches!(state.as_str(), "running" | "waiting") {
                sessions_resync += 1;
            }
            sessions_count += 1;
            known_sessions.insert(key.clone());
            sessions_digest.record(&[&key, &device_id, &engine, &state]);
        }
    }

    if tables.contains("cli_agent_workbench") {
        let pending_handoff: u64 = db
            .query_row(
                "SELECT count(*) FROM main.cli_agent_workbench
                 WHERE deleted_at IS NULL
                   AND pending_handoff_json IS NOT NULL
                   AND length(trim(pending_handoff_json)) > 0",
                [],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Source)?;
        push_blocker(
            blockers,
            BlockerCode::AgentPendingHandoff,
            "cli_agent_workbench",
            pending_handoff,
        );
    }

    if tables.contains("cli_agent_abandoned_starts") {
        let mut stmt = db
            .prepare(
                "SELECT a.device_id, d.status
                 FROM main.cli_agent_abandoned_starts a
                 LEFT JOIN main.devices d ON d.id = a.device_id
                 WHERE a.stopped = 0 OR a.session_key IS NULL",
            )
            .map_err(|_| Failure::Source)?;
        let mut rows = stmt.query([]).map_err(|_| Failure::Source)?;
        while let Some(row) = rows.next().map_err(|_| Failure::Source)? {
            let device_id: String = row.get(0).map_err(|_| Failure::Source)?;
            let status: Option<String> = row.get(1).map_err(|_| Failure::Source)?;
            // Revoked/deleted device abandoned rows are carry-only (matching preflight/linked.rs);
            // missing device_id or live/enrolling devices block handoff.
            if device_id.is_empty() || matches!(status.as_deref(), Some("bound" | "enrolling")) {
                push_blocker(
                    blockers,
                    BlockerCode::UnstoppedAbandonedStarts,
                    "cli_agent_abandoned_starts",
                    1,
                );
            }
        }
    }

    let mut terminal_ops = 0u64;
    let mut unknown_ops = 0u64;
    let mut ops_digest = DigestBuilder::new(b"nex.d3.cli_agent_ops.v1");
    if tables.contains("cli_agent_ops") {
        let mut stmt = db
            .prepare(
                "SELECT id, device_id, session_key, op, status FROM main.cli_agent_ops ORDER BY id",
            )
            .map_err(|_| Failure::Source)?;
        let mut rows = stmt.query([]).map_err(|_| Failure::Source)?;
        while let Some(row) = rows.next().map_err(|_| Failure::Source)? {
            let id: String = row.get(0).map_err(|_| Failure::Source)?;
            let device_id: String = row.get(1).map_err(|_| Failure::Source)?;
            let session_key: Option<String> = row.get(2).map_err(|_| Failure::Source)?;
            let op: String = row.get(3).map_err(|_| Failure::Source)?;
            let status: String = row.get(4).map_err(|_| Failure::Source)?;
            match status.as_str() {
                "sent" => {
                    push_blocker(blockers, BlockerCode::AgentUnsettledOps, "cli_agent_ops", 1)
                }
                "succeeded" | "failed" => terminal_ops += 1,
                "unknown" => unknown_ops += 1,
                _ => push_blocker(blockers, BlockerCode::AgentUnsettledOps, "cli_agent_ops", 1),
            }
            let sk = session_key.as_deref().unwrap_or("");
            ops_digest.record(&[&id, &device_id, sk, &op, &status]);
        }
    }

    if tables.contains("cli_agent_outbox") {
        let unsettled_outbox: u64 = db
            .query_row(
                "SELECT count(*) FROM main.cli_agent_outbox
                 WHERE status IN ('pending', 'claimed', 'sent', 'uncertain')",
                [],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Source)?;
        push_blocker(
            blockers,
            BlockerCode::AgentUnsettledOutbox,
            "cli_agent_outbox",
            unsettled_outbox,
        );

        if tables.contains("cli_team_mail") {
            let mail_cols = table_columns(db, "cli_team_mail")?;
            let has_outbox = mail_cols.contains("outbox_id");
            let has_req = mail_cols.contains("delivery_request_id")
                && tables.contains("cli_agent_send_requests");
            let expr = match (has_outbox, has_req) {
                (true, true) => Some(
                    "coalesce(nullif(m.outbox_id,''), (SELECT nullif(outbox_id,'') FROM main.cli_agent_send_requests WHERE request_id = nullif(m.delivery_request_id,'')))",
                ),
                (true, false) => Some("nullif(m.outbox_id,'')"),
                (false, true) => Some(
                    "(SELECT nullif(outbox_id,'') FROM main.cli_agent_send_requests WHERE request_id = nullif(m.delivery_request_id,''))",
                ),
                (false, false) => None,
            };
            if let Some(lookup_expr) = expr {
                let read_mail_pending: u64 = db
                    .query_row(
                        &format!(
                            "SELECT count(*) FROM main.cli_agent_outbox
                             WHERE status = 'pending' AND id IN (
                               SELECT {lookup_expr} FROM main.cli_team_mail m WHERE m.status = 'read'
                             )"
                        ),
                        [],
                        |r| r.get(0),
                    )
                    .map_err(|_| Failure::Source)?;
                push_blocker(
                    blockers,
                    BlockerCode::AgentReadMailPending,
                    "cli_agent_outbox",
                    read_mail_pending,
                );
            }
        }
    }

    let mut send_receipts = 0u64;
    let mut send_requests_digest = DigestBuilder::new(b"nex.d3.cli_agent_send_requests.v1");
    if tables.contains("cli_agent_send_requests") {
        let mut stmt = db
            .prepare(
                "SELECT request_id, fingerprint, outbox_id
                 FROM main.cli_agent_send_requests
                 ORDER BY request_id",
            )
            .map_err(|_| Failure::Source)?;
        let mut rows = stmt.query([]).map_err(|_| Failure::Source)?;
        while let Some(row) = rows.next().map_err(|_| Failure::Source)? {
            let request_id: String = row.get(0).map_err(|_| Failure::Source)?;
            let fingerprint: String = row.get(1).map_err(|_| Failure::Source)?;
            let outbox_id: Option<String> = row.get(2).map_err(|_| Failure::Source)?;
            send_receipts += 1;
            send_requests_digest.record(&[
                &request_id,
                &fingerprint,
                outbox_id.as_deref().unwrap_or(""),
            ]);
        }
    }

    let mut pending_approvals = 0u64;
    let mut requests_digest = DigestBuilder::new(b"nex.d3.cli_agent_requests.v1");
    if tables.contains("cli_agent_requests") {
        let mut stmt = db
            .prepare(
                "SELECT id, session_key, status, expires_at
                 FROM main.cli_agent_requests
                 ORDER BY id",
            )
            .map_err(|_| Failure::Source)?;
        let mut rows = stmt.query([]).map_err(|_| Failure::Source)?;
        while let Some(row) = rows.next().map_err(|_| Failure::Source)? {
            let id: String = row.get(0).map_err(|_| Failure::Source)?;
            let session_key: String = row.get(1).map_err(|_| Failure::Source)?;
            let status: String = row.get(2).map_err(|_| Failure::Source)?;
            let expires_at: i64 = row.get(3).map_err(|_| Failure::Source)?;
            if status == "pending" {
                if !known_sessions.contains(&session_key) {
                    push_blocker(
                        blockers,
                        BlockerCode::AgentOrphanApprovalRequest,
                        "cli_agent_requests",
                        1,
                    );
                } else if expires_at > at_ms {
                    pending_approvals += 1;
                }
            }
            let exp_str = expires_at.to_string();
            requests_digest.record(&[&id, &session_key, &status, &exp_str]);
        }
    }

    if tables.contains("cli_agent_supervision_actions") {
        let unsettled_sup: u64 = db
            .query_row(
                "SELECT count(*) FROM main.cli_agent_supervision_actions
                 WHERE status = 'pending'
                    OR (status = 'sent' AND (reason = 'unknown' OR lower(substr(coalesce(reason,''), 1, 7)) = 'triage:'))",
                [],
                |r| r.get(0),
            )
            .map_err(|_| Failure::Source)?;
        push_blocker(
            blockers,
            BlockerCode::AgentUnsettledSupervision,
            "cli_agent_supervision_actions",
            unsettled_sup,
        );
    }

    Ok(AgentSourceAudit {
        sessions: sessions_count,
        sessions_needing_resync: sessions_resync,
        terminal_ops,
        unknown_ops,
        send_receipts,
        pending_approvals,
        sessions_digest: sessions_digest.finish()?,
        ops_digest: ops_digest.finish()?,
        send_requests_digest: send_requests_digest.finish()?,
        requests_digest: requests_digest.finish()?,
    })
}

fn inspect_external_surfaces(
    db: &Connection,
    tables: &BTreeSet<String>,
    evidence: &DrainEvidence,
    blockers: &mut Vec<HandoffBlocker>,
    surfaces: &mut Vec<ExternalSurfaceStatus>,
) -> wire::Result<Vec<String>> {
    // 1. Routines
    let enabled_routines = if tables.contains("agent_routines") {
        query_u64(
            db,
            "SELECT count(*) FROM main.agent_routines WHERE enabled = 1 AND deleted_at IS NULL",
        )?
    } else {
        0
    };
    let pending_routines = (if tables.contains("routine_occurrences") {
        query_u64(
            db,
            "SELECT count(*) FROM main.routine_occurrences WHERE status IN ('pending', 'running', 'retrying')",
        )?
    } else {
        0
    }) + (if tables.contains("routine_occurrence_attempts") {
        query_u64(
            db,
            "SELECT count(*) FROM main.routine_occurrence_attempts WHERE status = 'running'",
        )?
    } else {
        0
    });
    push_blocker(
        blockers,
        BlockerCode::PendingRoutines,
        "routines",
        pending_routines,
    );
    surfaces.push(classify_surface(
        "routines",
        enabled_routines,
        pending_routines,
        evidence.exclusivity().routines(),
    ));

    // 2. Private Feishu (and explicitly unsupported Shared Feishu)
    let feishu_apps = if tables.contains("personal_feishu_apps") {
        query_u64(db, "SELECT count(*) FROM main.personal_feishu_apps")?
    } else {
        0
    };
    let feishu_pending = (if tables.contains("personal_feishu_messages") {
        query_u64(
            db,
            "SELECT count(*) FROM main.personal_feishu_messages
             WHERE (state IN ('pending','retry') AND payload IS NOT NULL)
                OR state IS NULL
                OR (state = 'retry' AND payload IS NULL)
                OR state NOT IN ('pending','retry','routed','ignored','failed','cancelled','social_sent')",
        )?
    } else {
        0
    }) + (if tables.contains("feishu_delivery_parts") {
        query_u64(
            db,
            "SELECT count(*) FROM main.feishu_delivery_parts
             WHERE state IN ('pending', 'sending', 'unknown', 'needs_reconciliation')
                OR (state = 'pending' AND first_post_at IS NOT NULL)",
        )?
    } else {
        0
    }) + (if tables.contains("feishu_reply_waiting") {
        query_u64(db, "SELECT count(*) FROM main.feishu_reply_waiting")?
    } else {
        0
    });
    push_blocker(
        blockers,
        BlockerCode::PendingPrivateFeishu,
        "private_feishu",
        feishu_pending,
    );
    surfaces.push(classify_surface(
        "private_feishu",
        feishu_apps,
        feishu_pending,
        evidence.exclusivity().private_feishu(),
    ));

    if tables.contains("feishu_router_inbox") {
        let shared_pending = query_u64(
            db,
            "SELECT count(*) FROM main.feishu_router_inbox WHERE state IN ('pending', 'retry')",
        )?;
        push_blocker(
            blockers,
            BlockerCode::UnsupportedSharedFeishuActive,
            "shared_feishu",
            shared_pending,
        );
        surfaces.push(ExternalSurfaceStatus {
            surface: "shared_feishu",
            disposition: ExternalDisposition::UnsupportedDisabled,
            configured_count: shared_pending,
            pending_count: shared_pending,
            execution_allowed: false,
        });
    }

    // 3. WeCom
    let wecom_apps = if tables.contains("personal_wecom_apps") {
        query_u64(
            db,
            "SELECT count(*) FROM main.personal_wecom_apps WHERE connection <> 'disabled'",
        )?
    } else {
        0
    };
    let wecom_pending = (if tables.contains("personal_wecom_messages") {
        query_u64(
            db,
            "SELECT count(*) FROM main.personal_wecom_messages WHERE state = 'processing'",
        )?
    } else {
        0
    }) + (if tables.contains("personal_wecom_outbound") {
        query_u64(
            db,
            "SELECT count(*) FROM main.personal_wecom_outbound WHERE state IN ('sending', 'retry', 'unknown')",
        )?
    } else {
        0
    });
    push_blocker(blockers, BlockerCode::PendingWecom, "wecom", wecom_pending);
    surfaces.push(classify_surface(
        "wecom",
        wecom_apps,
        wecom_pending,
        evidence.exclusivity().wecom(),
    ));

    // 4. APNs
    let mut apns_tokens = Vec::new();
    if tables.contains("apns_devices") {
        let mut stmt = db
            .prepare("SELECT token_hash FROM main.apns_devices ORDER BY token_hash")
            .map_err(|_| Failure::Source)?;
        let mut rows = stmt.query([]).map_err(|_| Failure::Source)?;
        while let Some(row) = rows.next().map_err(|_| Failure::Source)? {
            let hash: String = row.get(0).map_err(|_| Failure::Source)?;
            if progress::valid_hex(&hash, 64) {
                apns_tokens.push(hash);
            }
        }
    }
    surfaces.push(classify_surface(
        "apns",
        apns_tokens.len() as u64,
        0,
        evidence.exclusivity().apns(),
    ));

    // 5. Personal connectors & OAuth monitors
    let active_monitors = if tables.contains("personal_connector_monitors") {
        query_u64(
            db,
            "SELECT count(*) FROM main.personal_connector_monitors WHERE enabled = 1",
        )?
    } else {
        0
    };
    surfaces.push(classify_surface(
        "connectors_oauth",
        active_monitors,
        0,
        evidence.exclusivity().connectors_oauth(),
    ));

    // 6. Explicitly unsupported Stock & auto CLI summaries (per contract: never re-enable)
    let stock_count = (if tables.contains("stock_finance_bindings") {
        query_u64(db, "SELECT count(*) FROM main.stock_finance_bindings")?
    } else {
        0
    }) + (if tables.contains("stock_finance_sessions") {
        query_u64(db, "SELECT count(*) FROM main.stock_finance_sessions")?
    } else {
        0
    });
    surfaces.push(ExternalSurfaceStatus {
        surface: "stock",
        disposition: if stock_count == 0 {
            ExternalDisposition::NotConfigured
        } else {
            ExternalDisposition::UnsupportedDisabled
        },
        configured_count: stock_count,
        pending_count: 0,
        execution_allowed: false,
    });

    if tables.contains("cli_summary_settings") {
        let auto_summary = query_u64(
            db,
            "SELECT count(*) FROM main.cli_summary_settings WHERE id = 1 AND connection_id IS NOT NULL",
        )?;
        surfaces.push(ExternalSurfaceStatus {
            surface: "cli_auto_summary",
            disposition: if auto_summary == 0 {
                ExternalDisposition::NotConfigured
            } else {
                ExternalDisposition::UnsupportedDisabled
            },
            configured_count: auto_summary,
            pending_count: 0,
            execution_allowed: false,
        });
    }

    // 7. Generic pending outbound / running tasks
    let mut pending_outbound = 0u64;
    if tables.contains("group_deliveries") {
        pending_outbound += query_u64(
            db,
            "SELECT count(*) FROM main.group_deliveries
             WHERE status IN ('running', 'cancelling', 'sending', 'executing', 'processing', 'in_flight', 'claimed')",
        )?;
    }
    if tables.contains("tasks") {
        pending_outbound += query_u64(
            db,
            "SELECT count(*) FROM main.tasks WHERE status IN ('queued', 'running', 'cancelling')",
        )?;
    }
    if tables.contains("task_runs") {
        pending_outbound += query_u64(
            db,
            "SELECT count(*) FROM main.task_runs WHERE status IN ('active', 'waiting') OR ended_at IS NULL",
        )?;
    }
    push_blocker(
        blockers,
        BlockerCode::PendingOutboundDeliveries,
        "outbound",
        pending_outbound,
    );

    Ok(apns_tokens)
}

fn classify_surface(
    surface: &'static str,
    configured: u64,
    pending: u64,
    exclusive: bool,
) -> ExternalSurfaceStatus {
    if pending > 0 {
        ExternalSurfaceStatus {
            surface,
            disposition: ExternalDisposition::BlockedPendingWork,
            configured_count: configured,
            pending_count: pending,
            execution_allowed: false,
        }
    } else if configured == 0 {
        ExternalSurfaceStatus {
            surface,
            disposition: ExternalDisposition::NotConfigured,
            configured_count: 0,
            pending_count: 0,
            execution_allowed: exclusive,
        }
    } else if exclusive {
        ExternalSurfaceStatus {
            surface,
            disposition: ExternalDisposition::ExclusiveReady,
            configured_count: configured,
            pending_count: 0,
            execution_allowed: true,
        }
    } else {
        ExternalSurfaceStatus {
            surface,
            disposition: ExternalDisposition::KeepDisabled,
            configured_count: configured,
            pending_count: 0,
            execution_allowed: false,
        }
    }
}

fn query_u64(db: &Connection, sql: &str) -> wire::Result<u64> {
    db.query_row(sql, [], |r| r.get::<_, u64>(0))
        .map_err(|_| Failure::Source)
}

fn table_columns(db: &Connection, table: &str) -> wire::Result<BTreeSet<String>> {
    let mut stmt = db
        .prepare("SELECT name FROM pragma_table_xinfo(?1, 'main')")
        .map_err(|_| Failure::Source)?;
    let cols = stmt
        .query_map([table], |r| r.get::<_, String>(0))
        .map_err(|_| Failure::Source)?
        .collect::<rusqlite::Result<BTreeSet<_>>>()
        .map_err(|_| Failure::Source)?;
    Ok(cols)
}

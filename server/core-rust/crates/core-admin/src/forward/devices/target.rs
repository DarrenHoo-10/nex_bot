//! Formal business PostgreSQL (`app_wid` / `edge_wid`) verification and
//! controlled short-transaction handoff quarantine under original PG leases,
//! `control.check_read` / `control.bind_writer`, and FORCE RLS.

use super::{
    AgentSessionAuthority, BlockerCode, DeviceSessionQuery, DigestBuilder, DrainEvidence,
    EdgeScope, ExternalDisposition, ExternalSurfaceStatus, HandoffBlocker, HandoffScope,
    QuarantinePolicy, QuarantineReport, RuntimeLease, SourceDeviceAudit, TargetSummary,
    push_blocker,
};
use crate::forward::wire::{self, Failure};
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone, Copy, Default)]
pub(super) struct AppReauthSnapshot {
    pub app_owner_projection_ready: bool,
    pub android_bound_devices: u64,
    pub devices_with_preserved_grants: u64,
    pub agent_sessions_needing_resync: u64,
}

async fn begin_scoped_read(
    pool: &PgPool,
    wid: Uuid,
    cut_id: Uuid,
    cut_epoch: i64,
    owner_boot: Uuid,
    allowed_purposes: &[&str],
) -> wire::Result<sqlx::Transaction<'static, sqlx::Postgres>> {
    let mut tx = pool.begin().await.map_err(map_pg_error)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(map_pg_error)?;
    let wid_str = wid.to_string();
    let bound: String = sqlx::query_scalar(
        "SELECT set_config('app.wid', $1, true),
                set_config('lock_timeout', '200ms', true),
                set_config('statement_timeout', '2s', true),
                set_config('idle_in_transaction_session_timeout', '2s', true)",
    )
    .bind(&wid_str)
    .fetch_one(&mut *tx)
    .await
    .map_err(map_pg_error)?;
    if bound != wid_str {
        return Err(Failure::Permission);
    }

    let purposes: Vec<String> = allowed_purposes.iter().map(|&s| s.to_owned()).collect();
    let ok_role: bool = sqlx::query_scalar(
        "SELECT session_user = current_user AND control.allowed($1, $2::text[])",
    )
    .bind(wid)
    .bind(&purposes)
    .fetch_one(&mut *tx)
    .await
    .map_err(map_pg_error)?;
    if !ok_role {
        return Err(Failure::Permission);
    }

    sqlx::query("SELECT control.check_read($1, $2, $3)")
        .bind(cut_id)
        .bind(cut_epoch)
        .bind(owner_boot)
        .execute(&mut *tx)
        .await
        .map_err(map_pg_error)?;

    Ok(tx)
}

pub(super) async fn verify_target_app(
    app_pool: &PgPool,
    scope: &HandoffScope,
    source: &SourceDeviceAudit,
    evidence: &DrainEvidence,
    blockers: &mut Vec<HandoffBlocker>,
    external_surfaces: &mut Vec<ExternalSurfaceStatus>,
) -> wire::Result<(TargetSummary, AppReauthSnapshot)> {
    let mut tx = begin_scoped_read(
        app_pool,
        scope.app_wid,
        scope.cut_id,
        scope.cut_epoch,
        scope.owner_boot,
        &["runtime", "shadow"],
    )
    .await?;

    let result = verify_target_app_on_conn(
        &mut tx,
        scope.app_wid,
        scope.at_ms,
        source,
        evidence,
        blockers,
        external_surfaces,
    )
    .await?;

    tx.commit().await.map_err(map_pg_error)?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn verify_target_app_on_conn(
    conn: &mut PgConnection,
    wid: Uuid,
    at_ms: i64,
    source: &SourceDeviceAudit,
    evidence: &DrainEvidence,
    blockers: &mut Vec<HandoffBlocker>,
    external_surfaces: &mut Vec<ExternalSurfaceStatus>,
) -> wire::Result<(TargetSummary, AppReauthSnapshot)> {
    let owner_ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM app.users u
            JOIN app.memberships m ON m.wid = u.wid AND m.user_id = u.id
            WHERE u.wid = $1 AND u.id = 'local-owner' AND u.status = 'active'
              AND m.workspace_id = 'personal' AND m.status = 'active'
        )",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    if !owner_ok {
        push_blocker(blockers, BlockerCode::OwnerIdentityMismatch, "app_owner", 1);
    }

    let mut summary = TargetSummary::default();
    let mut reauth = AppReauthSnapshot {
        app_owner_projection_ready: owner_ok,
        ..AppReauthSnapshot::default()
    };

    // 1. Verify app.devices parity + zero live connections before handoff.
    let pg_devices: Vec<(
        String,
        String,
        String,
        String,
        String,
        Option<i64>,
        i64,
        Option<String>,
        Option<String>,
        Option<Uuid>,
    )> = sqlx::query_as(
        "SELECT id, workspace_id, owner_user_id, platform, status, revoked_at, version,
                session_id, machine_id, connection
         FROM app.devices
         WHERE wid = $1
         ORDER BY id",
    )
    .bind(wid)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_pg_error)?;

    let mut dev_digest = DigestBuilder::new(b"nex.d3.devices.v1");
    let mut bound_device_ids = BTreeSet::new();
    for (id, ws, owner, platform, status, revoked_at, version, session_id, machine_id, conn_id) in
        pg_devices
    {
        if status == "bound" {
            summary.bound_devices += 1;
            bound_device_ids.insert(id.clone());
            if platform == "android" {
                reauth.android_bound_devices += 1;
            }
        }
        if conn_id.is_some() {
            summary.connected_devices += 1;
        }
        let ver_str = version.to_string();
        let rev_str = revoked_at.map(|v| v.to_string()).unwrap_or_default();
        dev_digest.record(&[
            &id,
            &ws,
            &owner,
            &platform,
            &status,
            &rev_str,
            &ver_str,
            session_id.as_deref().unwrap_or(""),
            machine_id.as_deref().unwrap_or(""),
        ]);
    }
    if summary.connected_devices > 0 {
        push_blocker(
            blockers,
            BlockerCode::TargetDevicesAlreadyConnected,
            "app.devices",
            summary.connected_devices,
        );
    }
    if dev_digest.finish()? != source.digests.devices {
        push_blocker(
            blockers,
            BlockerCode::DeviceParityMismatch,
            "app.devices",
            1,
        );
    }

    let pg_pending_enrollments: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.device_enrollments
         WHERE wid = $1 AND status IN ('pending', 'approved')",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::PendingDeviceEnrollments,
        "app.device_enrollments",
        pg_pending_enrollments.max(0) as u64,
    );

    let pg_dispatches: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app.device_dispatch WHERE wid = $1")
            .bind(wid)
            .fetch_one(&mut *conn)
            .await
            .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::TargetDispatchesPresent,
        "app.device_dispatch",
        pg_dispatches.max(0) as u64,
    );

    // 2. Verify app.device_credentials parity.
    let pg_creds: Vec<(
        String,
        String,
        String,
        i64,
        String,
        String,
        String,
        i64,
        i64,
    )> = sqlx::query_as(
        "SELECT id, device_id, family_id, generation, access_hash, refresh_hash, status,
                    issued_at, access_expires_at
             FROM app.device_credentials
             WHERE wid = $1
             ORDER BY id",
    )
    .bind(wid)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    let mut cred_digest = DigestBuilder::new(b"nex.d3.device_credentials.v1");
    for (id, device_id, family_id, generation, access_hash, refresh_hash, status, issued_at, exp) in
        pg_creds
    {
        if status == "active" {
            summary.active_credentials += 1;
        }
        let gen_str = generation.to_string();
        let iss_str = issued_at.to_string();
        let exp_str = exp.to_string();
        cred_digest.record(&[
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
    }
    if cred_digest.finish()? != source.digests.credentials {
        push_blocker(
            blockers,
            BlockerCode::CredentialParityMismatch,
            "app.device_credentials",
            1,
        );
    }

    // 3. Verify app.device_local_grants & app.device_grants parity.
    let pg_local_grants: Vec<(String, String, String, String, i64, String)> = sqlx::query_as(
        "SELECT device_id, local_grant_id, workspace_id, owner_user_id, policy_version, status
         FROM app.device_local_grants
         WHERE wid = $1
         ORDER BY device_id, local_grant_id",
    )
    .bind(wid)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    let mut lg_digest = DigestBuilder::new(b"nex.d3.device_local_grants.v1");
    let mut devices_with_grants = BTreeSet::new();
    for (device_id, local_grant_id, ws, owner, policy_version, status) in pg_local_grants {
        if status == "active" {
            summary.active_local_grants += 1;
            if bound_device_ids.contains(&device_id) {
                devices_with_grants.insert(device_id.clone());
            }
        }
        let ver_str = policy_version.to_string();
        lg_digest.record(&[&device_id, &local_grant_id, &ws, &owner, &ver_str, &status]);
    }
    reauth.devices_with_preserved_grants = devices_with_grants.len() as u64;
    if lg_digest.finish()? != source.digests.local_grants {
        push_blocker(
            blockers,
            BlockerCode::GrantParityMismatch,
            "app.device_local_grants",
            1,
        );
    }

    let pg_bot_grants: Vec<(
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
        String,
        i64,
        i64,
    )> = sqlx::query_as(
        "SELECT id, workspace_id, owner_user_id, bot_id, device_id, local_grant_id,
                local_policy_version, status, expires_at, version
         FROM app.device_grants
         WHERE wid = $1
         ORDER BY id",
    )
    .bind(wid)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    let mut bg_digest = DigestBuilder::new(b"nex.d3.device_grants.v1");
    for (id, ws, owner, bot_id, device_id, local_grant_id, lp_ver, status, exp, ver) in
        pg_bot_grants
    {
        if status == "active" {
            summary.active_bot_grants += 1;
        }
        let lp_str = lp_ver.to_string();
        let exp_str = exp.to_string();
        let ver_str = ver.to_string();
        bg_digest.record(&[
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
    if bg_digest.finish()? != source.digests.bot_grants {
        push_blocker(
            blockers,
            BlockerCode::GrantParityMismatch,
            "app.device_grants",
            1,
        );
    }

    // 4. Verify app.device_calls parity, zero live calls, all unknowns marked legacy_unknown,
    //    zero resource leases, zero pending device outbox entries.
    let pg_calls: Vec<(
        String,
        String,
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
        bool,
    )> = sqlx::query_as(
        "SELECT id, device_id, status, result_hash, received_at, wire_hash, legacy_unknown
         FROM app.device_calls
         WHERE wid = $1
         ORDER BY id",
    )
    .bind(wid)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    let mut call_digest = DigestBuilder::new(b"nex.d3.device_calls.v1");
    for (id, device_id, status, result_hash, received_at, wire_hash, legacy_unknown) in pg_calls {
        match status.as_str() {
            "queued" | "delivered" | "running" => {
                push_blocker(
                    blockers,
                    BlockerCode::ActiveDeviceCalls,
                    "app.device_calls",
                    1,
                );
            }
            "succeeded" | "failed" | "cancelled" => summary.terminal_device_calls += 1,
            "unknown" => {
                if legacy_unknown {
                    summary.legacy_unknown_device_calls += 1;
                } else {
                    push_blocker(
                        blockers,
                        BlockerCode::NonLegacyUnknownDeviceCalls,
                        "app.device_calls",
                        1,
                    );
                }
            }
            _ => push_blocker(
                blockers,
                BlockerCode::ActiveDeviceCalls,
                "app.device_calls",
                1,
            ),
        }
        let rec_str = received_at.map(|v| v.to_string()).unwrap_or_default();
        call_digest.record(&[
            &id,
            &device_id,
            &status,
            result_hash.as_deref().unwrap_or(""),
            &rec_str,
            wire_hash.as_deref().unwrap_or(""),
        ]);
    }
    if call_digest.finish()? != source.digests.device_calls {
        push_blocker(
            blockers,
            BlockerCode::CallLedgerParityMismatch,
            "app.device_calls",
            1,
        );
    }

    let pg_leases: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app.device_resource_leases WHERE wid = $1")
            .bind(wid)
            .fetch_one(&mut *conn)
            .await
            .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::ActiveDeviceResourceLeases,
        "app.device_resource_leases",
        pg_leases.max(0) as u64,
    );

    let pg_reviews: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.device_receipt_reviews WHERE wid = $1 AND decision IS NULL",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    summary.pending_receipt_reviews = pg_reviews.max(0) as u64;

    let pending_device_outbox: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.outbox
         WHERE wid = $1 AND kind LIKE 'device.%' AND state IN ('ready', 'claimed', 'sending', 'unknown')",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::PendingDeviceOutbox,
        "app.outbox",
        pending_device_outbox.max(0) as u64,
    );

    // 5. Verify NexAgent (`cli_agent_*`) receipt, session, workbench, abandoned
    //    start, supervision, and approval parity on PG.
    verify_pg_agent_parity(
        conn,
        wid,
        at_ms,
        source,
        &mut summary,
        &mut reauth,
        blockers,
    )
    .await?;

    // 6. Check PG-only external execution queues (OAuth flows, connector work,
    //    Feishu flows/parts/waiting, routines, WeCom, push/generic outbox,
    //    tasks, auto summaries, shared Feishu apps).
    verify_pg_external_queues(conn, wid, evidence, blockers, external_surfaces).await?;

    Ok((summary, reauth))
}

async fn verify_pg_agent_parity(
    conn: &mut PgConnection,
    wid: Uuid,
    at_ms: i64,
    source: &SourceDeviceAudit,
    summary: &mut TargetSummary,
    reauth: &mut AppReauthSnapshot,
    blockers: &mut Vec<HandoffBlocker>,
) -> wire::Result<()> {
    let sessions: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT key, device_id, engine, state FROM app.cli_agent_sessions WHERE wid = $1 ORDER BY key",
    )
    .bind(wid)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    let mut sess_digest = DigestBuilder::new(b"nex.d3.cli_agent_sessions.v1");
    for (key, device_id, engine, state) in sessions {
        summary.agent_sessions += 1;
        if matches!(state.as_str(), "running" | "waiting") {
            reauth.agent_sessions_needing_resync += 1;
        }
        sess_digest.record(&[&key, &device_id, &engine, &state]);
    }
    if sess_digest.finish()? != source.digests.agent_sessions {
        push_blocker(
            blockers,
            BlockerCode::AgentReceiptParityMismatch,
            "app.cli_agent_sessions",
            1,
        );
    }

    let pending_workbench_handoffs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.cli_agent_workbench
         WHERE wid = $1 AND deleted_at IS NULL
           AND pending_handoff_json IS NOT NULL
           AND length(btrim(pending_handoff_json)) > 0",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::AgentPendingHandoff,
        "app.cli_agent_workbench",
        pending_workbench_handoffs.max(0) as u64,
    );

    let unstopped_abandoned: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.cli_agent_abandoned_starts a
         LEFT JOIN app.devices d ON d.wid = a.wid AND d.id = a.device_id
         WHERE a.wid = $1
           AND (a.stopped = 0 OR a.session_key IS NULL)
           AND (a.device_id = '' OR d.status IN ('bound', 'enrolling'))",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::UnstoppedAbandonedStarts,
        "app.cli_agent_abandoned_starts",
        unstopped_abandoned.max(0) as u64,
    );

    let unsettled_supervision: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.cli_agent_supervision_actions
         WHERE wid = $1
           AND (status = 'pending'
                OR (status = 'sent' AND (reason = 'unknown' OR lower(substr(coalesce(reason, ''), 1, 7)) = 'triage:')))",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::AgentUnsettledSupervision,
        "app.cli_agent_supervision_actions",
        unsettled_supervision.max(0) as u64,
    );

    let ops: Vec<(String, String, Option<String>, String, String)> = sqlx::query_as(
        "SELECT id, device_id, session_key, op, status FROM app.cli_agent_ops WHERE wid = $1 ORDER BY id",
    )
    .bind(wid)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    let mut ops_digest = DigestBuilder::new(b"nex.d3.cli_agent_ops.v1");
    for (id, device_id, session_key, op, status) in ops {
        match status.as_str() {
            "succeeded" | "failed" => summary.agent_terminal_ops += 1,
            "unknown" => summary.agent_unknown_ops += 1,
            _ => push_blocker(
                blockers,
                BlockerCode::AgentUnsettledOps,
                "app.cli_agent_ops",
                1,
            ),
        }
        ops_digest.record(&[
            &id,
            &device_id,
            session_key.as_deref().unwrap_or(""),
            &op,
            &status,
        ]);
    }
    if ops_digest.finish()? != source.digests.agent_ops {
        push_blocker(
            blockers,
            BlockerCode::AgentReceiptParityMismatch,
            "app.cli_agent_ops",
            1,
        );
    }

    let send_reqs: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT request_id, fingerprint, outbox_id
         FROM app.cli_agent_send_requests
         WHERE wid = $1
         ORDER BY request_id",
    )
    .bind(wid)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    let mut req_digest = DigestBuilder::new(b"nex.d3.cli_agent_send_requests.v1");
    for (request_id, fingerprint, outbox_id) in send_reqs {
        summary.agent_send_receipts += 1;
        req_digest.record(&[
            &request_id,
            &fingerprint,
            outbox_id.as_deref().unwrap_or(""),
        ]);
    }
    if req_digest.finish()? != source.digests.agent_send_requests {
        push_blocker(
            blockers,
            BlockerCode::AgentReceiptParityMismatch,
            "app.cli_agent_send_requests",
            1,
        );
    }

    let approvals: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT id, session_key, status, expires_at
         FROM app.cli_agent_requests
         WHERE wid = $1
         ORDER BY id",
    )
    .bind(wid)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    let mut app_digest = DigestBuilder::new(b"nex.d3.cli_agent_requests.v1");
    for (id, session_key, status, expires_at) in approvals {
        if status == "pending" && expires_at > at_ms {
            summary.agent_pending_approvals += 1;
        }
        let exp_str = expires_at.to_string();
        app_digest.record(&[&id, &session_key, &status, &exp_str]);
    }
    if app_digest.finish()? != source.digests.agent_requests {
        push_blocker(
            blockers,
            BlockerCode::AgentReceiptParityMismatch,
            "app.cli_agent_requests",
            1,
        );
    }

    let pg_unsettled_outbox: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.cli_agent_outbox
         WHERE wid = $1 AND status IN ('pending', 'claimed', 'sent', 'uncertain')",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::AgentUnsettledOutbox,
        "app.cli_agent_outbox",
        pg_unsettled_outbox.max(0) as u64,
    );

    Ok(())
}

async fn verify_pg_external_queues(
    conn: &mut PgConnection,
    wid: Uuid,
    evidence: &DrainEvidence,
    blockers: &mut Vec<HandoffBlocker>,
    external_surfaces: &mut Vec<ExternalSurfaceStatus>,
) -> wire::Result<()> {
    let pending_oauth: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM app.connector_oauth WHERE wid = $1 AND status IN ('pending', 'exchanging'))
              + (SELECT count(*) FROM app.connector_work WHERE wid = $1 AND (result IS NULL OR result->>'unknown' = 'true'))
              + (SELECT count(*) FROM app.identity_callbacks WHERE wid = $1 AND pending)
              + (SELECT count(*) FROM app.outbox WHERE wid = $1 AND kind = 'connectors.work' AND state IN ('ready', 'claimed', 'sending', 'unknown'))",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::PendingOAuthOrConnectors,
        "connectors_oauth",
        pending_oauth.max(0) as u64,
    );
    if pending_oauth > 0 {
        mark_surface_blocked(external_surfaces, "connectors_oauth", pending_oauth as u64);
    }

    let pending_feishu_flows: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM app.feishu_flows WHERE wid = $1)
              + (SELECT count(*) FROM app.personal_feishu_messages
                 WHERE wid = $1
                   AND ((state IN ('pending', 'retry') AND payload IS NOT NULL)
                        OR (state = 'retry' AND payload IS NULL)
                        OR state NOT IN ('pending', 'retry', 'routed', 'ignored', 'failed', 'cancelled', 'social_sent')))
              + (SELECT count(*) FROM app.feishu_delivery_parts
                 WHERE wid = $1
                   AND (state IN ('pending', 'sending', 'unknown', 'needs_reconciliation')
                        OR (state = 'pending' AND first_post_at IS NOT NULL)))
              + (SELECT count(*) FROM app.feishu_reply_waiting WHERE wid = $1)",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::PendingPrivateFeishu,
        "app.feishu_flows",
        pending_feishu_flows.max(0) as u64,
    );
    if pending_feishu_flows > 0 {
        mark_surface_blocked(
            external_surfaces,
            "private_feishu",
            pending_feishu_flows as u64,
        );
    }

    let pending_routines_pg: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM app.routine_occurrences
                 WHERE wid = $1 AND status IN ('pending', 'running', 'retrying'))
              + (SELECT count(*) FROM app.routine_occurrence_attempts
                 WHERE wid = $1 AND status = 'running')",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::PendingRoutines,
        "app.routine_occurrences",
        pending_routines_pg.max(0) as u64,
    );
    if pending_routines_pg > 0 {
        mark_surface_blocked(external_surfaces, "routines", pending_routines_pg as u64);
    }

    let pending_wecom_pg: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM app.personal_wecom_messages
                 WHERE wid = $1 AND state = 'processing')
              + (SELECT count(*) FROM app.personal_wecom_outbound
                 WHERE wid = $1 AND state IN ('sending', 'retry', 'unknown'))",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::PendingWecom,
        "app.personal_wecom",
        pending_wecom_pg.max(0) as u64,
    );
    if pending_wecom_pg > 0 {
        mark_surface_blocked(external_surfaces, "wecom", pending_wecom_pg as u64);
    }

    let shared_feishu_apps: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app.feishu_shared_apps WHERE wid = $1")
            .bind(wid)
            .fetch_one(&mut *conn)
            .await
            .map_err(map_pg_error)?;
    if shared_feishu_apps > 0 {
        if let Some(surface) = external_surfaces
            .iter_mut()
            .find(|s| s.surface == "shared_feishu")
        {
            surface.configured_count = surface
                .configured_count
                .max(shared_feishu_apps.max(0) as u64);
            surface.disposition = ExternalDisposition::UnsupportedDisabled;
            surface.execution_allowed = false;
        } else {
            external_surfaces.push(ExternalSurfaceStatus {
                surface: "shared_feishu",
                disposition: ExternalDisposition::UnsupportedDisabled,
                configured_count: shared_feishu_apps as u64,
                pending_count: 0,
                execution_allowed: false,
            });
        }
    }

    let active_tasks_or_unknown_outbox: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM app.tasks
                 WHERE wid = $1 AND status IN ('queued', 'running', 'cancelling', 'needs_reconciliation'))
              + (SELECT count(*) FROM app.outbox
                 WHERE wid = $1 AND state = 'unknown'
                   AND kind NOT LIKE 'device.%' AND kind NOT IN ('push', 'connectors.work'))",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::TargetTasksOrDeliveriesActive,
        "app.tasks",
        active_tasks_or_unknown_outbox.max(0) as u64,
    );

    let pending_push: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.outbox
         WHERE wid = $1 AND kind = 'push' AND state IN ('ready', 'claimed', 'sending', 'unknown')",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::PendingOutboundDeliveries,
        "apns",
        pending_push.max(0) as u64,
    );
    if pending_push > 0 {
        mark_surface_blocked(external_surfaces, "apns", pending_push as u64);
    }

    let auto_summary_enabled: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.cli_summary_settings WHERE wid = $1 AND id = 1 AND connection_id IS NOT NULL",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    if auto_summary_enabled > 0 {
        push_blocker(
            blockers,
            BlockerCode::UnsupportedAutoSummaryEnabled,
            "cli_auto_summary",
            auto_summary_enabled as u64,
        );
    }

    // If a non-exclusive external surface is still enabled on PG, keep execution disallowed
    // until quarantine_external_executors disables it or exclusivity is verified.
    if !evidence.exclusivity().routines() {
        let enabled_routines: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.agent_routines WHERE wid = $1 AND enabled = 1 AND deleted_at IS NULL",
        )
        .bind(wid)
        .fetch_one(&mut *conn)
        .await
        .map_err(map_pg_error)?;
        if enabled_routines > 0 {
            push_blocker(
                blockers,
                BlockerCode::PendingRoutines,
                "routines_enabled_without_exclusivity",
                enabled_routines as u64,
            );
        }
    }
    if !evidence.exclusivity().wecom() {
        let live_wecom: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.personal_wecom_apps WHERE wid = $1 AND connection <> 'disabled'",
        )
        .bind(wid)
        .fetch_one(&mut *conn)
        .await
        .map_err(map_pg_error)?;
        if live_wecom > 0 {
            push_blocker(
                blockers,
                BlockerCode::PendingWecom,
                "wecom_enabled_without_exclusivity",
                live_wecom as u64,
            );
        }
    }
    if !evidence.exclusivity().private_feishu() {
        let live_feishu: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.personal_feishu_apps WHERE wid = $1 AND connection <> 'idle'",
        )
        .bind(wid)
        .fetch_one(&mut *conn)
        .await
        .map_err(map_pg_error)?;
        if live_feishu > 0 {
            push_blocker(
                blockers,
                BlockerCode::PendingPrivateFeishu,
                "private_feishu_active_without_exclusivity",
                live_feishu as u64,
            );
        }
    }
    if !evidence.exclusivity().connectors_oauth() {
        let live_monitors: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.personal_connector_monitors WHERE wid = $1 AND enabled = 1",
        )
        .bind(wid)
        .fetch_one(&mut *conn)
        .await
        .map_err(map_pg_error)?;
        if live_monitors > 0 {
            push_blocker(
                blockers,
                BlockerCode::PendingOAuthOrConnectors,
                "connector_monitors_enabled_without_exclusivity",
                live_monitors as u64,
            );
        }
    }

    let stock_active: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM app.stock_finance_bindings WHERE wid = $1)
              + (SELECT count(*) FROM app.stock_finance_sessions WHERE wid = $1)",
    )
    .bind(wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    if stock_active > 0 {
        for s in external_surfaces.iter_mut() {
            if s.surface == "stock" {
                s.disposition = ExternalDisposition::UnsupportedDisabled;
                s.execution_allowed = false;
            }
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn verify_target_edge(
    edge_pool: &PgPool,
    edge_scope: &EdgeScope,
    app_scope: &HandoffScope,
    source: &SourceDeviceAudit,
    evidence: &DrainEvidence,
    summary: &mut TargetSummary,
    blockers: &mut Vec<HandoffBlocker>,
    external_surfaces: &mut Vec<ExternalSurfaceStatus>,
) -> wire::Result<()> {
    let mut tx = begin_scoped_read(
        edge_pool,
        edge_scope.edge_wid,
        edge_scope.cut_id,
        edge_scope.cut_epoch,
        edge_scope.owner_boot,
        &["edge"],
    )
    .await?;

    let edge_wid = edge_scope.edge_wid;
    let identity_ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM control.identity
            WHERE wid = $1 AND issuer = $2 AND subject = $3
              AND target_wid = $4 AND revoked_at IS NULL
        )",
    )
    .bind(edge_wid)
    .bind(&app_scope.issuer)
    .bind(&source.verified_subject)
    .bind(app_scope.app_wid)
    .fetch_one(&mut *tx)
    .await
    .map_err(map_pg_error)?;
    if !identity_ok {
        push_blocker(
            blockers,
            BlockerCode::EdgeIdentityMissing,
            "control.identity",
            1,
        );
    }

    for cred in &source.routable_credentials {
        let route_ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM control.route r
                JOIN control.resource_route rr
                  ON rr.wid = r.wid AND rr.kind = r.kind AND rr.digest = r.digest
                WHERE r.wid = $1
                  AND r.kind = 'device'
                  AND r.digest = $2
                  AND r.target_wid = $3
                  AND r.target = 'W'
                  AND r.revoked_at IS NULL
                  AND r.expires_at > to_timestamp($5::double precision / 1000.0)
                  AND rr.principal = $4
            )",
        )
        .bind(edge_wid)
        .bind(&cred.access_hash)
        .bind(app_scope.app_wid)
        .bind(&cred.device_id)
        .bind(app_scope.at_ms)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_pg_error)?;
        if route_ok {
            summary.edge_routed_devices += 1;
        } else {
            push_blocker(
                blockers,
                BlockerCode::EdgeDeviceRouteMissing,
                "control.route",
                1,
            );
        }

        let stale_legacy: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM control.route
                WHERE wid = $1 AND kind = 'device' AND digest = $2
                  AND target = 'N' AND revoked_at IS NULL
            )",
        )
        .bind(edge_wid)
        .bind(&cred.access_hash)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_pg_error)?;
        if stale_legacy {
            summary.edge_stale_legacy_routes += 1;
            push_blocker(
                blockers,
                BlockerCode::EdgeLegacyRouteStillActive,
                "control.route",
                1,
            );
        }
    }

    if evidence.exclusivity().apns() && !source.apns_token_hashes.is_empty() {
        let mut missing_push = 0u64;
        for token_hash in &source.apns_token_hashes {
            let owned: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                    SELECT 1 FROM control.push_owner
                    WHERE wid = $1 AND digest = $2 AND target_wid = $3
                )",
            )
            .bind(edge_wid)
            .bind(token_hash)
            .bind(app_scope.app_wid)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_pg_error)?;
            if !owned {
                missing_push += 1;
            }
        }
        if missing_push > 0 {
            push_blocker(
                blockers,
                BlockerCode::EdgePushOwnerMissing,
                "control.push_owner",
                missing_push,
            );
            mark_surface_blocked(external_surfaces, "apns", missing_push);
        }
    }

    tx.commit().await.map_err(map_pg_error)?;
    Ok(())
}

pub(super) async fn quarantine_external_executors(
    runtime_pool: &PgPool,
    lease: &RuntimeLease,
    policy: &QuarantinePolicy,
) -> wire::Result<QuarantineReport> {
    let mut tx = runtime_pool.begin().await.map_err(map_pg_error)?;
    let wid_str = lease.app_wid.to_string();
    let bound: String = sqlx::query_scalar(
        "SELECT set_config('app.wid', $1, true),
                set_config('lock_timeout', '200ms', true),
                set_config('statement_timeout', '2s', true),
                set_config('idle_in_transaction_session_timeout', '2s', true),
                set_config('transaction_timeout', '5s', true)",
    )
    .bind(&wid_str)
    .fetch_one(&mut *tx)
    .await
    .map_err(map_pg_error)?;
    if bound != wid_str {
        return Err(Failure::Permission);
    }

    let ok_role: bool = sqlx::query_scalar(
        "SELECT session_user = current_user AND control.allowed($1, ARRAY['runtime'])",
    )
    .bind(lease.app_wid)
    .fetch_one(&mut *tx)
    .await
    .map_err(map_pg_error)?;
    if !ok_role {
        return Err(Failure::Permission);
    }

    sqlx::query("SELECT control.bind_writer($1, $2, $3, $4)")
        .bind(lease.cut_id)
        .bind(lease.cut_epoch)
        .bind(lease.owner_boot)
        .bind(lease.owner_epoch)
        .execute(&mut *tx)
        .await
        .map_err(map_pg_error)?;

    let mut report = QuarantineReport::default();

    if policy.clear_device_connections {
        report.cleared_device_connections = sqlx::query(
            "UPDATE app.devices SET connection = NULL
             WHERE wid = $1 AND connection IS NOT NULL",
        )
        .bind(lease.app_wid)
        .execute(&mut *tx)
        .await
        .map_err(map_pg_error)?
        .rows_affected();
    }

    if policy.disable_routines {
        report.disabled_routines = sqlx::query(
            "UPDATE app.agent_routines SET enabled = 0, version = version + 1
             WHERE wid = $1 AND enabled = 1 AND deleted_at IS NULL",
        )
        .bind(lease.app_wid)
        .execute(&mut *tx)
        .await
        .map_err(map_pg_error)?
        .rows_affected();
    }

    if policy.disable_private_feishu {
        report.idled_private_feishu_apps = sqlx::query(
            "UPDATE app.personal_feishu_apps SET connection = 'idle'
             WHERE wid = $1 AND connection <> 'idle'",
        )
        .bind(lease.app_wid)
        .execute(&mut *tx)
        .await
        .map_err(map_pg_error)?
        .rows_affected();
    }

    if policy.disable_wecom {
        report.disabled_wecom_apps = sqlx::query(
            "UPDATE app.personal_wecom_apps SET connection = 'disabled'
             WHERE wid = $1 AND connection <> 'disabled'",
        )
        .bind(lease.app_wid)
        .execute(&mut *tx)
        .await
        .map_err(map_pg_error)?
        .rows_affected();
    }

    if policy.disable_connector_monitors {
        report.disabled_connector_monitors = sqlx::query(
            "UPDATE app.personal_connector_monitors SET enabled = 0, version = version + 1
             WHERE wid = $1 AND enabled = 1",
        )
        .bind(lease.app_wid)
        .execute(&mut *tx)
        .await
        .map_err(map_pg_error)?
        .rows_affected();
    }

    // Per contract: automatic CLI session summary is never re-enabled.
    report.disabled_cli_summaries = sqlx::query(
        "UPDATE app.cli_summary_settings
         SET connection_id = NULL, model = NULL, version = version + 1
         WHERE wid = $1 AND id = 1 AND connection_id IS NOT NULL",
    )
    .bind(lease.app_wid)
    .execute(&mut *tx)
    .await
    .map_err(map_pg_error)?
    .rows_affected();

    // Re-validate lease ownership right before COMMIT.
    sqlx::query("SELECT control.validate($1, $2, $3, $4)")
        .bind(lease.cut_id)
        .bind(lease.cut_epoch)
        .bind(lease.owner_boot)
        .bind(lease.owner_epoch)
        .execute(&mut *tx)
        .await
        .map_err(map_pg_error)?;

    tx.commit().await.map_err(map_pg_error)?;
    Ok(report)
}

pub(super) async fn verify_agent_session_authority(
    app_pool: &PgPool,
    scope: &HandoffScope,
    query: &DeviceSessionQuery,
) -> wire::Result<AgentSessionAuthority> {
    let mut tx = begin_scoped_read(
        app_pool,
        scope.app_wid,
        scope.cut_id,
        scope.cut_epoch,
        scope.owner_boot,
        &["runtime", "shadow"],
    )
    .await?;

    let wid = scope.app_wid;
    let mut out = AgentSessionAuthority::default();

    let device_row: Option<(String, Option<Uuid>, String, Option<String>)> = sqlx::query_as(
        "SELECT status, connection, platform, session_id
         FROM app.devices
         WHERE wid = $1 AND id = $2
           AND workspace_id = 'personal' AND owner_user_id = 'local-owner'
           AND revoked_at IS NULL",
    )
    .bind(wid)
    .bind(&query.device_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(map_pg_error)?;

    let Some((status, conn, platform, session_id)) = device_row else {
        tx.commit().await.map_err(map_pg_error)?;
        return Ok(out);
    };
    out.device_bound = status == "bound";
    out.connection_matches = conn == Some(query.connection);

    let phone = platform == "android";
    let cred_ok: bool = if phone {
        let Some(sid) = session_id else {
            tx.commit().await.map_err(map_pg_error)?;
            return Ok(out);
        };
        sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM app.device_credentials c
                JOIN app.user_sessions s ON s.wid = c.wid AND s.id = $5
                WHERE c.wid = $1 AND c.device_id = $2 AND c.id = $3 AND c.generation = $4
                  AND c.status IN ('active', 'rotated')
                  AND s.workspace_id = 'personal' AND s.user_id = 'local-owner'
                  AND s.revoked_at IS NULL AND s.expires_at > $6
            )",
        )
        .bind(wid)
        .bind(&query.device_id)
        .bind(&query.credential_id)
        .bind(query.credential_generation)
        .bind(sid)
        .bind(query.at_ms)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_pg_error)?
    } else {
        sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM app.device_credentials
                WHERE wid = $1 AND device_id = $2 AND id = $3 AND generation = $4
                  AND status = 'active' AND access_expires_at > $5
            )",
        )
        .bind(wid)
        .bind(&query.device_id)
        .bind(&query.credential_id)
        .bind(query.credential_generation)
        .bind(query.at_ms)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_pg_error)?
    };
    out.credential_active = cred_ok;

    if let Some(session_key) = query.session_key.as_deref() {
        let state: Option<String> = sqlx::query_scalar(
            "SELECT state FROM app.cli_agent_sessions
             WHERE wid = $1 AND key = $2 AND device_id = $3",
        )
        .bind(wid)
        .bind(session_key)
        .bind(&query.device_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_pg_error)?;

        if let Some(s) = state {
            out.session_exists = true;
            out.session_needs_resync = matches!(s.as_str(), "running" | "waiting");

            let (term_ops, unk_ops): (i64, i64) = sqlx::query_as(
                "SELECT count(*) FILTER (WHERE status IN ('succeeded', 'failed')),
                        count(*) FILTER (WHERE status = 'unknown')
                 FROM app.cli_agent_ops
                 WHERE wid = $1 AND device_id = $2 AND session_key = $3",
            )
            .bind(wid)
            .bind(&query.device_id)
            .bind(session_key)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_pg_error)?;
            out.terminal_ops = term_ops.max(0) as u64;
            out.unknown_ops = unk_ops.max(0) as u64;

            let send_receipts: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.cli_agent_outbox
                 WHERE wid = $1 AND session_key = $2 AND status IN ('confirmed', 'failed', 'withdrawn')",
            )
            .bind(wid)
            .bind(session_key)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_pg_error)?;
            out.send_receipts = send_receipts.max(0) as u64;

            let unsettled: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.cli_agent_outbox
                 WHERE wid = $1 AND session_key = $2 AND status IN ('pending', 'claimed', 'sent', 'uncertain')",
            )
            .bind(wid)
            .bind(session_key)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_pg_error)?;
            out.unsettled_outbox = unsettled.max(0) as u64;

            let pending_approvals: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.cli_agent_requests
                 WHERE wid = $1 AND session_key = $2 AND status = 'pending' AND expires_at > $3",
            )
            .bind(wid)
            .bind(session_key)
            .bind(query.at_ms)
            .fetch_one(&mut *tx)
            .await
            .map_err(map_pg_error)?;
            out.pending_approvals = pending_approvals.max(0) as u64;
        }
    }

    let base_ok = out.device_bound && out.credential_active;
    out.can_list_and_query = base_ok && (query.session_key.is_none() || out.session_exists);
    out.can_send_or_approve =
        out.can_list_and_query && out.connection_matches && out.unsettled_outbox == 0;

    tx.commit().await.map_err(map_pg_error)?;
    Ok(out)
}

pub(super) fn mark_surface_blocked(
    surfaces: &mut [ExternalSurfaceStatus],
    name: &str,
    extra_pending: u64,
) {
    for surface in surfaces {
        if surface.surface == name {
            surface.pending_count = surface.pending_count.saturating_add(extra_pending);
            surface.disposition = ExternalDisposition::BlockedPendingWork;
            surface.execution_allowed = false;
        }
    }
}

pub(super) fn map_pg_error(error: sqlx::Error) -> Failure {
    if matches!(error, sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed) {
        return Failure::Busy;
    }
    match error.as_database_error().and_then(|e| e.code()).as_deref() {
        Some("42501" | "28000" | "28P01") => Failure::Permission,
        Some("P7001") => Failure::Binding,
        Some("23505" | "23503" | "23514") => Failure::Conflict,
        Some("55P03" | "40P01" | "40001" | "57014" | "25P03" | "25P04") => Failure::Busy,
        Some("42P01" | "42703" | "42883") => Failure::Schema,
        _ => Failure::Storage,
    }
}

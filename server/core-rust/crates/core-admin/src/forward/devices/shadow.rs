//! Dual-`SHADOW` formal business PostgreSQL read-only reconciliation and
//! takeover readiness engine.
//!
//! Why a strictly verified read-only controller transaction is required for `G`
//! (`business_edge_wid`) alongside the preferred `shadow` role for `W`
//! (`business_app_wid`):
//! - In `0004_authority_guards.sql`, `control.check_read` only permits `edge`
//!   when `phase = 'RUST_ACTIVE' AND owner_boot = b AND valid_lease(...)`.
//! - In `0005_control_and_import.sql` and `0200_identity.sql`, `control.protect_shared`
//!   restricts `control.identity`, `control.route`, `control.resource_route`,
//!   `control.push_owner`, `control.identity_provider`, `control.external_identities`,
//!   `control.users`, `control.workspaces`, `control.memberships`, and
//!   `control.feishu_router_inbox` to `ARRAY['edge', 'import']`, and
//!   `site/setup/grants.sql` provisions `shadow` only on `W`, never on `G`.
//! - Expanding privileges on `shadow`, `runtime`, or `edge` is forbidden.
//! - Therefore, we verify `W` (`app.*`) via the unprivileged `NOBYPASSRLS`
//!   `shadow` role (`control.allowed(app_wid, ARRAY['shadow'])` +
//!   `control.check_read(cut_id, cut_epoch, Uuid::nil())` + FORCE RLS) whenever
//!   `app_shadow_pool` is provided, and verify the dedicated business database,
//!   dual-`SHADOW` authorities, zero leases/owners, dual `sealed` batches, and
//!   all `G` routing/re-auth invariants inside a single
//!   `REPEATABLE READ, READ ONLY` transaction authenticated by
//!   `crate::import::commands::verify_control_role` (strictly ZERO DML).

use super::{
    BlockerCode, ExternalSurfaceStatus, HandoffBlocker, ReauthReadinessSummary,
    ShadowControlSummary, ShadowReadinessRequest, SourceDeviceAudit, TargetSummary,
    is_forbidden_business_database, push_blocker,
    target::{AppReauthSnapshot, map_pg_error, mark_surface_blocked, verify_target_app_on_conn},
};
use crate::forward::wire::{self, Failure};
use sqlx::{PgConnection, PgPool};
use std::collections::BTreeSet;
use uuid::Uuid;

pub(super) struct ShadowVerificationOutcome {
    pub target: TargetSummary,
    pub shadow_control: ShadowControlSummary,
    pub reauth_readiness: ReauthReadinessSummary,
}

const FORBIDDEN_RESIDUE_TABLES: &[&str] = &[
    "control.forward_pin",
    "control.forward_stream",
    "control.forward_block",
    "control.forward_receipt",
    "control.signup_slot",
];

async fn table_has_rows(conn: &mut PgConnection, qualified: &str) -> wire::Result<bool> {
    let exists: bool = sqlx::query_scalar("SELECT pg_catalog.to_regclass($1) IS NOT NULL")
        .bind(qualified)
        .fetch_one(&mut *conn)
        .await
        .map_err(map_pg_error)?;
    if !exists {
        return Ok(false);
    }
    let sql = format!("SELECT EXISTS(SELECT 1 FROM {qualified})");
    sqlx::query_scalar::<_, bool>(&sql)
        .fetch_one(&mut *conn)
        .await
        .map_err(map_pg_error)
}

pub(super) async fn verify_shadow_target(
    control_pool: &PgPool,
    app_shadow_pool: Option<&PgPool>,
    request: &ShadowReadinessRequest,
    source: &SourceDeviceAudit,
    blockers: &mut Vec<HandoffBlocker>,
    external_surfaces: &mut Vec<ExternalSurfaceStatus>,
) -> wire::Result<ShadowVerificationOutcome> {
    let binding = &request.binding;
    let edge_wid = binding.business_edge_wid;
    let app_wid = binding.business_app_wid;
    let cut_id = binding.cut_id();
    let cut_epoch = binding.cut_epoch();
    let at_ms = request.frozen.frozen_at_ms;

    // 1. Open strictly READ ONLY REPEATABLE READ inventory transaction on the
    //    verified controller login (zero DML; zero privilege expansion).
    let mut tx = control_pool.begin().await.map_err(map_pg_error)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(map_pg_error)?;
    sqlx::query(
        "SELECT set_config('lock_timeout', '200ms', true),
                set_config('statement_timeout', '2s', true),
                set_config('idle_in_transaction_session_timeout', '2s', true)",
    )
    .execute(&mut *tx)
    .await
    .map_err(map_pg_error)?;

    crate::import::commands::verify_control_role(&mut *tx)
        .await
        .map_err(|_| Failure::Permission)?;

    // Only enabled after verify_control_role proves the exact isolated
    // read-only controller role, inside a kernel-enforced READ ONLY tx.
    sqlx::query("SET LOCAL row_security = off")
        .execute(&mut *tx)
        .await
        .map_err(map_pg_error)?;

    let mut shadow_control = ShadowControlSummary {
        controller_role_verified: true,
        ..ShadowControlSummary::default()
    };

    // 2. Verify dedicated formal business database (never shadow/canary/signup).
    let (system_id, db_oid, dbname): (i64, i64, String) = sqlx::query_as(
        "SELECT system_identifier, oid::bigint, current_database()::text
         FROM pg_catalog.pg_control_system(), pg_catalog.pg_database
         WHERE datname = current_database()",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(map_pg_error)?;

    if system_id != request.target_db.pg_system_id
        || db_oid != request.target_db.database_oid
        || dbname != request.target_db.database
        || db_oid == request.target_db.shadow_database_oid
        || is_forbidden_business_database(&dbname)
    {
        return Err(Failure::Binding);
    }

    for &forbidden in FORBIDDEN_RESIDUE_TABLES {
        if table_has_rows(&mut tx, forbidden).await? {
            return Err(Failure::Conflict);
        }
    }

    crate::import::commands::check_forward_registry(
        &mut tx,
        edge_wid,
        app_wid,
        binding.workspace_key(),
        true,
    )
    .await
    .map_err(|_| Failure::Integrity)?;
    let shadow_wid_present: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM control.workspace WHERE wid = $1)
             OR EXISTS(SELECT 1 FROM control.authority WHERE wid = $1)
             OR EXISTS(SELECT 1 FROM control.principal WHERE wid = $1)",
    )
    .bind(binding.shadow_wid())
    .fetch_one(&mut *tx)
    .await
    .map_err(map_pg_error)?;
    if shadow_wid_present {
        return Err(Failure::Binding);
    }

    // 3. Verify exact 2 active workspaces (edge + target workspace_key) sharing
    //    the same non-empty public_core_id.
    let workspaces: Vec<(Uuid, String, String, String)> = sqlx::query_as(
        "SELECT wid, legacy_key, public_core_id, status
         FROM control.workspace
         ORDER BY wid",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(map_pg_error)?;
    if workspaces.len() != 2 {
        return Err(Failure::Binding);
    }
    let mut edge_core_id: Option<String> = None;
    let mut app_core_id: Option<String> = None;
    for (wid, legacy_key, public_core_id, status) in workspaces {
        if status != "active" || public_core_id.is_empty() {
            return Err(Failure::Binding);
        }
        if wid == edge_wid && legacy_key == "edge" {
            edge_core_id = Some(public_core_id);
        } else if wid == app_wid && legacy_key == binding.workspace_key() {
            app_core_id = Some(public_core_id);
        } else {
            return Err(Failure::Binding);
        }
    }
    if edge_core_id.is_none() || edge_core_id != app_core_id {
        return Err(Failure::Binding);
    }
    shadow_control.dedicated_business_db_verified = true;

    // 4. Verify BOTH control.authority rows are SHADOW, same (cut_id, cut_epoch),
    //    epoch = 0, first_write_at IS NULL, owner_boot IS NULL, and ZERO leases.
    let authorities: Vec<(Uuid, String, i64, bool, Uuid, i64, bool)> = sqlx::query_as(
        "SELECT wid, phase, epoch, owner_boot IS NOT NULL, cut_id, cut_epoch,
                first_write_at IS NOT NULL
         FROM control.authority
         ORDER BY wid",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(map_pg_error)?;

    let mut cut_ok = authorities.len() == 2;
    let mut zero_owner_ok = authorities.len() == 2;
    let mut seen_edge = false;
    let mut seen_app = false;
    for (wid, phase, epoch, has_owner_boot, row_cut_id, row_cut_epoch, has_first_write) in
        authorities
    {
        if wid == edge_wid {
            seen_edge = true;
            if phase == "SHADOW" {
                shadow_control.edge_authority_shadow = true;
            } else {
                push_blocker(
                    blockers,
                    BlockerCode::AuthorityNotShadow,
                    "edge_authority",
                    1,
                );
            }
        } else if wid == app_wid {
            seen_app = true;
            if phase == "SHADOW" {
                shadow_control.app_authority_shadow = true;
            } else {
                push_blocker(
                    blockers,
                    BlockerCode::AuthorityNotShadow,
                    "app_authority",
                    1,
                );
            }
        } else {
            return Err(Failure::Binding);
        }

        if row_cut_id != cut_id || row_cut_epoch != cut_epoch {
            cut_ok = false;
            push_blocker(
                blockers,
                BlockerCode::AuthorityCutMismatch,
                "control.authority",
                1,
            );
        }
        if epoch != 0 || has_owner_boot || has_first_write {
            zero_owner_ok = false;
            push_blocker(
                blockers,
                BlockerCode::AuthorityAlreadyActiveOrWritten,
                "control.authority",
                1,
            );
        }
    }
    if !seen_edge || !seen_app {
        return Err(Failure::Binding);
    }

    let lease_count: i64 = sqlx::query_scalar("SELECT count(*) FROM control.lease")
        .fetch_one(&mut *tx)
        .await
        .map_err(map_pg_error)?;
    if lease_count > 0 {
        zero_owner_ok = false;
        push_blocker(
            blockers,
            BlockerCode::ActiveOrStaleLeasePresent,
            "control.lease",
            lease_count as u64,
        );
    }
    shadow_control.cut_and_epoch_matched = cut_ok;
    shadow_control.zero_leases_and_owners = zero_owner_ok;

    // 5. Verify required principals exist and no foreign wid principal exists.
    let principals: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT wid, purpose FROM control.principal")
            .fetch_all(&mut *tx)
            .await
            .map_err(map_pg_error)?;
    let mut has_edge_role = false;
    let mut has_runtime_role = false;
    let mut has_shadow_role = false;
    for (wid, purpose) in principals {
        if wid != edge_wid && wid != app_wid {
            return Err(Failure::Binding);
        }
        if wid == edge_wid && purpose == "edge" {
            has_edge_role = true;
        }
        if wid == app_wid && purpose == "runtime" {
            has_runtime_role = true;
        }
        if wid == app_wid && purpose == "shadow" {
            has_shadow_role = true;
        }
    }
    if has_edge_role && has_runtime_role && has_shadow_role {
        shadow_control.required_principals_present = true;
    } else {
        push_blocker(
            blockers,
            BlockerCode::RequiredPrincipalMissing,
            "control.principal",
            u64::from(!has_edge_role) + u64::from(!has_runtime_role) + u64::from(!has_shadow_role),
        );
    }

    // 6. Verify BOTH edge_wid and app_wid have exact sealed import_batch rows
    //    matching (cut_id, cut_epoch) and BusinessSealReceipt (zero loading/prior).
    let batches: Vec<(Uuid, Uuid, String, String, Uuid, i64)> = sqlx::query_as(
        "SELECT wid, batch_id, state, encode(snapshot, 'hex'), cut_id, cut_epoch
         FROM control.import_batch
         ORDER BY wid, batch_id",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(map_pg_error)?;

    let mut edge_sealed_count = 0u64;
    let mut app_sealed_count = 0u64;
    let mut bad_batches = 0u64;
    for (wid, batch_id, state, snapshot_hex, row_cut_id, row_cut_epoch) in batches {
        let valid_cut = row_cut_id == cut_id && row_cut_epoch == cut_epoch;
        let valid_state = state == "sealed" && !batch_id.is_nil();
        let valid_snap = (wid == edge_wid
            && batch_id == request.gateway_batch
            && snapshot_hex == request.gateway_source_hash)
            || (wid == app_wid
                && batch_id == request.seal.sealed_batch_id
                && snapshot_hex == request.workspace_prepared_hash);
        if !valid_cut || !valid_state || !valid_snap {
            bad_batches += 1;
            continue;
        }
        if wid == edge_wid {
            edge_sealed_count += 1;
        } else if wid == app_wid {
            if batch_id == request.seal.sealed_batch_id {
                app_sealed_count += 1;
            } else {
                bad_batches += 1;
            }
        } else {
            bad_batches += 1;
        }
    }
    shadow_control.edge_batch_sealed = edge_sealed_count == 1 && bad_batches == 0;
    shadow_control.app_batch_sealed = app_sealed_count == 1 && bad_batches == 0;
    if !shadow_control.edge_batch_sealed || !shadow_control.app_batch_sealed {
        push_blocker(
            blockers,
            BlockerCode::ImportBatchNotSealed,
            "control.import_batch",
            bad_batches + u64::from(edge_sealed_count != 1) + u64::from(app_sealed_count != 1),
        );
    }

    // 7. Verify G (edge_wid) identity, re-authentication provider preconditions,
    //    device routes, zero legacy 'N' routes, zero shared Feishu, and APNs.
    let (
        edge_identity_provider_ready,
        edge_identity_route_ready,
        edge_routed_devices,
        edge_stale_legacy_routes,
    ) = verify_edge_in_controller_tx(
        &mut tx,
        edge_wid,
        app_wid,
        &request.issuer,
        at_ms,
        source,
        &request.evidence,
        blockers,
        external_surfaces,
    )
    .await?;

    // 8. Verify W (app_wid) parity, zero active executors, and NexAgent
    //    recovery preconditions. Strongly prefer the unprivileged NOBYPASSRLS
    //    `shadow` role when supplied; only fall back to the controller READ ONLY
    //    tx when no shadow pool is passed or when authority is not yet SHADOW
    //    (in which case AuthorityNotShadow is already recorded above).
    let (mut target_summary, app_reauth) = if let Some(shadow_pool) = app_shadow_pool {
        if shadow_control.app_authority_shadow && shadow_control.cut_and_epoch_matched {
            tx.commit().await.map_err(map_pg_error)?;
            let res = verify_app_via_shadow_role(
                shadow_pool,
                request,
                source,
                blockers,
                external_surfaces,
            )
            .await?;
            shadow_control.app_verified_via_shadow_role = true;
            res
        } else {
            let res = verify_target_app_on_conn(
                &mut tx,
                app_wid,
                at_ms,
                source,
                &request.evidence,
                blockers,
                external_surfaces,
            )
            .await?;
            tx.commit().await.map_err(map_pg_error)?;
            // Still validate that shadow_pool is an unprivileged shadow login
            // pinned to this exact business DB before reporting SHADOW blockers.
            verify_shadow_pool_identity(shadow_pool, request).await?;
            res
        }
    } else {
        let res = verify_target_app_on_conn(
            &mut tx,
            app_wid,
            at_ms,
            source,
            &request.evidence,
            blockers,
            external_surfaces,
        )
        .await?;
        tx.commit().await.map_err(map_pg_error)?;
        res
    };

    target_summary.edge_routed_devices = edge_routed_devices;
    target_summary.edge_stale_legacy_routes = edge_stale_legacy_routes;

    let bound_devices_offline = target_summary
        .bound_devices
        .saturating_sub(target_summary.connected_devices);

    let reauth_readiness = ReauthReadinessSummary {
        edge_identity_provider_ready,
        edge_identity_route_ready,
        app_owner_projection_ready: app_reauth.app_owner_projection_ready,
        bound_devices_offline,
        android_devices_requiring_reauth: app_reauth.android_bound_devices,
        devices_with_preserved_grants: app_reauth.devices_with_preserved_grants,
        recoverable_agent_sessions: target_summary.agent_sessions,
        agent_sessions_needing_resync: app_reauth.agent_sessions_needing_resync,
        preserved_send_receipts: target_summary.agent_send_receipts,
        preserved_terminal_ops: target_summary.agent_terminal_ops,
        query_only_unknown_device_calls: target_summary.legacy_unknown_device_calls,
        query_only_unknown_agent_ops: target_summary.agent_unknown_ops,
        pending_approvals: target_summary.agent_pending_approvals,
        legacy_unmarked_token_probe_forbidden: true,
    };

    Ok(ShadowVerificationOutcome {
        target: target_summary,
        shadow_control,
        reauth_readiness,
    })
}

#[allow(clippy::too_many_arguments)]
async fn verify_edge_in_controller_tx(
    conn: &mut PgConnection,
    edge_wid: Uuid,
    app_wid: Uuid,
    issuer: &str,
    at_ms: i64,
    source: &SourceDeviceAudit,
    evidence: &super::DrainEvidence,
    blockers: &mut Vec<HandoffBlocker>,
    external_surfaces: &mut Vec<ExternalSurfaceStatus>,
) -> wire::Result<(bool, bool, u64, u64)> {
    // 1. Verify exact single-account control.identity route (issuer, subject) -> app_wid.
    let identity_ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM control.identity
            WHERE wid = $1 AND issuer = $2 AND subject = $3
              AND target_wid = $4 AND revoked_at IS NULL
        )",
    )
    .bind(edge_wid)
    .bind(issuer)
    .bind(&source.verified_subject)
    .bind(app_wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;

    let foreign_identities: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM control.identity
         WHERE wid = $1 AND revoked_at IS NULL
           AND NOT (issuer = $2 AND subject = $3 AND target_wid = $4)",
    )
    .bind(edge_wid)
    .bind(issuer)
    .bind(&source.verified_subject)
    .bind(app_wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;

    let edge_identity_route_ready = identity_ok && foreign_identities == 0;
    if !edge_identity_route_ready {
        push_blocker(
            blockers,
            BlockerCode::EdgeIdentityMissing,
            "control.identity",
            u64::from(!identity_ok) + foreign_identities.max(0) as u64,
        );
    }

    // 2. Verify G re-authentication preconditions so old devices / users can
    //    re-login via the original user center without probing legacy tokens.
    let edge_identity_provider_ready: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1
            FROM control.identity_provider p
            JOIN control.external_identities e
              ON e.wid = p.wid AND e.id = p.external_identity_id
            JOIN control.users u
              ON u.wid = e.wid AND u.id = e.user_id
            JOIN control.workspaces w
              ON w.wid = e.wid AND w.owner_user_id = e.user_id
            JOIN control.memberships m
              ON m.wid = w.wid AND m.workspace_id = w.id AND m.user_id = e.user_id
            WHERE p.wid = $1
              AND p.id = 1
              AND p.type = 'nex-user'
              AND p.connected = true
              AND p.base_url = $2
              AND e.issuer = $2
              AND e.subject = $3
              AND e.status = 'active'
              AND e.revoked_at IS NULL
              AND u.id = 'local-owner'
              AND u.status = 'active'
              AND w.id = 'personal'
              AND w.status = 'active'
              AND m.status = 'active'
              AND NOT EXISTS(
                SELECT 1 FROM control.deleted_subjects ds
                WHERE ds.wid = p.wid AND ds.issuer = e.issuer AND ds.subject = e.subject
              )
        )",
    )
    .bind(edge_wid)
    .bind(issuer)
    .bind(&source.verified_subject)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    if !edge_identity_provider_ready {
        push_blocker(
            blockers,
            BlockerCode::ReauthIdentityNotReady,
            "control.identity_provider",
            1,
        );
    }

    // 3. Zero unsettled identity effects on G.
    let pending_identity_effects: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM control.identity_effect
         WHERE wid = $1 AND state IN ('ready', 'sending', 'unknown')",
    )
    .bind(edge_wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::PendingEdgeIdentityEffects,
        "control.identity_effect",
        pending_identity_effects.max(0) as u64,
    );

    // 4. Zero active legacy 'N' routes or legacy_session entries on G.
    let stale_legacy_routes: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM control.route
                 WHERE wid = $1 AND target = 'N' AND revoked_at IS NULL)
              + (SELECT count(*) FROM control.legacy_session WHERE wid = $1)",
    )
    .bind(edge_wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    let stale_legacy_u64 = stale_legacy_routes.max(0) as u64;
    push_blocker(
        blockers,
        BlockerCode::EdgeLegacyRouteStillActive,
        "control.route",
        stale_legacy_u64,
    );

    // 5. Verify every frozen active routable device credential has an exact,
    //    non-revoked, unexpired 'W' route + resource_route on G, and no foreign
    //    active device routes exist.
    let mut routed_devices = 0u64;
    let mut expected_digests: BTreeSet<Vec<u8>> = BTreeSet::new();
    for cred in &source.routable_credentials {
        expected_digests.insert(cred.access_hash.clone());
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
                  AND r.route_version = $6
                  AND r.revoked_at IS NULL
                  AND r.expires_at > to_timestamp($5::double precision / 1000.0)
                  AND rr.principal = $4
                  AND NOT EXISTS(
                    SELECT 1 FROM control.revocation rev
                    WHERE rev.wid = r.wid AND rev.kind = r.kind AND rev.digest = r.digest
                  )
            )",
        )
        .bind(edge_wid)
        .bind(&cred.access_hash)
        .bind(app_wid)
        .bind(&cred.device_id)
        .bind(at_ms)
        .bind(cred.version)
        .fetch_one(&mut *conn)
        .await
        .map_err(map_pg_error)?;
        if route_ok {
            routed_devices += 1;
        } else {
            push_blocker(
                blockers,
                BlockerCode::EdgeDeviceRouteMissing,
                "control.route",
                1,
            );
        }
    }

    let active_device_digests: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT digest FROM control.route
         WHERE wid = $1 AND kind = 'device' AND target_wid = $2
           AND revoked_at IS NULL
           AND expires_at > to_timestamp($3::double precision / 1000.0)",
    )
    .bind(edge_wid)
    .bind(app_wid)
    .bind(at_ms)
    .fetch_all(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    let extra_active_device_routes = active_device_digests
        .iter()
        .filter(|digest| !expected_digests.contains(*digest))
        .count() as u64;
    push_blocker(
        blockers,
        BlockerCode::EdgeDeviceRouteMissing,
        "control.route_extra_active",
        extra_active_device_routes,
    );

    let foreign_device_routes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM control.route
         WHERE wid = $1 AND kind = 'device' AND revoked_at IS NULL
           AND target_wid <> $2",
    )
    .bind(edge_wid)
    .bind(app_wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::EdgeDeviceRouteMissing,
        "control.route_foreign_target",
        foreign_device_routes.max(0) as u64,
    );

    // 6. Zero active shared-Feishu router inbox or unsettled shared sends on G.
    let shared_feishu_active: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM control.feishu_router_inbox
                 WHERE wid = $1 AND state IN ('pending', 'retry'))
              + (SELECT count(*) FROM control.feishu_sends
                 WHERE wid = $1 AND state IN ('sending', 'unknown'))",
    )
    .bind(edge_wid)
    .fetch_one(&mut *conn)
    .await
    .map_err(map_pg_error)?;
    push_blocker(
        blockers,
        BlockerCode::UnsupportedSharedFeishuActive,
        "shared_feishu",
        shared_feishu_active.max(0) as u64,
    );

    // 7. APNs push_owner verification ONLY when cryptographically proven exclusive.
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
            .bind(app_wid)
            .fetch_one(&mut *conn)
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

    Ok((
        edge_identity_provider_ready,
        edge_identity_route_ready,
        routed_devices,
        stale_legacy_u64,
    ))
}

async fn verify_shadow_pool_identity(
    shadow_pool: &PgPool,
    request: &ShadowReadinessRequest,
) -> wire::Result<()> {
    let mut tx = shadow_pool.begin().await.map_err(map_pg_error)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(map_pg_error)?;
    sqlx::query(
        "SELECT set_config('lock_timeout', '200ms', true),
                set_config('statement_timeout', '2s', true),
                set_config('idle_in_transaction_session_timeout', '2s', true)",
    )
    .execute(&mut *tx)
    .await
    .map_err(map_pg_error)?;

    let (same_user, not_recovery, unprivileged, db_oid, dbname): (bool, bool, bool, i64, String) =
        sqlx::query_as(
            "SELECT session_user = current_user,
                    NOT pg_is_in_recovery(),
                    NOT r.rolsuper AND NOT r.rolbypassrls,
                    d.oid::bigint,
                    current_database()::text
             FROM pg_catalog.pg_roles r, pg_catalog.pg_database d
             WHERE r.rolname = current_user AND d.datname = current_database()",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(map_pg_error)?;
    if !same_user || !unprivileged {
        return Err(Failure::Permission);
    }
    if !not_recovery {
        return Err(Failure::Storage);
    }
    if db_oid != request.target_db.database_oid || dbname != request.target_db.database {
        return Err(Failure::Binding);
    }
    let allowed: bool = sqlx::query_scalar("SELECT control.allowed($1, ARRAY['shadow'])")
        .bind(request.binding.business_app_wid)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_pg_error)?;
    if !allowed {
        return Err(Failure::Permission);
    }
    tx.commit().await.map_err(map_pg_error)?;
    Ok(())
}

async fn verify_app_via_shadow_role(
    shadow_pool: &PgPool,
    request: &ShadowReadinessRequest,
    source: &SourceDeviceAudit,
    blockers: &mut Vec<HandoffBlocker>,
    external_surfaces: &mut Vec<ExternalSurfaceStatus>,
) -> wire::Result<(TargetSummary, AppReauthSnapshot)> {
    let app_wid = request.binding.business_app_wid;
    let wid_str = app_wid.to_string();

    let mut tx = shadow_pool.begin().await.map_err(map_pg_error)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(map_pg_error)?;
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

    let (same_user, not_recovery, unprivileged, db_oid, dbname, allowed): (
        bool,
        bool,
        bool,
        i64,
        String,
        bool,
    ) = sqlx::query_as(
        "SELECT session_user = current_user,
                NOT pg_is_in_recovery(),
                NOT r.rolsuper AND NOT r.rolbypassrls,
                d.oid::bigint,
                current_database()::text,
                control.allowed($1, ARRAY['shadow'])
         FROM pg_catalog.pg_roles r, pg_catalog.pg_database d
         WHERE r.rolname = current_user AND d.datname = current_database()",
    )
    .bind(app_wid)
    .fetch_one(&mut *tx)
    .await
    .map_err(map_pg_error)?;
    if !same_user || !unprivileged || !allowed {
        return Err(Failure::Permission);
    }
    if !not_recovery {
        return Err(Failure::Storage);
    }
    if db_oid != request.target_db.database_oid || dbname != request.target_db.database {
        return Err(Failure::Binding);
    }

    // In SHADOW phase, control.check_read accepts shadow role with Uuid::nil()
    // owner_boot while enforcing exact (cut_id, cut_epoch) and FORCE RLS.
    sqlx::query("SELECT control.check_read($1, $2, $3)")
        .bind(request.binding.cut_id())
        .bind(request.binding.cut_epoch())
        .bind(Uuid::nil())
        .execute(&mut *tx)
        .await
        .map_err(map_pg_error)?;

    let res = verify_target_app_on_conn(
        &mut tx,
        app_wid,
        request.frozen.frozen_at_ms,
        source,
        &request.evidence,
        blockers,
        external_surfaces,
    )
    .await?;

    tx.commit().await.map_err(map_pg_error)?;
    Ok(res)
}

use super::{
    AcceptanceGateProof, AdmissionInput, BusinessTargetProof, ExistingRoutesCollisionSet,
    IdentityProof, LeasePhase, MIGRATED_EDGE_PORT_MIN, NodeFreezeAttestation, RouteState,
    RoutingHints, RustLeaseProof, ShadowFinalProof, evaluate_admission,
    handoff::{hmac_sha256_hex, sha256_hex},
    is_allowed_migrated_edge_port, parse_and_verify_route_bytes, parse_freeze_request,
    parse_frozen_proof, verify_handoff_bytes,
};
use crate::forward::{
    Checkpoint, Source, Watermark,
    progress::derive_workspace_key,
    wire::{Binding, Failure},
};
use core_domain::site::config::ISSUER;
use std::collections::BTreeSet;
use uuid::Uuid;

fn signed_two_line(line1: &str, key: &[u8; 32]) -> Vec<u8> {
    let mut raw = format!("{line1}\n");
    let mac = hmac_sha256_hex(key, raw.as_bytes());
    raw.push_str(&mac);
    raw.push('\n');
    raw.into_bytes()
}

fn fixture_ids() -> (Uuid, Uuid, Uuid, Uuid, Uuid, Uuid) {
    (
        Uuid::parse_str("11111111-aaaa-4111-8111-111111111111").unwrap(), // shadow_wid
        Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap(), // cut_id
        Uuid::parse_str("33333333-3333-4333-8333-333333333333").unwrap(), // edge_wid
        Uuid::parse_str("44444444-4444-4444-8444-444444444444").unwrap(), // app_wid
        Uuid::parse_str("55555555-5555-4555-8555-555555555555").unwrap(), // edge_boot
        Uuid::parse_str("66666666-6666-4666-8666-666666666666").unwrap(), // app_boot
    )
}

fn fixture_checkpoint(workspace_key: &str, generation: &str) -> Checkpoint {
    Checkpoint {
        core: Watermark {
            source: Source::Core,
            workspace_key: workspace_key.to_owned(),
            generation: generation.to_owned(),
            schema_version: 14,
            seq: 1200,
        },
        runtime: Watermark {
            source: Source::Runtime,
            workspace_key: workspace_key.to_owned(),
            generation: generation.to_owned(),
            schema_version: 7,
            seq: 840,
        },
    }
}

fn fixture_input() -> (AdmissionInput, [u8; 32], Vec<u8>, Vec<u8>) {
    let subject = "fixture-formal-subject";
    let workspace_key = derive_workspace_key(ISSUER, subject).unwrap();
    let generation = "a".repeat(32);
    let (shadow_wid, cut_id, edge_wid, app_wid, edge_boot, app_boot) = fixture_ids();
    let binding = Binding {
        workspace_key: workspace_key.clone(),
        generation: generation.clone(),
        target_wid: shadow_wid,
        cut_id,
        cut_epoch: 1,
    };
    let handoff_key = [0x42u8; 32];
    let req_bytes = signed_two_line(
        &format!("nex-freeze-v1 {workspace_key} {generation} {shadow_wid} {cut_id} 1"),
        &handoff_key,
    );
    let frozen_bytes = signed_two_line(
        &format!(
            "nex-frozen-v1 {workspace_key} {generation} {shadow_wid} {cut_id} 1 14 1200 7 840"
        ),
        &handoff_key,
    );
    let handoff = verify_handoff_bytes(&binding, &handoff_key, &req_bytes, &frozen_bytes)
        .unwrap_or_else(|e| panic!("fixture handoff failed: {e:?}"));
    let cp = fixture_checkpoint(&workspace_key, &generation);
    let now_ms = 1_800_000_000_000_i64;
    let input = AdmissionInput {
        binding,
        identity: IdentityProof {
            issuer: ISSUER.to_owned(),
            subject: subject.to_owned(),
        },
        handoff,
        node_freeze: NodeFreezeAttestation {
            fence_durable: true,
            fence_persisted_before_bg_start: true,
            admitted_new_writes_stopped: true,
            in_flight_tasks: 0,
            in_flight_outbox: 0,
            unknown_effects: 0,
            active_device_sessions: 0,
            final_capture_checkpoint: cp.clone(),
            source_snapshot_digest: "1".repeat(64),
            verified_at_ms: now_ms - 5_000,
        },
        shadow_final: ShadowFinalProof {
            batch_id: "2".repeat(64),
            target_commit_receipt: "3".repeat(64),
            payload_digest: "4".repeat(64),
            final_checkpoint: cp.clone(),
            shadow_activation_permitted: false,
        },
        business_target: BusinessTargetProof {
            database_name: format!("nexbot_{}", cut_id.simple()),
            shadow_database_name: "forward_shadow_01".to_owned(),
            pg_system_id: 987_654_321,
            database_oid: 16385,
            edge_wid,
            app_wid,
            workspace_core_id: "ws-migrated-fixture".to_owned(),
            import_seal_digest: "5".repeat(64),
            import_sealed: true,
            import_roles_revoked: true,
            asset_manifest_sha256: "6".repeat(64),
            assets_verified: true,
            final_checkpoint: cp,
            shared_feishu_disabled: true,
            stock_disabled: true,
            auto_summary_disabled: true,
            edge_public_port: MIGRATED_EDGE_PORT_MIN,
        },
        rust_lease: RustLeaseProof {
            edge_wid,
            app_wid,
            cut_id,
            cut_epoch: 1,
            edge_phase: LeasePhase::RustActive,
            app_phase: LeasePhase::RustActive,
            edge_owner_boot: edge_boot,
            app_owner_boot: app_boot,
            edge_lease_until_ms: now_ms + 60_000,
            app_lease_until_ms: now_ms + 60_000,
            unique_active_lease_verified: true,
            verified_at_ms: now_ms - 2_000,
        },
        acceptance: AcceptanceGateProof {
            full_audit_passed: true,
            isolation_verified: true,
            device_handoff_ready: true,
            private_feishu_checked: true,
            rollback_not_invoked: true,
            acceptance_digest: "7".repeat(64),
            verified_at_ms: now_ms - 10_000,
        },
        hints: RoutingHints {
            email_hint_sha256: sha256_hex(b"migrated@example.invalid"),
            phone_hint_sha256: None,
        },
        collisions: ExistingRoutesCollisionSet {
            canary_email_sha256: Some(sha256_hex(b"canary@example.invalid")),
            canary_phone_sha256: Some(sha256_hex(b"+8613800000000")),
            signup_email_sha256s: BTreeSet::from([sha256_hex(b"signup1@example.invalid")]),
            reserved_ports: BTreeSet::from([8799, 18901, 18906, 20006]),
        },
        now_ms,
    };
    (input, handoff_key, req_bytes, frozen_bytes)
}

#[test]
fn handoff_two_line_hmac_rejects_tampering_leading_zeros_and_format_drift() {
    let (input, key, req_bytes, frozen_bytes) = fixture_input();
    assert!(verify_handoff_bytes(&input.binding, &key, &req_bytes, &frozen_bytes).is_ok());

    let wrong_key = [0x99u8; 32];
    assert_eq!(
        parse_freeze_request(&req_bytes, &wrong_key).err(),
        Some(Failure::Integrity)
    );
    assert_eq!(
        parse_frozen_proof(&frozen_bytes, &wrong_key).err(),
        Some(Failure::Integrity)
    );

    // Leading zero in cutEpoch or seq must be rejected.
    let leading_zero = signed_two_line(
        &format!(
            "nex-frozen-v1 {} {} {} {} 01 14 1200 7 840",
            input.binding.workspace_key,
            input.binding.generation,
            input.binding.target_wid,
            input.binding.cut_id,
        ),
        &key,
    );
    assert_eq!(
        parse_frozen_proof(&leading_zero, &key).err(),
        Some(Failure::Invalid)
    );

    // cutEpoch=0 must be rejected.
    let zero_epoch = signed_two_line(
        &format!(
            "nex-freeze-v1 {} {} {} {} 0",
            input.binding.workspace_key,
            input.binding.generation,
            input.binding.target_wid,
            input.binding.cut_id,
        ),
        &key,
    );
    assert_eq!(
        parse_freeze_request(&zero_epoch, &key).err(),
        Some(Failure::Invalid)
    );

    // CRLF line endings must be rejected.
    let mut crlf = req_bytes.clone();
    crlf.pop();
    crlf.extend_from_slice(b"\r\n");
    assert_eq!(
        parse_freeze_request(&crlf, &key).err(),
        Some(Failure::Integrity)
    );

    // Uppercase UUID must be rejected.
    let upper_uuid = signed_two_line(
        &format!(
            "nex-freeze-v1 {} {} {} {} 1",
            input.binding.workspace_key,
            input.binding.generation,
            input.binding.target_wid.to_string().to_uppercase(),
            input.binding.cut_id,
        ),
        &key,
    );
    assert_eq!(
        parse_freeze_request(&upper_uuid, &key).err(),
        Some(Failure::Invalid)
    );
}

#[test]
fn admission_enforces_identity_freeze_shadow_business_lease_and_non_collision() {
    let (base, _, _, _) = fixture_input();
    let ok = evaluate_admission(&base).unwrap_or_else(|e| panic!("valid admission failed: {e:?}"));
    assert_eq!(ok.workspace_key, base.binding.workspace_key);
    assert_eq!(ok.edge_wid, base.business_target.edge_wid);
    assert_eq!(ok.app_wid, base.business_target.app_wid);

    // Wrong subject must fail workspaceKey binding.
    let mut bad = base.clone();
    bad.identity.subject = "other-subject".to_owned();
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Binding));

    // Wrong issuer must fail permission.
    let mut bad = base.clone();
    bad.identity.issuer = "https://evil.example.invalid".to_owned();
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Permission));

    // Non-durable freeze or active device session must fail closed.
    let mut bad = base.clone();
    bad.node_freeze.fence_durable = false;
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Conflict));

    let mut bad = base.clone();
    bad.node_freeze.active_device_sessions = 1;
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Conflict));

    let mut bad = base.clone();
    bad.node_freeze.unknown_effects = 1;
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Conflict));

    // Shadow DB activation permitted must never pass.
    let mut bad = base.clone();
    bad.shadow_final.shadow_activation_permitted = true;
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Permission));

    // Shadow target_wid reused as business edge_wid or app_wid must fail.
    let mut bad = base.clone();
    bad.business_target.app_wid = bad.binding.target_wid;
    bad.rust_lease.app_wid = bad.binding.target_wid;
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Binding));

    // Watermark mismatch between frozen proof and business import must fail.
    let mut bad = base.clone();
    bad.business_target.final_checkpoint.core.seq += 1;
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Integrity));

    // Unsealed import or unverified assets or enabled shared Feishu must fail.
    let mut bad = base.clone();
    bad.business_target.import_sealed = false;
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Integrity));

    let mut bad = base.clone();
    bad.business_target.assets_verified = false;
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Integrity));

    let mut bad = base.clone();
    bad.business_target.shared_feishu_disabled = false;
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Permission));

    // Lease not RUST_ACTIVE or expiring too soon must fail.
    let mut bad = base.clone();
    bad.rust_lease.app_phase = LeasePhase::Importing;
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Conflict));

    let mut bad = base.clone();
    bad.rust_lease.edge_lease_until_ms = bad.now_ms + 5_000;
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Conflict));

    // Acceptance gate incomplete must fail.
    let mut bad = base.clone();
    bad.acceptance.device_handoff_ready = false;
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Conflict));

    // Collisions with nxc1 canary email, nxc1 phone, nxc2 signup email, or reserved ports must fail.
    let mut bad = base.clone();
    bad.hints.email_hint_sha256 = bad.collisions.canary_email_sha256.clone().unwrap();
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Conflict));

    let mut bad = base.clone();
    bad.hints.email_hint_sha256 = bad
        .collisions
        .signup_email_sha256s
        .iter()
        .next()
        .unwrap()
        .clone();
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Conflict));

    let mut bad = base.clone();
    bad.hints.phone_hint_sha256 = bad.collisions.canary_phone_sha256.clone();
    assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Conflict));

    for port in [8799_u16, 18799, 18901, 18906, 20006, 24996, 56434] {
        assert!(!is_allowed_migrated_edge_port(port));
        let mut bad = base.clone();
        bad.business_target.edge_public_port = port;
        assert_eq!(evaluate_admission(&bad).err(), Some(Failure::Conflict));
    }
}

#[test]
fn route_manifest_sig_rejects_duplicate_json_keys_and_state_tampering() {
    let (base, _, _, _) = fixture_input();
    let route_key = [0x77u8; 32];
    let manifest_json = format!(
        concat!(
            "{{\"version\":1,\"kind\":\"forward-single-account-route\",\"state\":\"active\",",
            "\"explicitSwitchConfirmed\":true,\"issuer\":\"{issuer}\",",
            "\"publicOrigin\":\"https://bot.nexorai.com.cn\",\"routePrefix\":\"nxf1\",",
            "\"workspaceKey\":\"{wk}\",\"generation\":\"{gen}\",\"shadowWid\":\"{sw}\",",
            "\"edgeWid\":\"{ew}\",\"appWid\":\"{aw}\",\"cutId\":\"{cid}\",\"cutEpoch\":1,",
            "\"coreSchemaVersion\":14,\"coreSeq\":1200,\"runtimeSchemaVersion\":7,\"runtimeSeq\":840,",
            "\"edgePublicPort\":25101,\"workspaceCoreId\":\"ws-migrated-fixture\",",
            "\"emailHintSha256\":\"{email}\",\"phoneHintSha256\":null,",
            "\"requestProofSha256\":\"{r1}\",\"frozenProofSha256\":\"{r2}\",",
            "\"sourceSnapshotDigest\":\"{r3}\",\"shadowBatchId\":\"{r4}\",",
            "\"shadowCommitReceipt\":\"{r5}\",\"importSealDigest\":\"{r6}\",",
            "\"assetManifestSha256\":\"{r7}\",\"leaseProofDigest\":\"{r8}\",",
            "\"acceptanceDigest\":\"{r9}\",\"approvalTokenSha256\":\"{r10}\",",
            "\"generatedAtMs\":1800000000000}}\n"
        ),
        issuer = ISSUER,
        wk = base.binding.workspace_key,
        gen = base.binding.generation,
        sw = base.binding.target_wid,
        ew = base.business_target.edge_wid,
        aw = base.business_target.app_wid,
        cid = base.binding.cut_id,
        email = base.hints.email_hint_sha256,
        r1 = base.handoff.request_sha256,
        r2 = base.handoff.frozen_sha256,
        r3 = base.node_freeze.source_snapshot_digest,
        r4 = base.shadow_final.batch_id,
        r5 = base.shadow_final.target_commit_receipt,
        r6 = base.business_target.import_seal_digest,
        r7 = base.business_target.asset_manifest_sha256,
        r8 = "8".repeat(64),
        r9 = base.acceptance.acceptance_digest,
        r10 = "9".repeat(64),
    );
    let m_sha = sha256_hex(manifest_json.as_bytes());
    let sig_bytes = signed_two_line(
        &format!(
            "nex-route-v1 {} {} {} {} {} {} 1 14 1200 7 840 nxf1 25101 active {}",
            base.binding.workspace_key,
            base.binding.generation,
            base.binding.target_wid,
            base.business_target.edge_wid,
            base.business_target.app_wid,
            base.binding.cut_id,
            m_sha
        ),
        &route_key,
    );
    let parsed = parse_and_verify_route_bytes(&route_key, manifest_json.as_bytes(), &sig_bytes)
        .unwrap_or_else(|e| panic!("valid route manifest failed: {e:?}"));
    assert_eq!(parsed.state, RouteState::Active);

    // Tampering manifest JSON without updating signature must fail integrity.
    let tampered = manifest_json.replace("25101", "25102");
    assert_eq!(
        parse_and_verify_route_bytes(&route_key, tampered.as_bytes(), &sig_bytes).err(),
        Some(Failure::Integrity)
    );

    // Duplicate JSON key must be rejected even if signed.
    let dup = manifest_json.replace("\"cutEpoch\":1,", "\"cutEpoch\":1,\"cutEpoch\":1,");
    let dup_sha = sha256_hex(dup.as_bytes());
    let dup_sig = signed_two_line(
        &format!(
            "nex-route-v1 {} {} {} {} {} {} 1 14 1200 7 840 nxf1 25101 active {}",
            base.binding.workspace_key,
            base.binding.generation,
            base.binding.target_wid,
            base.business_target.edge_wid,
            base.business_target.app_wid,
            base.binding.cut_id,
            dup_sha
        ),
        &route_key,
    );
    assert_eq!(
        parse_and_verify_route_bytes(&route_key, dup.as_bytes(), &dup_sig).err(),
        Some(Failure::Invalid)
    );
}

#[cfg(unix)]
#[test]
fn offline_stage_publish_verify_and_revoke_enforce_private_dir_and_explicit_approval() {
    use super::{
        ExplicitSwitchApproval, publish_active_manifest, revoke_manifest, stage_manifest,
        verify_handoff_proofs, verify_published_manifest,
    };
    use crate::switch::files::Temporary;
    use std::{fs, os::unix::fs::PermissionsExt};

    let (base, handoff_key, req_bytes, frozen_bytes) = fixture_input();
    let base_tmp = std::env::temp_dir().canonicalize().unwrap();
    let root = Temporary::dir(&base_tmp).unwrap();
    let handoff_dir = root.path().join("handoff");
    let route_dir = root.path().join("routes");
    let live_dir = root.path().join("live");
    for d in [&handoff_dir, &route_dir, &live_dir] {
        fs::create_dir(d).unwrap();
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let write_0600 = |p: std::path::PathBuf, data: &[u8]| {
        fs::write(&p, data).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
    };
    let wk = &base.binding.workspace_key;
    write_0600(handoff_dir.join(format!("{wk}.handoff-key")), &handoff_key);
    write_0600(handoff_dir.join(format!("{wk}.request")), &req_bytes);
    write_0600(handoff_dir.join(format!("{wk}.frozen")), &frozen_bytes);

    let verified_handoff = verify_handoff_proofs(&handoff_dir, &base.binding)
        .unwrap_or_else(|e| panic!("verify_handoff_proofs failed: {e:?}"));
    assert!(verified_handoff.frozen.checkpoint == base.handoff.frozen.checkpoint);

    // Reusing handoff-key as route-key must be rejected.
    write_0600(route_dir.join(format!("{wk}.route-key")), &handoff_key);
    assert_eq!(
        stage_manifest(&route_dir, &handoff_dir, &live_dir, &base).err(),
        Some(Failure::Permission)
    );

    // Distinct route-key permits offline staging (OFF state).
    let route_key = [0x88u8; 32];
    write_0600(route_dir.join(format!("{wk}.route-key")), &route_key);
    let staged = stage_manifest(&route_dir, &handoff_dir, &live_dir, &base)
        .unwrap_or_else(|e| panic!("stage_manifest failed: {e:?}"));
    assert_eq!(staged.manifest.state, RouteState::Staged);
    assert!(!staged.manifest.explicit_switch_confirmed);

    // Explicit approval with confirmed_by_operator=false must fail.
    let unconfirmed = ExplicitSwitchApproval {
        confirmed_by_operator: false,
        approval_token_sha256: "a".repeat(64),
        approved_at_ms: base.now_ms - 1_000,
    };
    assert_eq!(
        publish_active_manifest(&route_dir, &handoff_dir, &live_dir, &base, &unconfirmed).err(),
        Some(Failure::Permission)
    );

    // Explicit approval publishes active manifest and verifies cleanly.
    let approved = ExplicitSwitchApproval {
        confirmed_by_operator: true,
        approval_token_sha256: "a".repeat(64),
        approved_at_ms: base.now_ms - 1_000,
    };
    let active = publish_active_manifest(&route_dir, &handoff_dir, &live_dir, &base, &approved)
        .unwrap_or_else(|e| panic!("publish_active_manifest failed: {e:?}"));
    assert_eq!(active.manifest.state, RouteState::Active);
    assert!(active.manifest.explicit_switch_confirmed);
    let checked = verify_published_manifest(&route_dir, wk)
        .unwrap_or_else(|e| panic!("verify_published_manifest failed: {e:?}"));
    assert!(checked == active.manifest);

    // Cannot downgrade active back to staged on the same cut_epoch.
    assert_eq!(
        stage_manifest(&route_dir, &handoff_dir, &live_dir, &base).err(),
        Some(Failure::Conflict)
    );

    // Revoking transitions active -> revoked cleanly and blocks reactivation on same cut_epoch.
    let revoked = revoke_manifest(&route_dir, &base.binding, base.now_ms + 1_000)
        .unwrap_or_else(|e| panic!("revoke_manifest failed: {e:?}"));
    assert_eq!(revoked.manifest.state, RouteState::Revoked);
    assert!(!revoked.manifest.explicit_switch_confirmed);
    assert_eq!(
        publish_active_manifest(&route_dir, &handoff_dir, &live_dir, &base, &approved).err(),
        Some(Failure::Conflict)
    );
}

#[test]
fn operator_approval_verifies_signature_target_binding_ttl_and_rejects_forgery() {
    use super::{
        APPROVAL_TAG, ApprovalTarget, MAX_APPROVAL_TTL_MS, parse_and_verify_approval_bytes,
    };
    use crate::forward::handover::HandoverBinding;

    let (base, _, _, _) = fixture_input();
    let hb = HandoverBinding {
        shadow: base.binding.clone(),
        business_app_wid: base.business_target.app_wid,
        business_edge_wid: base.business_target.edge_wid,
    };
    let approval_key = [0x55u8; 32];
    let staged_sha = "c".repeat(64);
    let nonce = Uuid::parse_str("77777777-7777-4777-8777-777777777777").unwrap();
    let issued = base.now_ms - 180_000;
    let expires = issued + MAX_APPROVAL_TTL_MS;
    let target = ApprovalTarget {
        binding: &hb,
        staged_manifest_sha256: &staged_sha,
        edge_public_port: MIGRATED_EDGE_PORT_MIN,
        now_ms: base.now_ms,
    };
    let line = format!(
        "{APPROVAL_TAG} {} {} {} {} {} {} {} {} {} {} {} {}",
        hb.workspace_key(),
        hb.generation(),
        hb.shadow_wid(),
        hb.business_edge_wid,
        hb.business_app_wid,
        hb.cut_id(),
        hb.cut_epoch(),
        staged_sha,
        MIGRATED_EDGE_PORT_MIN,
        nonce,
        issued,
        expires,
    );
    let raw = signed_two_line(&line, &approval_key);
    let parsed = parse_and_verify_approval_bytes(&raw, &approval_key, &target)
        .unwrap_or_else(|e| panic!("valid operator approval failed: {e:?}"));
    assert_eq!(parsed.approval_nonce, nonce);
    assert_eq!(parsed.staged_manifest_sha256, staged_sha);

    // Wrong key must fail integrity.
    assert_eq!(
        parse_and_verify_approval_bytes(&raw, &[0x66u8; 32], &target).err(),
        Some(Failure::Integrity)
    );

    // Binding mismatch on staged manifest digest or port must fail.
    let other_sha = "d".repeat(64);
    let bad_target = ApprovalTarget {
        staged_manifest_sha256: &other_sha,
        ..target
    };
    assert_eq!(
        parse_and_verify_approval_bytes(&raw, &approval_key, &bad_target).err(),
        Some(Failure::Binding)
    );

    let bad_port = ApprovalTarget {
        edge_public_port: MIGRATED_EDGE_PORT_MIN + 1,
        ..target
    };
    assert_eq!(
        parse_and_verify_approval_bytes(&raw, &approval_key, &bad_port).err(),
        Some(Failure::Binding)
    );

    // Expired approval must fail permission.
    let expired_target = ApprovalTarget {
        now_ms: expires,
        ..target
    };
    assert_eq!(
        parse_and_verify_approval_bytes(&raw, &approval_key, &expired_target).err(),
        Some(Failure::Permission)
    );

    // Excessive TTL (> MAX_APPROVAL_TTL_MS) must fail permission.
    let too_long = signed_two_line(
        &format!(
            "{APPROVAL_TAG} {} {} {} {} {} {} {} {} {} {} {} {}",
            hb.workspace_key(),
            hb.generation(),
            hb.shadow_wid(),
            hb.business_edge_wid,
            hb.business_app_wid,
            hb.cut_id(),
            hb.cut_epoch(),
            staged_sha,
            MIGRATED_EDGE_PORT_MIN,
            nonce,
            issued,
            issued + MAX_APPROVAL_TTL_MS + 1,
        ),
        &approval_key,
    );
    assert_eq!(
        parse_and_verify_approval_bytes(&too_long, &approval_key, &target).err(),
        Some(Failure::Permission)
    );

    // Nonce colliding with cut_id must fail invalid.
    let bad_nonce = signed_two_line(
        &format!(
            "{APPROVAL_TAG} {} {} {} {} {} {} {} {} {} {} {} {}",
            hb.workspace_key(),
            hb.generation(),
            hb.shadow_wid(),
            hb.business_edge_wid,
            hb.business_app_wid,
            hb.cut_id(),
            hb.cut_epoch(),
            staged_sha,
            MIGRATED_EDGE_PORT_MIN,
            hb.cut_id(),
            issued,
            expires,
        ),
        &approval_key,
    );
    assert_eq!(
        parse_and_verify_approval_bytes(&bad_nonce, &approval_key, &target).err(),
        Some(Failure::Invalid)
    );
}

#[test]
fn upstream_reports_verification_rejects_unsealed_shadow_device_and_compare_failures() {
    use super::{FORWARD_WORKSPACE_KEY_ENV, VerificationBoundaries, verify_upstream_reports};
    use crate::forward::{
        compare::{
            CompareReport, DevicesComparison, DevicesCounts, IdentityOwnershipComparison,
            IdentityOwnershipCounts, MessagesDeletionListsComparison, MessagesDeletionListsCounts,
            NexAgentSessionsComparison, NexAgentSessionsCounts, ToolsApprovalsTasksComparison,
            ToolsApprovalsTasksCounts,
        },
        devices::{
            ExternalDisposition, ExternalSurfaceStatus, HandoffReport, SourceSummary, TargetSummary,
        },
        handover::{HandoverBinding, HandoverPhase, HandoverSummary, PgDbIdentity},
        progress::{CheckpointSummary, TargetCommitProof},
        shadow::View,
        wire::{Batch, Block, payload_digest},
    };

    let boundaries = VerificationBoundaries::offline_local(true);
    assert!(boundaries.local_sqlite_pg_attachment_parity_verified);
    assert!(!boundaries.remote_oss_objects_verified);
    assert!(!boundaries.real_device_e2e_verified);
    assert!(!boundaries.live_gateway_reloaded);
    assert_eq!(
        boundaries.forward_workspace_key_env,
        FORWARD_WORKSPACE_KEY_ENV
    );

    let (base, _, _, _) = fixture_input();
    let hb = HandoverBinding {
        shadow: base.binding.clone(),
        business_app_wid: base.business_target.app_wid,
        business_edge_wid: base.business_target.edge_wid,
    };
    let cp = base.handoff.frozen.checkpoint.clone();
    let blocks = vec![Block {
        projection: "app.users".to_owned(),
        part: 0,
        rows: 1,
        digest: "a".repeat(64),
        ciphertext: "ciphertext-fixture".to_owned(),
    }];
    let p_digest = payload_digest(&blocks).unwrap();
    let batch = Batch {
        binding: base.binding.clone(),
        base: None,
        checkpoint: cp.clone(),
        payload_digest: p_digest.clone(),
    };
    let batch_id = batch.id().unwrap();
    let view = View {
        batch,
        proof: TargetCommitProof {
            workspace_key: base.binding.workspace_key.clone(),
            generation: base.binding.generation.clone(),
            target_wid: base.binding.target_wid,
            batch_id: batch_id.clone(),
            target_checkpoint: cp.clone(),
            payload_digest: p_digest,
            target_commit_receipt: "b".repeat(64),
            committed_at_ms: base.now_ms - 3_000,
            expected_version: None,
        },
        blocks,
    };
    let handover = HandoverSummary {
        workspace_key: hb.workspace_key().to_owned(),
        generation: hb.generation().to_owned(),
        shadow_wid: hb.shadow_wid(),
        business_app_wid: hb.business_app_wid,
        business_edge_wid: hb.business_edge_wid,
        cut_id: hb.cut_id(),
        cut_epoch: hb.cut_epoch(),
        authority_epoch: 0,
        phase: HandoverPhase::SingleWriterAdmitted,
        state_version: 5,
        frozen_checkpoint: Some(CheckpointSummary {
            core_schema_version: cp.core.schema_version,
            core_seq: cp.core.seq,
            runtime_schema_version: cp.runtime.schema_version,
            runtime_seq: cp.runtime.seq,
        }),
        shadow_batch_id: Some(batch_id),
        shadow_full_projection_digest: Some(view.batch.payload_digest.clone()),
        business_db_identity: Some(PgDbIdentity {
            database_oid: base.business_target.database_oid,
            pg_system_id: base.business_target.pg_system_id,
        }),
        business_sealed_batch_id: Some(
            Uuid::parse_str("88888888-8888-4888-8888-888888888888").unwrap(),
        ),
        business_seal_digest: Some("d".repeat(64)),
        shadow_phase_digest: Some("e".repeat(64)),
        active_phase_digest: Some("f".repeat(64)),
        admission_digest: Some("f".repeat(64)),
        last_failure: None,
        updated_at_ms: base.now_ms - 2_000,
    };
    let devices = HandoffReport {
        ready: true,
        edge_verified: true,
        source: SourceSummary {
            bound_devices: 1,
            enrolling_devices: 0,
            revoked_devices: 0,
            active_credentials: 1,
            routable_credentials: 1,
            active_local_grants: 1,
            active_bot_grants: 1,
            terminal_device_calls: 0,
            unknown_device_calls: 0,
            superseded_receipts: 0,
            agent_sessions: 1,
            agent_sessions_needing_resync: 0,
            agent_terminal_ops: 1,
            agent_unknown_ops: 0,
            agent_send_receipts: 1,
            agent_pending_approvals: 0,
        },
        target: TargetSummary::default(),
        external_surfaces: vec![ExternalSurfaceStatus {
            surface: "shared_feishu",
            disposition: ExternalDisposition::UnsupportedDisabled,
            configured_count: 0,
            pending_count: 0,
            execution_allowed: false,
        }],
        blockers: Vec::new(),
        shadow_control: None,
        reauth_readiness: None,
    };
    let mut id_counts = IdentityOwnershipCounts::default();
    id_counts.owner_binding_verified = true;
    id_counts.deleted_subject_absent = true;
    let cmp = CompareReport {
        matched: true,
        read_only_static_only: true,
        live_execution_performed: false,
        device_live_online_verified: false,
        device_only_native_sessions_excluded: true,
        app_activation_permitted: false,
        core_schema_version: cp.core.schema_version,
        runtime_schema_version: cp.runtime.schema_version,
        core_seq: cp.core.seq,
        runtime_seq: cp.runtime.seq,
        shadow_blocks_decrypted: 1,
        shadow_rows_verified: 1,
        devices: DevicesComparison {
            matched: true,
            source: DevicesCounts::default(),
            shadow: DevicesCounts::default(),
        },
        nexagent_sessions: NexAgentSessionsComparison {
            matched: true,
            source: NexAgentSessionsCounts::default(),
            shadow: NexAgentSessionsCounts::default(),
        },
        tools_approvals_tasks: ToolsApprovalsTasksComparison {
            matched: true,
            source: ToolsApprovalsTasksCounts::default(),
            shadow: ToolsApprovalsTasksCounts::default(),
        },
        messages_deletion_lists: MessagesDeletionListsComparison {
            matched: true,
            source: MessagesDeletionListsCounts::default(),
            shadow: MessagesDeletionListsCounts::default(),
        },
        identity_ownership: IdentityOwnershipComparison {
            matched: true,
            source: id_counts,
            shadow: id_counts,
        },
        diffs: Vec::new(),
    };

    use crate::forward::handover::DeviceAdmission;
    let verified_devices = DeviceAdmission::checked(&devices).unwrap();
    let (_, acc_digest) =
        verify_upstream_reports(&hb, &cp, &handover, &view, &verified_devices, &cmp)
            .unwrap_or_else(|e| panic!("valid upstream reports failed: {e:?}"));
    assert_eq!(acc_digest.len(), 64);

    // Unsealed handover phase must fail closed.
    let mut unsealed = handover.clone();
    unsealed.phase = HandoverPhase::ShadowReconciled;
    assert_eq!(
        verify_upstream_reports(&hb, &cp, &unsealed, &view, &verified_devices, &cmp).err(),
        Some(Failure::Conflict)
    );

    // Devices with edge_verified=false or live connected device must fail closed.
    let mut no_edge = devices.clone();
    no_edge.edge_verified = false;
    assert_eq!(
        DeviceAdmission::checked(&no_edge).err(),
        Some(Failure::Conflict)
    );

    let mut live_dev = devices.clone();
    live_dev.target.connected_devices = 1;
    assert_eq!(
        DeviceAdmission::checked(&live_dev).err(),
        Some(Failure::Conflict)
    );

    // Enabled shared_feishu surface must fail permission.
    let mut bad_feishu = devices.clone();
    bad_feishu.external_surfaces[0].execution_allowed = true;
    assert_eq!(
        DeviceAdmission::checked(&bad_feishu).err(),
        Some(Failure::Permission)
    );

    // Mismatched compare report or shadow app_activation_permitted=true must fail integrity.
    let mut bad_cmp = cmp.clone();
    bad_cmp.matched = false;
    assert_eq!(
        verify_upstream_reports(&hb, &cp, &handover, &view, &verified_devices, &bad_cmp).err(),
        Some(Failure::Integrity)
    );

    let mut bad_act = cmp.clone();
    bad_act.app_activation_permitted = true;
    assert_eq!(
        verify_upstream_reports(&hb, &cp, &handover, &view, &verified_devices, &bad_act).err(),
        Some(Failure::Integrity)
    );
}

#[cfg(unix)]
#[test]
fn approval_key_isolation_replay_ledger_fence_and_relay_collisions_fail_closed() {
    use super::{
        APPROVAL_TAG, ApprovalTarget, ExplicitSwitchApproval, MAX_APPROVAL_TTL_MS,
        load_relay_collisions, manifest::publish_active_with_approval, stage_manifest,
        verify_live_fence_marker, verify_operator_approval,
    };
    use crate::{forward::handover::HandoverBinding, switch::files::Temporary};
    use std::{fs, os::unix::fs::PermissionsExt};

    let (base, handoff_key, req_bytes, frozen_bytes) = fixture_input();
    let hb = HandoverBinding {
        shadow: base.binding.clone(),
        business_app_wid: base.business_target.app_wid,
        business_edge_wid: base.business_target.edge_wid,
    };
    let base_tmp = std::env::temp_dir().canonicalize().unwrap();
    let root = Temporary::dir(&base_tmp).unwrap();
    let handoff_dir = root.path().join("handoff");
    let route_dir = root.path().join("routes");
    let live_dir = root.path().join("live");
    let appr_dir = root.path().join("approvals");
    let relay_dir = root.path().join("relay");
    for d in [&handoff_dir, &route_dir, &live_dir, &appr_dir, &relay_dir] {
        fs::create_dir(d).unwrap();
        fs::set_permissions(d, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let write_0600 = |p: std::path::PathBuf, data: &[u8]| {
        fs::write(&p, data).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
    };
    let wk = hb.workspace_key();
    let route_key = [0x88u8; 32];
    let approval_key = [0x55u8; 32];
    write_0600(handoff_dir.join(format!("{wk}.handoff-key")), &handoff_key);
    write_0600(handoff_dir.join(format!("{wk}.request")), &req_bytes);
    write_0600(handoff_dir.join(format!("{wk}.frozen")), &frozen_bytes);
    write_0600(route_dir.join(format!("{wk}.route-key")), &route_key);

    // Live fence marker verification.
    let fence_line = format!(
        "nex-fence-v1 {} {} {} {} {}\n",
        hb.workspace_key(),
        hb.generation(),
        hb.shadow_wid(),
        hb.cut_id(),
        hb.cut_epoch(),
    );
    write_0600(live_dir.join(".nex-handoff-fence"), fence_line.as_bytes());
    assert!(verify_live_fence_marker(&live_dir, &hb).is_ok());

    // Relay collision loading (rejects duplicate JSON keys, loads valid nxc1/nxc2 digests).
    let canary_sha = sha256_hex(b"canary@example.invalid");
    let s1_sha = sha256_hex(b"signup1@example.invalid");
    write_0600(
        relay_dir.join("account.sha256"),
        format!("{canary_sha}\n").as_bytes(),
    );
    write_0600(
        relay_dir.join("signup-routes.json"),
        format!(
            "{{\"version\":1,\"routes\":[{{\"slot\":\"0001\",\"emailSha256\":\"{s1_sha}\"}}]}}\n"
        )
        .as_bytes(),
    );
    let cols = load_relay_collisions(Some(&relay_dir), &ExistingRoutesCollisionSet::default())
        .unwrap_or_else(|e| panic!("load_relay_collisions failed: {e:?}"));
    assert_eq!(
        cols.canary_email_sha256.as_deref(),
        Some(canary_sha.as_str())
    );
    assert!(cols.signup_email_sha256s.contains(&s1_sha));

    // Stage manifest first, then bind operator approval to exact staged manifest digest.
    let staged = stage_manifest(&route_dir, &handoff_dir, &live_dir, &base)
        .unwrap_or_else(|e| panic!("stage_manifest failed: {e:?}"));
    let nonce = Uuid::parse_str("99999999-9999-4999-8999-999999999999").unwrap();
    let issued = base.now_ms - 180_000;
    let expires = issued + MAX_APPROVAL_TTL_MS;
    let appr_line = format!(
        "{APPROVAL_TAG} {} {} {} {} {} {} {} {} {} {} {} {}",
        hb.workspace_key(),
        hb.generation(),
        hb.shadow_wid(),
        hb.business_edge_wid,
        hb.business_app_wid,
        hb.cut_id(),
        hb.cut_epoch(),
        staged.manifest_sha256,
        MIGRATED_EDGE_PORT_MIN,
        nonce,
        issued,
        expires,
    );
    let target = ApprovalTarget {
        binding: &hb,
        staged_manifest_sha256: &staged.manifest_sha256,
        edge_public_port: MIGRATED_EDGE_PORT_MIN,
        now_ms: base.now_ms,
    };

    // Reusing route_key or handoff_key as approval_key must be rejected.
    write_0600(appr_dir.join(format!("{wk}.approval-key")), &route_key);
    write_0600(
        appr_dir.join(format!("{wk}.approval")),
        &signed_two_line(&appr_line, &route_key),
    );
    assert_eq!(
        verify_operator_approval(&appr_dir, &handoff_key, &route_key, &target).err(),
        Some(Failure::Permission)
    );

    // Distinct approval_key succeeds and publishes active manifest with anti-replay ledger.
    write_0600(appr_dir.join(format!("{wk}.approval-key")), &approval_key);
    write_0600(
        appr_dir.join(format!("{wk}.approval")),
        &signed_two_line(&appr_line, &approval_key),
    );
    let verified = verify_operator_approval(&appr_dir, &handoff_key, &route_key, &target)
        .unwrap_or_else(|e| panic!("verify_operator_approval failed: {e:?}"));
    let explicit = ExplicitSwitchApproval {
        confirmed_by_operator: true,
        approval_token_sha256: verified.approval_sha256.clone(),
        approved_at_ms: base.now_ms,
    };
    let mut changed = base.clone();
    changed.acceptance.acceptance_digest = "0".repeat(64);
    assert_eq!(
        publish_active_with_approval(
            &route_dir,
            &handoff_dir,
            &live_dir,
            &changed,
            &explicit,
            &verified
        )
        .err(),
        Some(Failure::Conflict)
    );
    let active = publish_active_with_approval(
        &route_dir,
        &handoff_dir,
        &live_dir,
        &base,
        &explicit,
        &verified,
    )
    .unwrap_or_else(|e| panic!("publish_active_with_approval failed: {e:?}"));
    assert_eq!(active.manifest.state, RouteState::Active);

    // Replaying the consumed approval must fail conflict.
    assert_eq!(
        publish_active_with_approval(
            &route_dir,
            &handoff_dir,
            &live_dir,
            &base,
            &explicit,
            &verified,
        )
        .err(),
        Some(Failure::Conflict)
    );
}

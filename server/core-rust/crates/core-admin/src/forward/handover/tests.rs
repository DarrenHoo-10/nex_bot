use super::super::{
    Checkpoint, Source, Watermark,
    audit::AuditScope,
    devices::{
        BlockerCode, ExternalDisposition, ExternalSurfaceStatus, HandoffBlocker, HandoffReport,
        SourceSummary, TargetSummary,
    },
    finalize::{MaterializedEvidence, ShadowReconciliation, SourceScope, TargetDatabase},
    progress::{BatchKind, derive_workspace_key},
    routing::LeasePhase,
    wire::{Binding, Failure},
};
use super::*;
use crate::import::commands::forward::SealedScopeProof;
use ring::hmac;
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!("r451-authority-{tag}-{}", Uuid::new_v4()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        }
        #[cfg(not(unix))]
        {
            fs::create_dir(&dir).unwrap();
        }
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn hex_repeat(ch: char, len: usize) -> String {
    std::iter::repeat_n(ch, len).collect()
}

fn write_private_file(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn make_handover_binding(subject: &str, gen_ch: char, cut_epoch: i64) -> HandoverBinding {
    HandoverBinding {
        shadow: Binding {
            workspace_key: derive_workspace_key("https://user.nexorai.com.cn", subject).unwrap(),
            generation: hex_repeat(gen_ch, 32),
            target_wid: Uuid::new_v4(),
            cut_id: Uuid::new_v4(),
            cut_epoch,
        },
        business_app_wid: Uuid::new_v4(),
        business_edge_wid: Uuid::new_v4(),
    }
}

fn sign_line(line: &str, key: &[u8; 32]) -> Vec<u8> {
    let mut out = line.to_owned();
    let signer = hmac::Key::new(hmac::HMAC_SHA256, key);
    let tag = hmac::sign(&signer, line.as_bytes());
    for byte in tag.as_ref() {
        write!(out, "{byte:02x}").unwrap();
    }
    out.push('\n');
    out.into_bytes()
}

fn make_checkpoint(binding: &HandoverBinding, c_seq: i64, r_seq: i64) -> Checkpoint {
    Checkpoint {
        core: Watermark {
            source: Source::Core,
            workspace_key: binding.workspace_key().to_owned(),
            generation: binding.generation().to_owned(),
            schema_version: 10,
            seq: c_seq,
        },
        runtime: Watermark {
            source: Source::Runtime,
            workspace_key: binding.workspace_key().to_owned(),
            generation: binding.generation().to_owned(),
            schema_version: 5,
            seq: r_seq,
        },
    }
}

fn make_sealed_scope_proof(
    wid: Uuid,
    binding: &HandoverBinding,
    batch: Uuid,
    snapshot: &str,
    prepared_hash: Option<String>,
) -> SealedScopeProof {
    SealedScopeProof {
        wid,
        cut_id: binding.cut_id(),
        cut_epoch: binding.cut_epoch(),
        batch,
        snapshot: snapshot.to_owned(),
        source_hash: hex_repeat('c', 64),
        prepared_hash,
        tables: 5,
        verified_tables: 5,
        mismatches: 0,
        sealed: true,
        ciphertext: true,
        objects: true,
        projections: true,
        chains: true,
    }
}

fn make_ready_devices_report() -> HandoffReport {
    HandoffReport {
        ready: true,
        edge_verified: true,
        source: SourceSummary {
            bound_devices: 1,
            enrolling_devices: 0,
            revoked_devices: 0,
            active_credentials: 1,
            routable_credentials: 1,
            active_local_grants: 1,
            active_bot_grants: 0,
            terminal_device_calls: 2,
            unknown_device_calls: 0,
            superseded_receipts: 0,
            agent_sessions: 1,
            agent_sessions_needing_resync: 0,
            agent_terminal_ops: 3,
            agent_unknown_ops: 0,
            agent_send_receipts: 2,
            agent_pending_approvals: 0,
        },
        target: TargetSummary {
            bound_devices: 1,
            connected_devices: 0,
            active_credentials: 1,
            active_local_grants: 1,
            active_bot_grants: 0,
            terminal_device_calls: 2,
            legacy_unknown_device_calls: 0,
            pending_receipt_reviews: 0,
            agent_sessions: 1,
            agent_terminal_ops: 3,
            agent_unknown_ops: 0,
            agent_send_receipts: 2,
            agent_pending_approvals: 0,
            edge_routed_devices: 1,
            edge_stale_legacy_routes: 0,
        },
        external_surfaces: vec![
            ExternalSurfaceStatus {
                surface: "routines",
                disposition: ExternalDisposition::KeepDisabled,
                configured_count: 0,
                pending_count: 0,
                execution_allowed: false,
            },
            ExternalSurfaceStatus {
                surface: "shared_feishu",
                disposition: ExternalDisposition::UnsupportedDisabled,
                configured_count: 0,
                pending_count: 0,
                execution_allowed: false,
            },
        ],
        blockers: Vec::new(),
        shadow_control: None,
        reauth_readiness: None,
    }
}

#[test]
fn protocol_signs_request_and_strictly_verifies_frozen_receipt() {
    let dir = TempDirGuard::new("proto");
    let binding = make_handover_binding("user-proto", 'a', 1);
    let key = [0x5au8; 32];
    write_private_file(
        &dir.path()
            .join(format!("{}.handoff-key", binding.workspace_key())),
        &key,
    );

    let req1 = write_freeze_request(dir.path(), &binding.shadow).unwrap();
    assert!(!req1.idempotent_reuse);
    let req2 = write_freeze_request(dir.path(), &binding.shadow).unwrap();
    assert!(req2.idempotent_reuse);
    assert_eq!(req2.request_digest, req1.request_digest);

    let frozen_line1 = format!(
        "nex-frozen-v1 {} {} {} {} {} 12 42 7 19\n",
        binding.workspace_key(),
        binding.generation(),
        binding.shadow_wid().hyphenated(),
        binding.cut_id().hyphenated(),
        binding.cut_epoch(),
    );
    let frozen_bytes = sign_line(&frozen_line1, &key);
    write_private_file(
        &dir.path()
            .join(format!("{}.frozen", binding.workspace_key())),
        &frozen_bytes,
    );
    let verified = read_and_verify_frozen(dir.path(), &binding.shadow).unwrap();
    assert_eq!(verified.checkpoint.core.seq, 42);
    assert_eq!(verified.checkpoint.runtime.seq, 19);

    let mut bad_mac = frozen_bytes.clone();
    let idx = bad_mac.len() - 2;
    bad_mac[idx] = if bad_mac[idx] == b'0' { b'1' } else { b'0' };
    assert_eq!(
        parse_and_verify_frozen_bytes(&bad_mac, &binding.shadow, &key).err(),
        Some(Failure::Integrity)
    );
}

#[test]
fn monotonic_journal_tracks_shadow_and_active_pending_and_defaults_closed() {
    let dir = TempDirGuard::new("sm");
    let mut store = HandoverStore::open_in_memory().unwrap();
    let b1 = make_handover_binding("user-sm-1", 'b', 1);
    let key = [0x33u8; 32];
    write_private_file(
        &dir.path()
            .join(format!("{}.handoff-key", b1.workspace_key())),
        &key,
    );

    let s0 = store.prepare_cut(&b1, 1_000).unwrap();
    let (_req, s1) = request_freeze(&mut store, dir.path(), &b1, s0.state_version, 1_100).unwrap();
    let frozen_line = format!(
        "nex-frozen-v1 {} {} {} {} {} 10 100 5 55\n",
        b1.workspace_key(),
        b1.generation(),
        b1.shadow_wid().hyphenated(),
        b1.cut_id().hyphenated(),
        b1.cut_epoch(),
    );
    write_private_file(
        &dir.path().join(format!("{}.frozen", b1.workspace_key())),
        &sign_line(&frozen_line, &key),
    );
    let (frozen, s2) =
        receive_frozen(&mut store, dir.path(), &b1, s1.state_version, 1_200).unwrap();

    let shadow_ev = ShadowReconcileReceipt {
        workspace_key: b1.workspace_key().to_owned(),
        generation: b1.generation().to_owned(),
        shadow_wid: b1.shadow_wid(),
        cut_id: b1.cut_id(),
        cut_epoch: b1.cut_epoch(),
        batch_id: hex_repeat('3', 64),
        commit_receipt_digest: hex_repeat('4', 64),
        full_projection_digest: hex_repeat('5', 64),
        checkpoint: frozen.checkpoint_summary(),
        scope: AuditScope::ShadowOnly,
        reconciled_at_ms: 1_300,
    };
    let s3 = store
        .record_shadow_reconciled(&b1, &shadow_ev, s2.state_version, 1_300)
        .unwrap();

    let sealed_batch_id = Uuid::new_v4();
    let mut seal = BusinessSealReceipt {
        workspace_key: b1.workspace_key().to_owned(),
        generation: b1.generation().to_owned(),
        shadow_wid: b1.shadow_wid(),
        business_app_wid: b1.business_app_wid,
        business_edge_wid: b1.business_edge_wid,
        cut_id: b1.cut_id(),
        cut_epoch: b1.cut_epoch(),
        db_identity: PgDbIdentity {
            database_oid: 16384,
            pg_system_id: 987_654_321,
        },
        sealed_batch_id,
        snapshot_digest: hex_repeat('1', 64),
        mapping_digest: hex_repeat('2', 64),
        frozen_checkpoint: frozen.checkpoint_summary(),
        sealed_verified_at_ms: 1_400,
        seal_receipt_digest: String::new(),
    };
    seal.seal_receipt_digest = seal.compute_digest().unwrap();
    let s4 = store
        .record_business_sealed(&b1, &seal, s3.state_version, 1_400)
        .unwrap();
    assert_eq!(s4.phase, HandoverPhase::BusinessSealed);

    // Skipping BusinessShadowPending straight to BusinessShadow or ActivePending is rejected.
    let shadow_dig = hex_repeat('a', 64);
    let active_dig = hex_repeat('b', 64);
    assert_eq!(
        store
            .record_business_shadow_entered(&b1, &shadow_dig, s4.state_version, 1_450)
            .err(),
        Some(Failure::Conflict)
    );
    assert_eq!(
        store
            .record_business_active_pending(&b1, &active_dig, s4.state_version, 1_450)
            .err(),
        Some(Failure::Conflict)
    );

    // BusinessSealed -> BusinessShadowPending -> BusinessShadow (both remain non-writing!).
    let s5 = store
        .record_business_shadow_pending(&b1, &shadow_dig, s4.state_version, 1_500)
        .unwrap();
    let r5 = store.assess_recovery(b1.workspace_key(), None).unwrap();
    assert!(!r5.write_authority_permitted);
    assert!(r5.ambiguous);
    assert_eq!(r5.action_required, RecoveryAction::ReconcileBusinessShadow);

    let s6 = store
        .record_business_shadow_entered(&b1, &shadow_dig, s5.state_version, 1_550)
        .unwrap();
    let r6 = store.assess_recovery(b1.workspace_key(), None).unwrap();
    assert!(!r6.write_authority_permitted);
    assert!(!r6.ambiguous);
    assert_eq!(
        r6.action_required,
        RecoveryAction::ActivateBusinessRustActive
    );

    // BusinessShadow -> BusinessActivePending -> SingleWriterAdmitted.
    let s7 = store
        .record_business_active_pending(&b1, &active_dig, s6.state_version, 1_600)
        .unwrap();
    let r7 = store.assess_recovery(b1.workspace_key(), None).unwrap();
    assert!(!r7.write_authority_permitted);
    assert!(r7.ambiguous);
    assert_eq!(r7.action_required, RecoveryAction::ReconcileBusinessActive);
    // Cannot blindly block an ambiguous BusinessActivePending cut without reconciling PG.
    assert_eq!(
        store
            .mark_blocked(&b1, Failure::UnknownCommit, s7.state_version, 1_610)
            .err(),
        Some(Failure::Conflict)
    );

    let s8 = store
        .record_business_active_entered(&b1, 0, &active_dig, s7.state_version, 1_650)
        .unwrap();
    assert_eq!(s8.phase, HandoverPhase::SingleWriterAdmitted);
    let r8 = store.assess_recovery(b1.workspace_key(), None).unwrap();
    assert!(r8.write_authority_permitted);
    assert_eq!(r8.action_required, RecoveryAction::ReadDualRustLeases);

    let entries = store
        .audit_log(b1.workspace_key(), Some(b1.cut_id()))
        .unwrap();
    assert_eq!(entries.len(), 9);
    assert_eq!(entries[5].event, AuditEventCode::BusinessShadowPending);
    assert_eq!(entries[6].event, AuditEventCode::BusinessShadowEntered);
    assert_eq!(entries[7].event, AuditEventCode::BusinessActivePending);
    assert_eq!(entries[8].event, AuditEventCode::SingleWriterAdmitted);
}

#[test]
fn validates_devices_handoff_report_and_dual_seal_evidence_strictly() {
    let mut report = make_ready_devices_report();
    let dig = authority::validate_devices_report_for_activation(&report).unwrap();
    assert_eq!(dig.len(), 64);

    // Any blocker, connected target device, pending external surface, or forbidden
    // shared surface execution blocks SHADOW -> RUST_ACTIVE.
    report.target.connected_devices = 1;
    assert_eq!(
        authority::validate_devices_report_for_activation(&report).err(),
        Some(Failure::Conflict)
    );
    report.target.connected_devices = 0;

    report.external_surfaces[1].execution_allowed = true;
    assert_eq!(
        authority::validate_devices_report_for_activation(&report).err(),
        Some(Failure::Permission)
    );
    report.external_surfaces[1].execution_allowed = false;

    report.blockers.push(HandoffBlocker {
        code: BlockerCode::PendingRoutines,
        surface: "routines",
        count: 1,
    });
    assert_eq!(
        authority::validate_devices_report_for_activation(&report).err(),
        Some(Failure::Conflict)
    );

    // Verify dual-scope seal validation rejects shadow DB OID collision or unsealed scope.
    let binding = make_handover_binding("user-ev", 'c', 2);
    let cp = make_checkpoint(&binding, 12, 8);
    let frozen = FrozenReceipt {
        binding: binding.shadow.clone(),
        checkpoint: cp.clone(),
        receipt_digest: hex_repeat('f', 64),
    };
    let shadow_rec = ShadowReconciliation {
        binding: binding.shadow.clone(),
        batch_kind: BatchKind::Baseline,
        base_checkpoint: None,
        checkpoint: cp.clone(),
        batch_id: hex_repeat('1', 64),
        target_commit_receipt: hex_repeat('2', 64),
        full_projection_digest: hex_repeat('3', 64),
        audit_scope: AuditScope::ShadowOnly,
        app_activation_permitted: false,
        expected_plan_digest: None,
    };
    let snap = hex_repeat('9', 64);
    let pub_batch = Uuid::new_v4();
    let pri_batch = Uuid::new_v4();
    let sealed = MaterializedEvidence {
        source_scope: SourceScope::SubAccount,
        cut_id: binding.cut_id(),
        cut_epoch: binding.cut_epoch(),
        edge_wid: binding.business_edge_wid,
        app_wid: binding.business_app_wid,
        shadow_wid: binding.shadow_wid(),
        checkpoint: cp,
        stage_digest: hex_repeat('8', 64),
        public_proof: make_sealed_scope_proof(
            binding.business_edge_wid,
            &binding,
            pub_batch,
            &snap,
            None,
        ),
        primary_proof: make_sealed_scope_proof(
            binding.business_app_wid,
            &binding,
            pri_batch,
            &snap,
            Some(hex_repeat('7', 64)),
        ),
        activated: false,
    };
    let target = TargetDatabase {
        socket: TempDirGuard::new("sock").path().to_path_buf(),
        port: 5432,
        database: format!("nexbot_{}", binding.cut_id().simple()),
        database_oid: 20_001,
        pg_system_id: 555_666,
        controller_role: "nex_ctrl".to_owned(),
        edge_wid: binding.business_edge_wid,
        app_wid: binding.business_app_wid,
        shadow_database_oid: Some(10_001),
        release: hex_repeat('4', 64),
    };
    let mapping = serde_json::to_vec(&(&target.release, &sealed)).unwrap();
    let mut seal_rec = BusinessSealReceipt {
        workspace_key: binding.workspace_key().to_owned(),
        generation: binding.generation().to_owned(),
        shadow_wid: binding.shadow_wid(),
        business_app_wid: binding.business_app_wid,
        business_edge_wid: binding.business_edge_wid,
        cut_id: binding.cut_id(),
        cut_epoch: binding.cut_epoch(),
        db_identity: PgDbIdentity {
            database_oid: target.database_oid,
            pg_system_id: target.pg_system_id,
        },
        sealed_batch_id: pri_batch,
        snapshot_digest: snap,
        mapping_digest: types::sha256_hex(&mapping),
        frozen_checkpoint: frozen.checkpoint_summary(),
        sealed_verified_at_ms: 5_000,
        seal_receipt_digest: String::new(),
    };
    seal_rec.seal_receipt_digest = seal_rec.compute_digest().unwrap();
    let summary = HandoverSummary {
        workspace_key: binding.workspace_key().to_owned(),
        generation: binding.generation().to_owned(),
        shadow_wid: binding.shadow_wid(),
        business_app_wid: binding.business_app_wid,
        business_edge_wid: binding.business_edge_wid,
        cut_id: binding.cut_id(),
        cut_epoch: binding.cut_epoch(),
        authority_epoch: 0,
        phase: HandoverPhase::BusinessSealed,
        state_version: 5,
        frozen_checkpoint: Some(frozen.checkpoint_summary()),
        shadow_batch_id: Some(shadow_rec.batch_id.clone()),
        shadow_full_projection_digest: Some(shadow_rec.full_projection_digest.clone()),
        business_db_identity: Some(seal_rec.db_identity),
        business_sealed_batch_id: Some(pri_batch),
        business_seal_digest: Some(seal_rec.seal_receipt_digest.clone()),
        shadow_phase_digest: None,
        active_phase_digest: None,
        admission_digest: None,
        last_failure: None,
        updated_at_ms: 5_000,
    };
    let (dig_ok, id_ok) = authority::validate_common_transition_evidence(
        &summary,
        &binding,
        &target,
        &sealed,
        &frozen,
        &shadow_rec,
        5_100,
    )
    .unwrap();
    assert_eq!(dig_ok, seal_rec.seal_receipt_digest);
    assert_eq!(id_ok, seal_rec.db_identity);

    let mut bad_target = target.clone();
    bad_target.shadow_database_oid = Some(target.database_oid);
    assert_eq!(
        authority::validate_common_transition_evidence(
            &summary,
            &binding,
            &bad_target,
            &sealed,
            &frozen,
            &shadow_rec,
            5_100,
        )
        .err(),
        Some(Failure::Binding)
    );
}

#[test]
fn builds_dual_rust_lease_proof_and_rejects_expired_mismatched_or_extra_leases() {
    let binding = make_handover_binding("user-lease", 'd', 3);
    let edge_boot = Uuid::new_v4();
    let app_boot = Uuid::new_v4();
    let now_ms = 100_000;
    let valid_rows = vec![
        authority::LeaseReadbackRow {
            wid: binding.business_edge_wid,
            phase: "RUST_ACTIVE".to_owned(),
            cut_id: binding.cut_id(),
            cut_epoch: binding.cut_epoch(),
            authority_epoch: 1,
            owner_boot: Some(edge_boot),
            lease_boot: Some(edge_boot),
            lease_epoch: Some(1),
            lease_until_ms: Some(now_ms + 14_000),
            lease_active: true,
        },
        authority::LeaseReadbackRow {
            wid: binding.business_app_wid,
            phase: "RUST_ACTIVE".to_owned(),
            cut_id: binding.cut_id(),
            cut_epoch: binding.cut_epoch(),
            authority_epoch: 2,
            owner_boot: Some(app_boot),
            lease_boot: Some(app_boot),
            lease_epoch: Some(2),
            lease_until_ms: Some(now_ms + 14_500),
            lease_active: true,
        },
    ];

    let proof =
        authority::build_rust_lease_proof(&binding, &valid_rows, 2, 2, 2, now_ms, now_ms).unwrap();
    assert_eq!(proof.edge_phase, LeasePhase::RustActive);
    assert_eq!(proof.app_phase, LeasePhase::RustActive);
    assert_eq!(proof.edge_owner_boot, edge_boot);
    assert_eq!(proof.app_owner_boot, app_boot);
    assert!(proof.unique_active_lease_verified);
    assert_eq!(proof.verified_at_ms, now_ms);

    // Extra lease in DB is rejected.
    assert_eq!(
        authority::build_rust_lease_proof(&binding, &valid_rows, 2, 3, 2, now_ms, now_ms).err(),
        Some(Failure::Conflict)
    );

    // Lease with less than MIN_LEASE_REMAINING_MS remaining is rejected.
    let mut expiring = valid_rows.clone();
    expiring[1].lease_until_ms = Some(now_ms + 5_000);
    assert_eq!(
        authority::build_rust_lease_proof(&binding, &expiring, 2, 2, 2, now_ms, now_ms).err(),
        Some(Failure::Conflict)
    );

    // Mismatched lease epoch vs authority epoch is rejected.
    let mut stale_epoch = valid_rows.clone();
    stale_epoch[0].lease_epoch = Some(99);
    assert_eq!(
        authority::build_rust_lease_proof(&binding, &stale_epoch, 2, 2, 2, now_ms, now_ms).err(),
        Some(Failure::Conflict)
    );

    // SHADOW phase is rejected for RustLeaseProof.
    let mut shadow_only = valid_rows;
    shadow_only[0].phase = "SHADOW".to_owned();
    assert_eq!(
        authority::build_rust_lease_proof(&binding, &shadow_only, 2, 2, 2, now_ms, now_ms).err(),
        Some(Failure::Conflict)
    );
}

#[test]
fn upgrades_v1_handover_db_seamlessly_and_rejects_unsafe_paths() {
    assert_eq!(
        HandoverStore::open(Path::new("relative-handover.db")).err(),
        Some(Failure::Permission)
    );
    let dir = TempDirGuard::new("persist-v2");
    let db_path = dir.path().join("forward-handover.db");
    let binding = make_handover_binding("user-persist", '7', 1);
    {
        let mut store = HandoverStore::open(&db_path).unwrap();
        let s = store.prepare_cut(&binding, 7_000).unwrap();
        assert_eq!(s.phase, HandoverPhase::Prepared);
    }
    let reopened = HandoverStore::open(&db_path).unwrap();
    let rec = reopened
        .assess_recovery(binding.workspace_key(), None)
        .unwrap();
    assert_eq!(rec.phase, HandoverPhase::Prepared);
    assert!(!rec.write_authority_permitted);

    // Verify seamless v1 -> v2 SQLite migration preserves BusinessSealed and enables SHADOW phases.
    let v1_path = dir.path().join("v1-handover.db");
    let b_v1 = make_handover_binding("user-v1", '8', 2);
    {
        let conn = rusqlite::Connection::open(&v1_path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE __nex_forward_handover_meta (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                version INTEGER NOT NULL CHECK (version = 1),
                kind TEXT NOT NULL CHECK (kind = 'nex_forward_handover')
            ) STRICT;
            INSERT INTO __nex_forward_handover_meta VALUES (1, 1, 'nex_forward_handover');
            CREATE TABLE handover_cuts (
                workspace_key TEXT NOT NULL CHECK (length(workspace_key) = 64),
                cut_id TEXT NOT NULL CHECK (length(cut_id) = 36),
                generation TEXT NOT NULL CHECK (length(generation) = 32),
                shadow_wid TEXT NOT NULL CHECK (length(shadow_wid) = 36),
                business_app_wid TEXT NOT NULL CHECK (length(business_app_wid) = 36),
                business_edge_wid TEXT NOT NULL CHECK (length(business_edge_wid) = 36),
                cut_epoch INTEGER NOT NULL CHECK (cut_epoch >= 1),
                authority_epoch INTEGER NOT NULL DEFAULT 0 CHECK (authority_epoch >= 0),
                is_active INTEGER NOT NULL CHECK (is_active IN (0, 1)),
                phase TEXT NOT NULL CHECK (phase IN (
                    'prepared', 'freeze_requested', 'frozen_verified',
                    'shadow_reconciled', 'business_sealed', 'single_writer_admitted', 'blocked'
                )),
                state_version INTEGER NOT NULL CHECK (state_version >= 1),
                request_digest TEXT,
                frozen_receipt_digest TEXT,
                frozen_core_schema INTEGER,
                frozen_core_seq INTEGER,
                frozen_runtime_schema INTEGER,
                frozen_runtime_seq INTEGER,
                shadow_batch_id TEXT,
                shadow_commit_receipt_digest TEXT,
                shadow_full_projection_digest TEXT,
                business_db_oid INTEGER,
                business_pg_system_id INTEGER,
                business_sealed_batch_id TEXT,
                business_snapshot_digest TEXT,
                business_mapping_digest TEXT,
                business_seal_digest TEXT,
                admission_digest TEXT,
                last_failure TEXT,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY (workspace_key, cut_id)
            ) STRICT;
            "#,
        )
        .unwrap();
        conn.execute(
            "INSERT INTO handover_cuts (
                workspace_key, cut_id, generation, shadow_wid, business_app_wid, business_edge_wid,
                cut_epoch, authority_epoch, is_active, phase, state_version,
                frozen_receipt_digest, frozen_core_schema, frozen_core_seq, frozen_runtime_schema, frozen_runtime_seq,
                business_db_oid, business_pg_system_id, business_sealed_batch_id, business_seal_digest,
                created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 2, 0, 1, 'business_sealed', 5,
                ?7, 10, 50, 5, 25, 20001, 123456, ?8, ?9, 1000, 5000)",
            rusqlite::params![
                b_v1.workspace_key(),
                b_v1.cut_id().hyphenated().to_string(),
                b_v1.generation(),
                b_v1.shadow_wid().hyphenated().to_string(),
                b_v1.business_app_wid.hyphenated().to_string(),
                b_v1.business_edge_wid.hyphenated().to_string(),
                hex_repeat('a', 64),
                Uuid::new_v4().hyphenated().to_string(),
                hex_repeat('b', 64),
            ],
        )
        .unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&v1_path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut upgraded = HandoverStore::open(&v1_path).unwrap();
    let s_up = upgraded
        .record_business_shadow_pending(&b_v1, &hex_repeat('c', 64), 5, 6_000)
        .unwrap();
    assert_eq!(s_up.phase, HandoverPhase::BusinessShadowPending);
    assert_eq!(s_up.state_version, 6);
}

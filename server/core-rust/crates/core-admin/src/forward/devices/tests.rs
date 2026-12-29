use super::*;
use crate::forward::{Checkpoint, Source, Watermark};
use core_store::postgres::fixture::isolated;
use ring::digest::{SHA256, digest as sha256_digest};
use rusqlite::Connection;
use sqlx::{Executor, postgres::PgPoolOptions};

use core_domain::site::config::ISSUER;
const SUBJECT: &str = "user-sub-001";
const AT_MS: i64 = 1_700_000_010_000;
const GRANTS_SQL: &str = include_str!("../../site/setup/grants.sql");

fn hex_of(ch: char, len: usize) -> String {
    std::iter::repeat_n(ch, len).collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let raw = sha256_digest(&SHA256, bytes);
    let mut out = String::with_capacity(64);
    for b in raw.as_ref() {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn test_scope(app_wid: Uuid, cut_id: Uuid, owner_boot: Uuid) -> HandoffScope {
    let workspace_key = progress::derive_workspace_key(ISSUER, SUBJECT).unwrap();
    HandoffScope {
        workspace_key,
        issuer: ISSUER.to_owned(),
        app_wid,
        cut_id,
        cut_epoch: 1,
        owner_boot,
        at_ms: AT_MS,
    }
}

fn test_binding(app_wid: Uuid, edge_wid: Uuid, cut_id: Uuid) -> handover::HandoverBinding {
    let workspace_key = progress::derive_workspace_key(ISSUER, SUBJECT).unwrap();
    handover::HandoverBinding {
        shadow: wire::Binding {
            workspace_key,
            generation: hex_of('1', 32),
            target_wid: Uuid::new_v4(),
            cut_id,
            cut_epoch: 1,
        },
        business_app_wid: app_wid,
        business_edge_wid: edge_wid,
    }
}

fn test_checkpoint(binding: &wire::Binding) -> Checkpoint {
    Checkpoint {
        core: Watermark {
            source: Source::Core,
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            schema_version: 1,
            seq: 10,
        },
        runtime: Watermark {
            source: Source::Runtime,
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            schema_version: 1,
            seq: 20,
        },
    }
}

fn test_verified_bundle(
    app_wid: Uuid,
    edge_wid: Uuid,
    cut_id: Uuid,
    with_socket_drain: bool,
) -> (
    handover::HandoverBinding,
    finalize::FrozenEvidence,
    routing::VerifiedHandoff,
    DrainEvidence,
) {
    let binding = test_binding(app_wid, edge_wid, cut_id);
    let cp = test_checkpoint(&binding.shadow);
    let frozen_sha = hex_of('f', 64);
    let frozen = finalize::FrozenEvidence {
        binding: binding.shadow.clone(),
        checkpoint: cp.clone(),
        frozen_at_ms: AT_MS,
        frozen_receipt_sha256: frozen_sha.clone(),
    };
    let handoff = routing::VerifiedHandoff {
        request: routing::FreezeRequestRecord {
            workspace_key: binding.workspace_key().to_owned(),
            generation: binding.generation().to_owned(),
            shadow_wid: binding.shadow_wid(),
            cut_id: binding.cut_id(),
            cut_epoch: binding.cut_epoch(),
        },
        frozen: routing::FrozenProofRecord {
            workspace_key: binding.workspace_key().to_owned(),
            generation: binding.generation().to_owned(),
            shadow_wid: binding.shadow_wid(),
            cut_id: binding.cut_id(),
            cut_epoch: binding.cut_epoch(),
            checkpoint: cp,
        },
        request_sha256: hex_of('e', 64),
        frozen_sha256: frozen_sha,
    };
    let drain = with_socket_drain.then(|| {
        SocketDrainProof::new(&binding, &frozen, AT_MS + 100, hex_of('9', 64)).expect("drain proof")
    });
    let evidence = DrainEvidence::from_verified_handoff(
        &handoff,
        &frozen,
        &binding,
        drain.as_ref(),
        ExternalExclusivity::none(),
    )
    .expect("verified evidence");
    (binding, frozen, handoff, evidence)
}

fn test_seal_receipt(
    binding: &handover::HandoverBinding,
    frozen: &finalize::FrozenEvidence,
    db_identity: handover::PgDbIdentity,
    sealed_batch_id: Uuid,
    snapshot_digest: &str,
) -> handover::BusinessSealReceipt {
    let mapping_digest = hex_of('7', 64);
    let frozen_cp = progress::CheckpointSummary {
        core_schema_version: frozen.checkpoint.core.schema_version,
        core_seq: frozen.checkpoint.core.seq,
        runtime_schema_version: frozen.checkpoint.runtime.schema_version,
        runtime_seq: frozen.checkpoint.runtime.seq,
    };
    let canonical = serde_json::json!([
        1_u8,
        binding.workspace_key(),
        binding.generation(),
        binding.shadow_wid().hyphenated().to_string(),
        binding.business_app_wid.hyphenated().to_string(),
        binding.business_edge_wid.hyphenated().to_string(),
        binding.cut_id().hyphenated().to_string(),
        binding.cut_epoch(),
        db_identity.database_oid,
        db_identity.pg_system_id,
        sealed_batch_id.hyphenated().to_string(),
        snapshot_digest,
        mapping_digest,
        frozen_cp.core_schema_version,
        frozen_cp.core_seq,
        frozen_cp.runtime_schema_version,
        frozen_cp.runtime_seq,
    ]);
    let seal_receipt_digest = sha256_hex(&serde_json::to_vec(&canonical).unwrap());
    handover::BusinessSealReceipt {
        workspace_key: binding.workspace_key().to_owned(),
        generation: binding.generation().to_owned(),
        shadow_wid: binding.shadow_wid(),
        business_app_wid: binding.business_app_wid,
        business_edge_wid: binding.business_edge_wid,
        cut_id: binding.cut_id(),
        cut_epoch: binding.cut_epoch(),
        db_identity,
        sealed_batch_id,
        snapshot_digest: snapshot_digest.to_owned(),
        mapping_digest,
        frozen_checkpoint: frozen_cp,
        sealed_verified_at_ms: AT_MS + 50,
        seal_receipt_digest,
    }
}

fn as_login(admin: &PgPool, login: &str) -> PgPool {
    let auth = format!("SET SESSION AUTHORIZATION {login}");
    PgPoolOptions::new()
        .max_connections(2)
        .after_connect(move |conn, _| {
            let auth = auth.clone();
            Box::pin(async move {
                conn.execute(auth.as_str()).await?;
                Ok(())
            })
        })
        .connect_lazy_with((*admin.connect_options()).clone())
}

fn seed_frozen_sqlite() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    let access_hash = hex_of('a', 64);
    let refresh_hash = hex_of('b', 64);
    let res_hash = hex_of('c', 64);
    db.execute_batch(&format!(
        "CREATE TABLE users(id TEXT PRIMARY KEY, status TEXT NOT NULL);
         CREATE TABLE workspaces(id TEXT PRIMARY KEY, owner_user_id TEXT NOT NULL, status TEXT NOT NULL);
         CREATE TABLE memberships(workspace_id TEXT NOT NULL, user_id TEXT NOT NULL, status TEXT NOT NULL, PRIMARY KEY(workspace_id, user_id));
         CREATE TABLE external_identities(id TEXT PRIMARY KEY, user_id TEXT NOT NULL, protocol TEXT NOT NULL, issuer TEXT NOT NULL, subject TEXT NOT NULL, status TEXT NOT NULL, revoked_at INTEGER);
         CREATE TABLE identity_provider(id INTEGER PRIMARY KEY, connected INTEGER NOT NULL, base_url TEXT NOT NULL, external_identity_id TEXT);
         CREATE TABLE deleted_subjects(issuer TEXT NOT NULL, subject TEXT NOT NULL, PRIMARY KEY(issuer, subject));
         CREATE TABLE devices(id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, name TEXT NOT NULL, platform TEXT NOT NULL, protocol_version TEXT NOT NULL, status TEXT NOT NULL, capabilities_json TEXT NOT NULL, last_seen_at INTEGER, created_at INTEGER NOT NULL, revoked_at INTEGER, version INTEGER NOT NULL, session_id TEXT, machine_id TEXT);
         CREATE TABLE device_credentials(id TEXT PRIMARY KEY, device_id TEXT NOT NULL, family_id TEXT NOT NULL, generation INTEGER NOT NULL, access_hash TEXT NOT NULL, refresh_hash TEXT NOT NULL, status TEXT NOT NULL, issued_at INTEGER NOT NULL, access_expires_at INTEGER NOT NULL, refresh_idle_expires_at INTEGER NOT NULL, family_expires_at INTEGER NOT NULL);
         CREATE TABLE device_local_grants(device_id TEXT NOT NULL, local_grant_id TEXT NOT NULL, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, policy_version INTEGER NOT NULL, scope_json TEXT NOT NULL, status TEXT NOT NULL, reported_at INTEGER NOT NULL, PRIMARY KEY(device_id, local_grant_id));
         CREATE TABLE device_grants(id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, bot_id TEXT NOT NULL, device_id TEXT NOT NULL, local_grant_id TEXT NOT NULL, local_policy_version INTEGER NOT NULL, scope_json TEXT NOT NULL, status TEXT NOT NULL, created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, version INTEGER NOT NULL);
         CREATE TABLE device_calls(id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, bot_id TEXT NOT NULL, target_kind TEXT NOT NULL, device_id TEXT NOT NULL, grant_id TEXT NOT NULL, local_grant_id TEXT NOT NULL, grant_version INTEGER NOT NULL, local_policy_version INTEGER NOT NULL, status TEXT NOT NULL, delivery_count INTEGER NOT NULL, lease_seq INTEGER NOT NULL, lease_issued_at INTEGER, lease_expires_at INTEGER, deadline_at INTEGER NOT NULL, result_hash TEXT, result_json TEXT, received_at INTEGER, created_at INTEGER NOT NULL, version INTEGER NOT NULL, result_in_tool INTEGER NOT NULL, wire_hash TEXT);
         CREATE TABLE device_resource_leases(device_id TEXT NOT NULL, resource TEXT NOT NULL, task_id TEXT NOT NULL, acquired_at INTEGER NOT NULL, PRIMARY KEY(device_id, resource));
         CREATE TABLE tool_calls(id TEXT PRIMARY KEY, workspace_id TEXT NOT NULL, owner_user_id TEXT NOT NULL, bot_id TEXT NOT NULL, target_kind TEXT NOT NULL, target_id TEXT NOT NULL, result_json TEXT, result_hash TEXT);
         CREATE TABLE cli_agent_sessions(key TEXT PRIMARY KEY, device_id TEXT NOT NULL, engine TEXT NOT NULL, state TEXT NOT NULL);
         CREATE TABLE cli_agent_workbench(id TEXT PRIMARY KEY, session_key TEXT, device_id TEXT, deleted_at INTEGER, pending_handoff_json TEXT);
         CREATE TABLE cli_agent_ops(id TEXT PRIMARY KEY, device_id TEXT NOT NULL, session_key TEXT, op TEXT NOT NULL, status TEXT NOT NULL);
         CREATE TABLE cli_agent_outbox(id TEXT PRIMARY KEY, workbench_id TEXT NOT NULL, session_key TEXT NOT NULL, status TEXT NOT NULL);
         CREATE TABLE cli_agent_send_requests(request_id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, outbox_id TEXT);
         CREATE TABLE cli_agent_requests(id TEXT PRIMARY KEY, session_key TEXT NOT NULL, status TEXT NOT NULL, expires_at INTEGER NOT NULL);
         CREATE TABLE cli_agent_abandoned_starts(op_id TEXT PRIMARY KEY, device_id TEXT NOT NULL, session_key TEXT, stopped INTEGER NOT NULL);
         CREATE TABLE agent_routines(id TEXT PRIMARY KEY, enabled INTEGER NOT NULL, deleted_at INTEGER);
         CREATE TABLE cli_summary_settings(id INTEGER PRIMARY KEY, connection_id TEXT, model TEXT);

         INSERT INTO users VALUES('local-owner', 'active');
         INSERT INTO workspaces VALUES('personal', 'local-owner', 'active');
         INSERT INTO memberships VALUES('personal', 'local-owner', 'active');
         INSERT INTO external_identities VALUES('ext-1', 'local-owner', 'native-v1', '{ISSUER}', '{SUBJECT}', 'active', NULL);
         INSERT INTO identity_provider VALUES(1, 1, '{ISSUER}', 'ext-1');
         INSERT INTO devices VALUES('dev-1', 'personal', 'local-owner', 'Workstation', 'windows', '1', 'bound', '{{}}', 1700000000000, 1700000000000, NULL, 1, NULL, 'mach-1');
         INSERT INTO device_credentials VALUES('cred-1', 'dev-1', 'fam-1', 1, '{access_hash}', '{refresh_hash}', 'active', 1700000000000, 1700009000000, 1700009000000, 1700090000000);
         INSERT INTO device_local_grants VALUES('dev-1', 'shared', 'personal', 'local-owner', 1, '{{}}', 'active', 1700000000000);
         INSERT INTO device_grants VALUES('grant-1', 'personal', 'local-owner', 'bot-1', 'dev-1', 'shared', 1, '{{}}', 'active', 1700000000000, 1700090000000, 1);
         INSERT INTO tool_calls VALUES('call-done', 'personal', 'local-owner', 'bot-1', 'device', 'dev-1', '{{\"ok\":true}}', '{res_hash}');
         INSERT INTO device_calls VALUES('call-done', 'personal', 'local-owner', 'bot-1', 'device', 'dev-1', 'grant-1', 'shared', 1, 1, 'succeeded', 1, 1, 1700000000000, 1700000010000, 1700000060000, '{res_hash}', 'null', 1700000005000, 1700000000000, 1, 1, NULL);
         INSERT INTO device_calls VALUES('call-unk', 'personal', 'local-owner', 'bot-1', 'device', 'dev-1', 'grant-1', 'shared', 1, 1, 'unknown', 1, 1, 1700000000000, 1700000010000, 1700000060000, NULL, 'null', NULL, 1700000000000, 1, 0, NULL);
         INSERT INTO cli_agent_sessions VALUES('sess-1', 'dev-1', 'claude', 'idle');
         INSERT INTO cli_agent_ops VALUES('op-1', 'dev-1', 'sess-1', 'send', 'succeeded');
         INSERT INTO cli_agent_ops VALUES('op-2', 'dev-1', 'sess-1', 'send', 'unknown');
         INSERT INTO cli_agent_send_requests VALUES('req-1', 'fp-1', 'out-1');
         INSERT INTO cli_agent_outbox VALUES('out-1', 'wb-1', 'sess-1', 'confirmed');
         INSERT INTO cli_agent_requests VALUES('apr-1', 'sess-1', 'pending', 1700090000000);
         INSERT INTO agent_routines VALUES('rt-1', 1, NULL);
         INSERT INTO cli_summary_settings VALUES(1, 'conn-1', 'gpt-4o-mini');"
    ))
    .unwrap();
    db
}

#[test]
fn redacted_debug_never_leaks_credentials_or_identities() {
    let app_wid = Uuid::new_v4();
    let edge_wid = Uuid::new_v4();
    let cut_id = Uuid::new_v4();
    let scope = test_scope(app_wid, cut_id, Uuid::nil());
    let (binding, frozen, _, evidence) = test_verified_bundle(app_wid, edge_wid, cut_id, true);
    let access_hex = hex_of('a', 64);
    let access_bytes = decode_hex_32(&access_hex).unwrap();
    let cred = RoutableCredential {
        device_id: "dev-secret-99".to_owned(),
        access_hash: access_bytes,
        version: 1,
        expires_at: AT_MS + 10_000,
    };
    let query = DeviceSessionQuery {
        device_id: "dev-secret-99".to_owned(),
        credential_id: "cred-secret-77".to_owned(),
        credential_generation: 2,
        connection: Uuid::new_v4(),
        session_key: Some("sess-secret-88".to_owned()),
        at_ms: AT_MS,
    };
    let db_pin = BusinessDbPin {
        database: "nexbot_secret_db_01".to_owned(),
        database_oid: 1001,
        pg_system_id: 99_999,
        shadow_database_oid: 2002,
    };
    let drain = SocketDrainProof::new(&binding, &frozen, AT_MS + 10, hex_of('9', 64)).unwrap();
    let seal = test_seal_receipt(
        &binding,
        &frozen,
        db_pin.db_identity(),
        Uuid::new_v4(),
        &hex_of('5', 64),
    );
    let req = ShadowReadinessRequest {
        binding: binding.clone(),
        frozen,
        seal,
        gateway_batch: Uuid::new_v4(),
        gateway_source_hash: hex_of('3', 64),
        workspace_prepared_hash: hex_of('4', 64),
        target_db: db_pin.clone(),
        issuer: ISSUER.to_owned(),
        evidence,
    };
    let db = seed_frozen_sqlite();
    let audit = inspect_frozen_source(&db, &scope, &evidence).unwrap();

    let combined =
        format!("{scope:?} | {cred:?} | {query:?} | {db_pin:?} | {drain:?} | {req:?} | {audit:?}");
    for forbidden in [
        scope.workspace_key.as_str(),
        ISSUER,
        SUBJECT,
        "dev-secret-99",
        "cred-secret-77",
        "sess-secret-88",
        "nexbot_secret_db_01",
        &access_hex,
    ] {
        assert!(
            !combined.contains(forbidden),
            "Debug output leaked sensitive marker"
        );
    }
}

#[test]
fn shadow_readiness_request_validation_and_exclusivity_gates() {
    let app_wid = Uuid::new_v4();
    let edge_wid = Uuid::new_v4();
    let cut_id = Uuid::new_v4();
    let (binding, frozen, handoff, evidence) =
        test_verified_bundle(app_wid, edge_wid, cut_id, true);

    // Forbidden business DB names or shadow OID collision fail closed.
    for bad_name in [
        "nex_forward_shadow",
        "test_canary_01",
        "postgres",
        "nex_core",
        "nex_drill",
    ] {
        let pin = BusinessDbPin {
            database: bad_name.to_owned(),
            database_oid: 1001,
            pg_system_id: 55_555,
            shadow_database_oid: 2002,
        };
        assert_eq!(pin.validate().err(), Some(Failure::Binding));
    }
    let same_oid = BusinessDbPin {
        database: "nexbot_cut_clean".to_owned(),
        database_oid: 1001,
        pg_system_id: 55_555,
        shadow_database_oid: 1001,
    };
    assert_eq!(same_oid.validate().err(), Some(Failure::Binding));

    // External channels are disabled by default.
    let ex = ExternalExclusivity::none();
    assert!(!ex.routines());
    assert!(!ex.private_feishu());
    assert!(!ex.wecom());
    assert!(!ex.apns());
    assert!(!ex.connectors_oauth());

    let sealed_batch_id = Uuid::new_v4();
    // DrainEvidence without SocketDrainProof stays undrained (never fakes drained).
    let undrained = DrainEvidence::from_verified_handoff(
        &handoff,
        &frozen,
        &binding,
        None,
        ExternalExclusivity::none(),
    )
    .expect("undrained evidence builds cleanly");
    assert!(undrained.frozen_fence_verified());
    assert!(!undrained.old_device_sockets_drained());

    // Mismatched handoff digest fails closed.
    let mut bad_handoff = handoff.clone();
    bad_handoff.frozen_sha256 = hex_of('0', 64);
    assert_eq!(
        DrainEvidence::from_verified_handoff(
            &bad_handoff,
            &frozen,
            &binding,
            None,
            ExternalExclusivity::none(),
        )
        .err(),
        Some(Failure::Binding)
    );

    // Valid ShadowReadinessRequest passes validation; tampered seal fails.
    let good_pin = BusinessDbPin {
        database: "nexbot_cut_clean".to_owned(),
        database_oid: 1001,
        pg_system_id: 55_555,
        shadow_database_oid: 2002,
    };
    let seal = test_seal_receipt(
        &binding,
        &frozen,
        good_pin.db_identity(),
        sealed_batch_id,
        &hex_of('5', 64),
    );
    let mut req = ShadowReadinessRequest {
        binding,
        frozen,
        seal,
        gateway_batch: Uuid::new_v4(),
        gateway_source_hash: hex_of('3', 64),
        workspace_prepared_hash: hex_of('4', 64),
        target_db: good_pin,
        issuer: ISSUER.to_owned(),
        evidence,
    };
    req.validate().expect("valid shadow readiness request");
    req.seal.db_identity.database_oid = 9999;
    assert!(req.validate().is_err());
}

#[test]
fn frozen_source_inspect_validates_owner_receipts_agent_and_external_gates() {
    let db = seed_frozen_sqlite();
    let app_wid = Uuid::new_v4();
    let edge_wid = Uuid::new_v4();
    let cut_id = Uuid::new_v4();
    let scope = test_scope(app_wid, cut_id, Uuid::nil());
    let (_, _, _, evidence) = test_verified_bundle(app_wid, edge_wid, cut_id, true);

    let audit = inspect_frozen_source(&db, &scope, &evidence).expect("clean source audit");
    assert!(
        audit.blockers.is_empty(),
        "unexpected blockers: {:?}",
        audit.blockers
    );
    assert_eq!(audit.summary.bound_devices, 1);
    assert_eq!(audit.summary.routable_credentials, 1);
    assert_eq!(audit.summary.terminal_device_calls, 1);
    assert_eq!(audit.summary.unknown_device_calls, 1);
    assert_eq!(audit.summary.agent_sessions, 1);
    assert_eq!(audit.summary.agent_terminal_ops, 1);
    assert_eq!(audit.summary.agent_unknown_ops, 1);
    assert_eq!(audit.summary.agent_send_receipts, 1);
    assert_eq!(audit.summary.agent_pending_approvals, 1);

    // Non-exclusive routines must remain KeepDisabled (execution_allowed = false).
    let rt = audit
        .external_surfaces
        .iter()
        .find(|s| s.surface == "routines")
        .expect("routines surface");
    assert_eq!(rt.disposition, ExternalDisposition::KeepDisabled);
    assert!(!rt.execution_allowed);

    // Auto CLI summaries are always UnsupportedDisabled.
    let summary_surface = audit
        .external_surfaces
        .iter()
        .find(|s| s.surface == "cli_auto_summary")
        .expect("cli_auto_summary surface");
    assert_eq!(
        summary_surface.disposition,
        ExternalDisposition::UnsupportedDisabled
    );
    assert!(!summary_surface.execution_allowed);

    // Wrong workspace_key fails closed with Binding.
    let mut bad_scope = scope.clone();
    bad_scope.workspace_key = hex_of('0', 64);
    assert_eq!(
        inspect_frozen_source(&db, &bad_scope, &evidence).err(),
        Some(Failure::Binding)
    );

    // Active device call, missing tool body, resource lease, abandoned start, and unsettled op all block.
    db.execute_batch(
        "INSERT INTO device_resource_leases VALUES('dev-1', 'screen', 'task-1', 1700000001000);
         INSERT INTO cli_agent_abandoned_starts VALUES('ab-1', 'dev-1', NULL, 0);
         INSERT INTO cli_agent_ops VALUES('op-sent', 'dev-1', 'sess-1', 'send', 'sent');
         UPDATE device_calls SET result_json = '{\"secret\":\"do-not-leak\"}', result_in_tool = 0 WHERE id = 'call-unk';",
    )
    .unwrap();
    let blocked = inspect_frozen_source(&db, &scope, &evidence).expect("blocked audit");
    assert!(
        blocked
            .blockers
            .iter()
            .any(|b| b.code == BlockerCode::MissingToolResultBodies)
    );
    assert!(
        blocked
            .blockers
            .iter()
            .any(|b| b.code == BlockerCode::ActiveDeviceResourceLeases)
    );
    assert!(
        blocked
            .blockers
            .iter()
            .any(|b| b.code == BlockerCode::UnstoppedAbandonedStarts)
    );
    assert!(
        blocked
            .blockers
            .iter()
            .any(|b| b.code == BlockerCode::AgentUnsettledOps)
    );
    // Serialized report never leaks secret bodies or subject strings.
    let rendered = serde_json::to_string(&blocked.blockers).unwrap();
    assert!(!rendered.contains("do-not-leak"));
    assert!(!rendered.contains(SUBJECT));
}

#[tokio::test]
async fn target_parity_quarantine_and_agent_session_authority_under_rls() {
    isolated(|db| async move {
        let core_db = seed_frozen_sqlite();
        let scope = test_scope(db.wid, db.cut, Uuid::nil());
        let (_, _, _, evidence) = test_verified_bundle(db.wid, Uuid::new_v4(), db.cut, true);

        // Claim a real runtime lease via control.claim (never bypasses authority/RLS).
        let boot = Uuid::new_v4();
        let mut seed_tx = db.runtime.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid', $1, true)")
            .bind(db.wid.to_string())
            .execute(&mut *seed_tx)
            .await
            .unwrap();
        let epoch: i64 = sqlx::query_scalar("SELECT control.claim($1, 1, $2)")
            .bind(db.cut)
            .bind(boot)
            .fetch_one(&mut *seed_tx)
            .await
            .unwrap();
        sqlx::query("SELECT control.bind_writer($1, 1, $2, $3)")
            .bind(db.cut)
            .bind(boot)
            .bind(epoch)
            .execute(&mut *seed_tx)
            .await
            .unwrap();

        let lease = RuntimeLease {
            app_wid: db.wid,
            cut_id: db.cut,
            cut_epoch: 1,
            owner_boot: boot,
            owner_epoch: epoch,
        };

        // Seed formal PG rows inside the real lease-bound runtime transaction.
        let access_hash = hex_of('a', 64);
        let refresh_hash = hex_of('b', 64);
        let res_hash = hex_of('c', 64);
        let arg_hash_1 = hex_of('d', 64);
        let arg_hash_2 = hex_of('e', 64);
        let stale_conn = Uuid::new_v4();

        sqlx::query("INSERT INTO app.sync_head(wid, boot_id) VALUES ($1, $2)")
            .bind(db.wid)
            .bind(boot)
            .execute(&mut *seed_tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO app.users(wid, id, status) VALUES ($1, 'local-owner', 'active')")
            .bind(db.wid)
            .execute(&mut *seed_tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO app.memberships(wid, workspace_id, user_id, status)
             VALUES ($1, 'personal', 'local-owner', 'active')",
        )
        .bind(db.wid)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.bots(wid, id, owner_user_id, status)
             VALUES ($1, 'bot-1', 'local-owner', 'active')",
        )
        .bind(db.wid)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.conversations(wid, id, bot_id, owner_user_id, status)
             VALUES ($1, 'conv-1', 'bot-1', 'local-owner', 'open')",
        )
        .bind(db.wid)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.tasks(wid, id, bot_id, owner_user_id, conversation_id, status, created_at, deadline_at, ended_at, workspace_id)
             VALUES ($1, 'task-1', 'bot-1', 'local-owner', 'conv-1', 'succeeded', 1700000000000, 1700000060000, 1700000005000, 'personal')",
        )
        .bind(db.wid)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.task_runs(wid, id, task_id, workspace_id, owner_user_id, conversation_id, bot_id, runtime_session_id, run_no, worker_instance_id, model_connection_id, model_connection_version, model_id, status, started_at, ended_at)
             VALUES ($1, 'run-1', 'task-1', 'personal', 'local-owner', 'conv-1', 'bot-1', 'rs-1', 1, 'worker-1', 'conn-1', 1, 'model-1', 'ended', 1700000000000, 1700000005000)",
        )
        .bind(db.wid)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.tool_calls(wid, id, task_id, run_id, workspace_id, owner_user_id, conversation_id, bot_id, runtime_session_id, assistant_entry_id, provider_tool_call_id, tool_name, tool_version, target_kind, target_id, arguments_json, canonical_envelope, argument_hash, status, result_json, result_hash, created_at)
             VALUES
               ($1, 'call-done', 'task-1', 'run-1', 'personal', 'local-owner', 'conv-1', 'bot-1', 'rs-1', 'ae-1', 'ptc-1', 'device.info', '1', 'device', 'dev-1', '{}', '{}', $2, 'succeeded', '{\"ok\":true}', $3, 1700000000000),
               ($1, 'call-unk', 'task-1', 'run-1', 'personal', 'local-owner', 'conv-1', 'bot-1', 'rs-1', 'ae-2', 'ptc-2', 'device.info', '1', 'device', 'dev-1', '{}', '{}', $4, 'unknown', NULL, NULL, 1700000000000)",
        )
        .bind(db.wid)
        .bind(&arg_hash_1)
        .bind(&res_hash)
        .bind(&arg_hash_2)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.devices(wid, id, workspace_id, owner_user_id, name, platform, protocol_version, status, capabilities_json, last_seen_at, created_at, revoked_at, version, session_id, machine_id, connection)
             VALUES ($1, 'dev-1', 'personal', 'local-owner', 'Workstation', 'windows', '1', 'bound', '{}', 1700000000000, 1700000000000, NULL, 1, NULL, 'mach-1', $2)",
        )
        .bind(db.wid)
        .bind(stale_conn)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.device_credentials(wid, id, device_id, family_id, generation, access_hash, refresh_hash, status, issued_at, access_expires_at, refresh_idle_expires_at, family_expires_at)
             VALUES ($1, 'cred-1', 'dev-1', 'fam-1', 1, $2, $3, 'active', 1700000000000, 1700009000000, 1700009000000, 1700090000000)",
        )
        .bind(db.wid)
        .bind(&access_hash)
        .bind(&refresh_hash)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.device_local_grants(wid, device_id, local_grant_id, workspace_id, owner_user_id, policy_version, scope_json, status, reported_at)
             VALUES ($1, 'dev-1', 'shared', 'personal', 'local-owner', 1, '{}', 'active', 1700000000000)",
        )
        .bind(db.wid)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.device_grants(wid, id, workspace_id, owner_user_id, bot_id, device_id, local_grant_id, local_policy_version, scope_json, status, created_at, expires_at, version)
             VALUES ($1, 'grant-1', 'personal', 'local-owner', 'bot-1', 'dev-1', 'shared', 1, '{}', 'active', 1700000000000, 1700090000000, 1)",
        )
        .bind(db.wid)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.device_calls(wid, id, workspace_id, owner_user_id, bot_id, target_kind, device_id, grant_id, local_grant_id, grant_version, local_policy_version, status, delivery_count, lease_seq, lease_issued_at, lease_expires_at, deadline_at, result_hash, result_json, received_at, created_at, version, result_in_tool, wire_hash, legacy_unknown)
             VALUES
               ($1, 'call-done', 'personal', 'local-owner', 'bot-1', 'device', 'dev-1', 'grant-1', 'shared', 1, 1, 'succeeded', 1, 1, 1700000000000, 1700000010000, 1700000060000, $2, 'null', 1700000005000, 1700000000000, 1, true, NULL, false),
               ($1, 'call-unk', 'personal', 'local-owner', 'bot-1', 'device', 'dev-1', 'grant-1', 'shared', 1, 1, 'unknown', 1, 1, 1700000000000, 1700000010000, 1700000060000, NULL, 'null', NULL, 1700000000000, 1, false, NULL, true)",
        )
        .bind(db.wid)
        .bind(&res_hash)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_sessions(wid, key, device_id, engine, native_id, config_dir, cwd, state, last_activity_at, first_seen_at, updated_at)
             VALUES ($1, 'sess-1', 'dev-1', 'claude', 'nat-1', '/cfg', '/work', 'idle', 1700000000000, 1700000000000, 1700000000000)",
        )
        .bind(db.wid)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_workbench(wid, id, session_key, device_id, engine, created_at, updated_at)
             VALUES ($1, 'wb-1', 'sess-1', 'dev-1', 'claude', 1700000000000, 1700000000000)",
        )
        .bind(db.wid)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_ops(wid, id, device_id, session_key, op, args_json, status, created_by, created_at)
             VALUES
               ($1, 'op-1', 'dev-1', 'sess-1', 'send', '{}', 'succeeded', 'local-owner', 1700000000000),
               ($1, 'op-2', 'dev-1', 'sess-1', 'send', '{}', 'unknown', 'local-owner', 1700000000000)",
        )
        .bind(db.wid)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_send_requests(wid, request_id, fingerprint, outbox_id, created_at)
             VALUES ($1, 'req-1', 'fp-1', 'out-1', 1700000000000)",
        )
        .bind(db.wid)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_outbox(wid, id, workbench_id, session_key, seq, client_message_id, request_id, body, delivery, status, created_at, updated_at)
             VALUES ($1, 'out-1', 'wb-1', 'sess-1', 1, 'cm-1', 'req-1', 'cipher', 'send', 'confirmed', 1700000000000, 1700000000000)",
        )
        .bind(db.wid)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_agent_requests(wid, id, session_key, kind, tool, summary_json, status, created_at, expires_at)
             VALUES ($1, 'apr-1', 'sess-1', 'permission', 'bash', '{}', 'pending', 1700000000000, 1700090000000)",
        )
        .bind(db.wid)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO app.cli_summary_settings(wid, id, connection_id, model, version)
             VALUES ($1, 1, 'conn-1', 'gpt-4o-mini', 1)",
        )
        .bind(db.wid)
        .execute(&mut *seed_tx)
        .await
        .unwrap();
        seed_tx.commit().await.unwrap();

        // Before quarantine: stale connection & enabled auto-summary block readiness.
        let before = verify_handoff(core_db, &db.shadow, None, &scope, None, &evidence)
            .await
            .expect("before quarantine verify");
        assert!(!before.ready);
        assert!(before.has_blocker(BlockerCode::TargetDevicesAlreadyConnected));
        assert!(before.has_blocker(BlockerCode::UnsupportedAutoSummaryEnabled));
        assert!(before.has_blocker(BlockerCode::EdgeDeviceRouteMissing));

        // Shadow role cannot run quarantine_external_executors (must be runtime with lease).
        let policy = QuarantinePolicy::from_exclusivity(evidence.exclusivity());
        assert_eq!(
            quarantine_external_executors(&db.shadow, &lease, &policy)
                .await
                .err(),
            Some(Failure::Permission)
        );

        // Runtime with active lease clears stale connections and disables auto-summary cleanly.
        let quarantined = quarantine_external_executors(&db.runtime, &lease, &policy)
            .await
            .expect("quarantine under lease");
        assert_eq!(quarantined.cleared_device_connections, 1);
        assert_eq!(quarantined.disabled_cli_summaries, 1);

        // Bind a fresh target connection via protected runtime transaction and verify session authority.
        let target_conn = Uuid::new_v4();
        let mut conn_tx = db.runtime.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid', $1, true)")
            .bind(db.wid.to_string())
            .execute(&mut *conn_tx)
            .await
            .unwrap();
        sqlx::query("SELECT control.bind_writer($1, 1, $2, $3)")
            .bind(db.cut)
            .bind(boot)
            .bind(epoch)
            .execute(&mut *conn_tx)
            .await
            .unwrap();
        sqlx::query("UPDATE app.devices SET connection = $2 WHERE wid = $1 AND id = 'dev-1'")
            .bind(db.wid)
            .bind(target_conn)
            .execute(&mut *conn_tx)
            .await
            .unwrap();
        conn_tx.commit().await.unwrap();

        let wrong_conn = verify_agent_session_authority(
            &db.shadow,
            &scope,
            &DeviceSessionQuery {
                device_id: "dev-1".to_owned(),
                credential_id: "cred-1".to_owned(),
                credential_generation: 1,
                connection: Uuid::new_v4(),
                session_key: Some("sess-1".to_owned()),
                at_ms: AT_MS,
            },
        )
        .await
        .expect("wrong connection check");
        assert!(wrong_conn.can_list_and_query);
        assert!(!wrong_conn.can_send_or_approve);

        let auth = verify_agent_session_authority(
            &db.shadow,
            &scope,
            &DeviceSessionQuery {
                device_id: "dev-1".to_owned(),
                credential_id: "cred-1".to_owned(),
                credential_generation: 1,
                connection: target_conn,
                session_key: Some("sess-1".to_owned()),
                at_ms: AT_MS,
            },
        )
        .await
        .expect("agent session authority");
        assert!(auth.can_list_and_query);
        assert!(auth.can_send_or_approve);
        assert_eq!(auth.terminal_ops, 1);
        assert_eq!(auth.unknown_ops, 1);
        assert_eq!(auth.send_receipts, 1);
        assert_eq!(auth.pending_approvals, 1);
    })
    .await;
}

#[tokio::test]
async fn dual_shadow_readiness_verifies_controller_shadow_reauth_and_blocks_violations() {
    isolated(|db| async move {
        let admin = db.admin.clone();
        let dbname: String = sqlx::query_scalar("SELECT current_database()::text")
            .fetch_one(&admin)
            .await
            .unwrap();
        assert!(dbname.starts_with("core_test_") || dbname.starts_with("test_core_"));
        let prefix = format!("rd{}_", Uuid::new_v4().simple());
        let edge_wid = Uuid::new_v4();
        let app_wid = db.wid;
        let cut_id = db.cut;
        let workspace_key = progress::derive_workspace_key(ISSUER, SUBJECT).unwrap();

        // Install real site grants (controller, shadow, edge, runtime, import_edge, import_workspace).
        admin
            .execute("DELETE FROM control.principal; DELETE FROM control.authority; DELETE FROM control.workspace")
            .await
            .unwrap();
        let grants = GRANTS_SQL
            .replace("nex_core", &dbname)
            .replace("nex_", &prefix)
            .replace(
                "inet_server_addr() IS NOT NULL",
                "coalesce(inet_server_addr() NOT IN (inet '127.0.0.1',inet '::1'),false)",
            )
            .replace("@MAIN@", &app_wid.to_string())
            .replace("@EDGE@", &edge_wid.to_string())
            .replace("@KEY@", &workspace_key)
            .replace("@CORE@", "public");
        admin.execute(grants.as_str()).await.expect("site grants");

        let controller_pool = as_login(&admin, &format!("{prefix}controller"));
        let shadow_pool = as_login(&admin, &format!("{prefix}shadow"));
        let import_edge_pool = as_login(&admin, &format!("{prefix}import_edge"));
        let import_app_pool = as_login(&admin, &format!("{prefix}import_workspace"));

        let test_result = tokio::spawn({
            let admin = admin.clone();
            let controller_pool = controller_pool.clone();
            let shadow_pool = shadow_pool.clone();
            let import_edge_pool = import_edge_pool.clone();
            let import_app_pool = import_app_pool.clone();
            let dbname = dbname.clone();
            async move {
                let (pg_system_id, database_oid): (i64, i64) = sqlx::query_as(
                    "SELECT system_identifier, oid::bigint
                     FROM pg_catalog.pg_control_system(), pg_catalog.pg_database
                     WHERE datname = current_database()",
                )
                .fetch_one(&controller_pool)
                .await
                .unwrap();

                // Move both G and W to IMPORTING for exact (cut_id, cut_epoch=1).
                sqlx::query(
                    "UPDATE control.authority
                     SET phase = 'IMPORTING', cut_id = $1, cut_epoch = 1, owner_boot = NULL
                     WHERE wid IN ($2, $3)",
                )
                .bind(cut_id)
                .bind(edge_wid)
                .bind(app_wid)
                .execute(&controller_pool)
                .await
                .unwrap();

                let snapshot_hex = hex_of('5', 64);
                let snapshot_bytes = decode_hex_32(&snapshot_hex).unwrap();
                let access_hash = hex_of('a', 64);
                let access_bytes = decode_hex_32(&access_hash).unwrap();
                let refresh_hash = hex_of('b', 64);
                let res_hash = hex_of('c', 64);
                let arg_hash_1 = hex_of('d', 64);
                let arg_hash_2 = hex_of('e', 64);

                // Seed G via real import_edge batch and seal it (auto-retires import_edge).
                let mut g_tx = import_edge_pool.begin().await.unwrap();
                sqlx::query("SELECT set_config('app.wid', $1, true)")
                    .bind(edge_wid.to_string())
                    .execute(&mut *g_tx)
                    .await
                    .unwrap();
                let g_batch: Uuid =
                    sqlx::query_scalar("SELECT control.start_batch($1, 'public:512')")
                        .bind(&snapshot_bytes)
                        .fetch_one(&mut *g_tx)
                        .await
                        .unwrap();
                sqlx::query("SELECT control.bind_batch($1)")
                    .bind(g_batch)
                    .execute(&mut *g_tx)
                    .await
                    .unwrap();
                sqlx::query(
                    "INSERT INTO control.users(wid, id, display_name, status, created_at, version)
                     VALUES ($1, 'local-owner', 'Owner', 'active', 1700000000000, 1)",
                )
                .bind(edge_wid)
                .execute(&mut *g_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO control.workspaces(wid, id, core_id, singleton, owner_user_id, name, status, created_at, version)
                     VALUES ($1, 'personal', 'core-1', 1, 'local-owner', 'Personal', 'active', 1700000000000, 1)",
                )
                .bind(edge_wid)
                .execute(&mut *g_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO control.memberships(wid, workspace_id, user_id, status, created_at, version)
                     VALUES ($1, 'personal', 'local-owner', 'active', 1700000000000, 1)",
                )
                .bind(edge_wid)
                .execute(&mut *g_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO control.external_identities(wid, id, user_id, protocol, issuer, subject, status, created_at, revoked_at)
                     VALUES ($1, 'ext-1', 'local-owner', 'native-v1', $2, $3, 'active', 1700000000000, NULL)",
                )
                .bind(edge_wid)
                .bind(ISSUER)
                .bind(SUBJECT)
                .execute(&mut *g_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO control.identity_provider(wid, id, type, base_url, display_name, external_identity_id, connected, version)
                     VALUES ($1, 1, 'nex-user', $2, 'User Center', 'ext-1', true, 1)",
                )
                .bind(edge_wid)
                .bind(ISSUER)
                .execute(&mut *g_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO control.identity(wid, issuer, subject, target_wid, verified_at, revoked_at, version)
                     VALUES ($1, $2, $3, $4, to_timestamp($5::double precision / 1000.0), NULL, 1)",
                )
                .bind(edge_wid)
                .bind(ISSUER)
                .bind(SUBJECT)
                .bind(app_wid)
                .bind(AT_MS)
                .execute(&mut *g_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO control.route(wid, kind, digest, target_wid, target, route_version, session_version, expires_at, revoked_at)
                     VALUES ($1, 'device', $2, $3, 'W', 1, 0, to_timestamp(1700009000000::double precision / 1000.0), NULL)",
                )
                .bind(edge_wid)
                .bind(&access_bytes)
                .bind(app_wid)
                .execute(&mut *g_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO control.resource_route(wid, kind, digest, principal)
                     VALUES ($1, 'device', $2, 'dev-1')",
                )
                .bind(edge_wid)
                .bind(&access_bytes)
                .execute(&mut *g_tx)
                .await
                .unwrap();
                sqlx::query("SELECT control.finish_batch($1)")
                    .bind(g_batch)
                    .execute(&mut *g_tx)
                    .await
                    .unwrap();
                g_tx.commit().await.unwrap();

                // Seed W via real import_workspace batch and seal it (auto-retires import_workspace).
                let mut w_tx = import_app_pool.begin().await.unwrap();
                sqlx::query("SELECT set_config('app.wid', $1, true)")
                    .bind(app_wid.to_string())
                    .execute(&mut *w_tx)
                    .await
                    .unwrap();
                let w_batch: Uuid =
                    sqlx::query_scalar("SELECT control.start_batch($1, 'primary:512')")
                        .bind(&snapshot_bytes)
                        .fetch_one(&mut *w_tx)
                        .await
                        .unwrap();
                sqlx::query("SELECT control.bind_batch($1)")
                    .bind(w_batch)
                    .execute(&mut *w_tx)
                    .await
                    .unwrap();
                sqlx::query("INSERT INTO app.sync_head(wid) VALUES ($1)")
                    .bind(app_wid)
                    .execute(&mut *w_tx)
                    .await
                    .unwrap();
                sqlx::query(
                    "INSERT INTO app.users(wid, id, status) VALUES ($1, 'local-owner', 'active')",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.memberships(wid, workspace_id, user_id, status)
                     VALUES ($1, 'personal', 'local-owner', 'active')",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.bots(wid, id, owner_user_id, status, legacy_seq)
                     VALUES ($1, 'bot-1', 'local-owner', 'active', 1)",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.conversations(wid, id, bot_id, owner_user_id, status)
                     VALUES ($1, 'conv-1', 'bot-1', 'local-owner', 'open')",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.tasks(wid, id, bot_id, owner_user_id, conversation_id, status, created_at, deadline_at, ended_at, workspace_id, legacy_seq)
                     VALUES ($1, 'task-1', 'bot-1', 'local-owner', 'conv-1', 'succeeded', 1700000000000, 1700000060000, 1700000005000, 'personal', 1)",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.task_runs(wid, id, task_id, workspace_id, owner_user_id, conversation_id, bot_id, runtime_session_id, run_no, worker_instance_id, model_connection_id, model_connection_version, model_id, status, started_at, ended_at)
                     VALUES ($1, 'run-1', 'task-1', 'personal', 'local-owner', 'conv-1', 'bot-1', 'rs-1', 1, 'worker-1', 'conn-1', 1, 'model-1', 'ended', 1700000000000, 1700000005000)",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.tool_calls(wid, id, task_id, run_id, workspace_id, owner_user_id, conversation_id, bot_id, runtime_session_id, assistant_entry_id, provider_tool_call_id, tool_name, tool_version, target_kind, target_id, arguments_json, canonical_envelope, argument_hash, status, result_json, result_hash, created_at, legacy_seq)
                     VALUES
                       ($1, 'call-done', 'task-1', 'run-1', 'personal', 'local-owner', 'conv-1', 'bot-1', 'rs-1', 'ae-1', 'ptc-1', 'device.info', '1', 'device', 'dev-1', '{}', '{}', $2, 'succeeded', '{\"ok\":true}', $3, 1700000000000, 1),
                       ($1, 'call-unk', 'task-1', 'run-1', 'personal', 'local-owner', 'conv-1', 'bot-1', 'rs-1', 'ae-2', 'ptc-2', 'device.info', '1', 'device', 'dev-1', '{}', '{}', $4, 'unknown', NULL, NULL, 1700000000000, 2)",
                )
                .bind(app_wid)
                .bind(&arg_hash_1)
                .bind(&res_hash)
                .bind(&arg_hash_2)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.devices(wid, id, workspace_id, owner_user_id, name, platform, protocol_version, status, capabilities_json, last_seen_at, created_at, revoked_at, version, session_id, machine_id, connection)
                     VALUES ($1, 'dev-1', 'personal', 'local-owner', 'Workstation', 'windows', '1', 'bound', '{}', 1700000000000, 1700000000000, NULL, 1, NULL, 'mach-1', NULL)",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.device_credentials(wid, id, device_id, family_id, generation, access_hash, refresh_hash, status, issued_at, access_expires_at, refresh_idle_expires_at, family_expires_at)
                     VALUES ($1, 'cred-1', 'dev-1', 'fam-1', 1, $2, $3, 'active', 1700000000000, 1700009000000, 1700009000000, 1700090000000)",
                )
                .bind(app_wid)
                .bind(&access_hash)
                .bind(&refresh_hash)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.device_local_grants(wid, device_id, local_grant_id, workspace_id, owner_user_id, policy_version, scope_json, status, reported_at)
                     VALUES ($1, 'dev-1', 'shared', 'personal', 'local-owner', 1, '{}', 'active', 1700000000000)",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.device_grants(wid, id, workspace_id, owner_user_id, bot_id, device_id, local_grant_id, local_policy_version, scope_json, status, created_at, expires_at, version)
                     VALUES ($1, 'grant-1', 'personal', 'local-owner', 'bot-1', 'dev-1', 'shared', 1, '{}', 'active', 1700000000000, 1700090000000, 1)",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.device_calls(wid, id, workspace_id, owner_user_id, bot_id, target_kind, device_id, grant_id, local_grant_id, grant_version, local_policy_version, status, delivery_count, lease_seq, lease_issued_at, lease_expires_at, deadline_at, result_hash, result_json, received_at, created_at, version, result_in_tool, wire_hash, legacy_unknown)
                     VALUES
                       ($1, 'call-done', 'personal', 'local-owner', 'bot-1', 'device', 'dev-1', 'grant-1', 'shared', 1, 1, 'succeeded', 1, 1, 1700000000000, 1700000010000, 1700000060000, $2, 'null', 1700000005000, 1700000000000, 1, true, NULL, false),
                       ($1, 'call-unk', 'personal', 'local-owner', 'bot-1', 'device', 'dev-1', 'grant-1', 'shared', 1, 1, 'unknown', 1, 1, 1700000000000, 1700000010000, 1700000060000, NULL, 'null', NULL, 1700000000000, 1, false, NULL, true)",
                )
                .bind(app_wid)
                .bind(&res_hash)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.cli_agent_sessions(wid, key, device_id, engine, native_id, config_dir, cwd, state, last_activity_at, first_seen_at, updated_at)
                     VALUES ($1, 'sess-1', 'dev-1', 'claude', 'nat-1', '/cfg', '/work', 'idle', 1700000000000, 1700000000000, 1700000000000)",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.cli_agent_workbench(wid, id, session_key, device_id, engine, created_at, updated_at, legacy_seq)
                     VALUES ($1, 'wb-1', 'sess-1', 'dev-1', 'claude', 1700000000000, 1700000000000, 1)",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.cli_agent_ops(wid, id, device_id, session_key, op, args_json, status, created_by, created_at, legacy_seq)
                     VALUES
                       ($1, 'op-1', 'dev-1', 'sess-1', 'send', '{}', 'succeeded', 'local-owner', 1700000000000, 1),
                       ($1, 'op-2', 'dev-1', 'sess-1', 'send', '{}', 'unknown', 'local-owner', 1700000000000, 2)",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.cli_agent_send_requests(wid, request_id, fingerprint, outbox_id, created_at)
                     VALUES ($1, 'req-1', 'fp-1', 'out-1', 1700000000000)",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.cli_agent_outbox(wid, id, workbench_id, session_key, seq, client_message_id, request_id, body, delivery, status, created_at, updated_at)
                     VALUES ($1, 'out-1', 'wb-1', 'sess-1', 1, 'cm-1', 'req-1', 'cipher', 'send', 'confirmed', 1700000000000, 1700000000000)",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.cli_agent_requests(wid, id, session_key, kind, tool, summary_json, status, created_at, expires_at)
                     VALUES ($1, 'apr-1', 'sess-1', 'permission', 'bash', '{}', 'pending', 1700000000000, 1700090000000)",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.inbox(wid, bot_id, owner_id)
                     VALUES ($1, 'bot-1', 'local-owner')",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query(
                    "INSERT INTO app.agent_routines(wid, id, bot_id, name, prompt, schedule_kind, interval_ms, local_time, time_zone, enabled, next_due_at, version, created_at, task_kind, run_at, deleted_at, legacy_seq)
                     VALUES ($1, 'rt-1', 'bot-1', 'Daily', 'check', 'interval', 60000, NULL, 'UTC', 0, NULL, 1, 1700000000000, 'reminder', NULL, NULL, 1)",
                )
                .bind(app_wid)
                .execute(&mut *w_tx)
                .await
                .unwrap();
                sqlx::query("SELECT control.finish_batch($1)")
                    .bind(w_batch)
                    .execute(&mut *w_tx)
                    .await
                    .unwrap();
                w_tx.commit().await.unwrap();

                // Transition BOTH G and W simultaneously to SHADOW (no owner_boot, no lease).
                sqlx::query(
                    "UPDATE control.authority
                     SET phase = 'SHADOW', owner_boot = NULL
                     WHERE wid IN ($1, $2)",
                )
                .bind(edge_wid)
                .bind(app_wid)
                .execute(&controller_pool)
                .await
                .unwrap();

                let (binding, frozen, handoff, evidence) =
                    test_verified_bundle(app_wid, edge_wid, cut_id, true);
                let target_db = BusinessDbPin {
                    database: dbname,
                    database_oid,
                    pg_system_id,
                    shadow_database_oid: database_oid + 1,
                };
                let seal = test_seal_receipt(
                    &binding,
                    &frozen,
                    target_db.db_identity(),
                    w_batch,
                    &snapshot_hex,
                );
                let req = ShadowReadinessRequest {
                    binding: binding.clone(),
                    frozen: frozen.clone(),
                    seal,
                    gateway_batch: g_batch, gateway_source_hash: snapshot_hex.clone(), workspace_prepared_hash: snapshot_hex.clone(),
                    target_db,
                    issuer: ISSUER.to_owned(),
                    evidence,
                };

                // Clean frozen SQLite matching the quarantined PG state.
                let make_clean_sqlite = || {
                    let c = seed_frozen_sqlite();
                    c.execute_batch(
                        "UPDATE agent_routines SET enabled = 0;
                         UPDATE cli_summary_settings SET connection_id = NULL, model = NULL;",
                    )
                    .unwrap();
                    c
                };

                // 1. Non-controller login is rejected for control_pool.
                assert_eq!(
                    verify_shadow_readiness(
                        make_clean_sqlite(),
                        &shadow_pool,
                        Some(&shadow_pool),
                        &req,
                    )
                    .await
                    .err(),
                    Some(Failure::Permission)
                );

                // 2. Privileged admin login is rejected for app_shadow_pool.
                assert_eq!(
                    verify_shadow_readiness(
                        make_clean_sqlite(),
                        &controller_pool,
                        Some(&admin),
                        &req,
                    )
                    .await
                    .err(),
                    Some(Failure::Permission)
                );

                // 3. Clean dual-SHADOW G + W passes with verified controller + shadow role.
                let report = require_shadow_readiness(
                    make_clean_sqlite(),
                    &controller_pool,
                    Some(&shadow_pool),
                    &req,
                )
                .await
                .expect("clean dual-SHADOW readiness");
                assert!(report.ready);
                assert!(report.edge_verified);
                assert!(report.blockers.is_empty());
                let sc = report.shadow_control.expect("shadow_control summary");
                assert!(sc.all_gates_passed());
                assert!(sc.app_verified_via_shadow_role);
                let rr = report.reauth_readiness.expect("reauth_readiness summary");
                assert!(rr.edge_identity_provider_ready);
                assert!(rr.edge_identity_route_ready);
                assert!(rr.app_owner_projection_ready);
                assert_eq!(rr.bound_devices_offline, 1);
                assert_eq!(rr.devices_with_preserved_grants, 1);
                assert_eq!(rr.recoverable_agent_sessions, 1);
                assert_eq!(rr.query_only_unknown_device_calls, 1);
                assert_eq!(rr.query_only_unknown_agent_ops, 1);
                assert_eq!(rr.pending_approvals, 1);
                assert!(rr.legacy_unmarked_token_probe_forbidden);

                // 4. Missing SocketDrainProof surfaces OldConnectionsNotDrained.
                let mut undrained_req = req.clone();
                undrained_req.evidence = DrainEvidence::from_verified_handoff(
                    &handoff,
                    &frozen,
                    &binding,
                    None,
                    ExternalExclusivity::none(),
                )
                .unwrap();
                let undrained = verify_shadow_readiness(
                    make_clean_sqlite(),
                    &controller_pool,
                    Some(&shadow_pool),
                    &undrained_req,
                )
                .await
                .expect("undrained report");
                assert!(!undrained.ready);
                assert!(undrained.has_blocker(BlockerCode::OldConnectionsNotDrained));

                // 5. Non-exclusive enabled routine blocks readiness.
                let mut fault_tx = admin.begin().await.unwrap();
                sqlx::query("SET LOCAL session_replication_role = 'replica'")
                    .execute(&mut *fault_tx)
                    .await
                    .unwrap();
                sqlx::query(
                    "UPDATE app.agent_routines SET enabled = 1, next_due_at = 1700000060000 WHERE wid = $1",
                )
                .bind(app_wid)
                .execute(&mut *fault_tx)
                .await
                .unwrap();
                fault_tx.commit().await.unwrap();

                let routine_blocked = verify_shadow_readiness(
                    make_clean_sqlite(),
                    &controller_pool,
                    Some(&shadow_pool),
                    &req,
                )
                .await
                .expect("routine blocked");
                assert!(!routine_blocked.ready);
                assert!(routine_blocked.has_blocker(BlockerCode::PendingRoutines));

                // Restore routine, inject fake online device connection -> blocked.
                let mut fault_tx = admin.begin().await.unwrap();
                sqlx::query("SET LOCAL session_replication_role = 'replica'")
                    .execute(&mut *fault_tx)
                    .await
                    .unwrap();
                sqlx::query(
                    "UPDATE app.agent_routines SET enabled = 0, next_due_at = NULL WHERE wid = $1",
                )
                .bind(app_wid)
                .execute(&mut *fault_tx)
                .await
                .unwrap();
                sqlx::query(
                    "UPDATE app.devices SET connection = $2 WHERE wid = $1 AND id = 'dev-1'",
                )
                .bind(app_wid)
                .bind(Uuid::new_v4())
                .execute(&mut *fault_tx)
                .await
                .unwrap();
                fault_tx.commit().await.unwrap();

                let online_blocked = verify_shadow_readiness(
                    make_clean_sqlite(),
                    &controller_pool,
                    Some(&shadow_pool),
                    &req,
                )
                .await
                .expect("fake online blocked");
                assert!(!online_blocked.ready);
                assert!(online_blocked.has_blocker(BlockerCode::TargetDevicesAlreadyConnected));

                // Restore connection, revert app_wid authority to IMPORTING -> AuthorityNotShadow.
                let mut fault_tx = admin.begin().await.unwrap();
                sqlx::query("SET LOCAL session_replication_role = 'replica'")
                    .execute(&mut *fault_tx)
                    .await
                    .unwrap();
                sqlx::query("UPDATE app.devices SET connection = NULL WHERE wid = $1")
                    .bind(app_wid)
                    .execute(&mut *fault_tx)
                    .await
                    .unwrap();
                fault_tx.commit().await.unwrap();

                sqlx::query("UPDATE control.authority SET phase = 'IMPORTING' WHERE wid = $1")
                    .bind(app_wid)
                    .execute(&controller_pool)
                    .await
                    .unwrap();
                let phase_blocked = verify_shadow_readiness(
                    make_clean_sqlite(),
                    &controller_pool,
                    Some(&shadow_pool),
                    &req,
                )
                .await
                .expect("non-SHADOW authority blocked");
                assert!(!phase_blocked.ready);
                assert!(phase_blocked.has_blocker(BlockerCode::AuthorityNotShadow));
            }
        })
        .await;

        controller_pool.close().await;
        shadow_pool.close().await;
        import_edge_pool.close().await;
        import_app_pool.close().await;

        let logins: Vec<String> = sqlx::query_scalar(
            "SELECT quote_ident(rolname) FROM pg_roles WHERE starts_with(rolname::text, $1)",
        )
        .bind(&prefix)
        .fetch_all(&admin)
        .await
        .unwrap();
        if !logins.is_empty() {
            let names = logins.join(",");
            admin
                .execute(format!("DROP OWNED BY {names}; DROP ROLE {names}").as_str())
                .await
                .unwrap();
        }
        test_result.unwrap();
    })
    .await;
}

use super::super::{
    Source, Watermark, progress,
    project::{ColumnMeta, TypedValue},
    shadow::View,
    wire::{Batch, Block},
};
use super::*;
use core_domain::site::config::ISSUER;
use uuid::Uuid;

const TEST_SUBJECT: &str = "sub_compare_owner_1";
const TEST_GEN: &str = "0123456789abcdef0123456789abcdef";

fn test_workspace_key() -> String {
    progress::derive_workspace_key(ISSUER, TEST_SUBJECT).unwrap()
}

fn test_binding() -> Binding {
    Binding {
        workspace_key: test_workspace_key(),
        generation: TEST_GEN.to_owned(),
        target_wid: Uuid::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888),
        cut_id: Uuid::from_u128(0xaaaa_bbbb_cccc_dddd_eeee_ffff_1111_2222),
        cut_epoch: 1,
    }
}

fn test_checkpoint(core_seq: i64, runtime_seq: i64) -> Checkpoint {
    let ws = test_workspace_key();
    Checkpoint {
        core: Watermark {
            source: Source::Core,
            workspace_key: ws.clone(),
            generation: TEST_GEN.to_owned(),
            schema_version: 5,
            seq: core_seq,
        },
        runtime: Watermark {
            source: Source::Runtime,
            workspace_key: ws,
            generation: TEST_GEN.to_owned(),
            schema_version: 2,
            seq: runtime_seq,
        },
    }
}

fn col(name: &str, kind: &str) -> ColumnMeta {
    ColumnMeta {
        name: name.to_owned(),
        kind: kind.to_owned(),
        encrypted: false,
    }
}

fn columns_for(projection: &str) -> Vec<ColumnMeta> {
    match projection {
        "app.devices" => vec![
            col("id", "text"),
            col("status", "text"),
            col("revoked_at", "integer"),
        ],
        "app.device_credentials"
        | "app.device_enrollments"
        | "app.device_grants"
        | "app.device_local_grants"
        | "app.cli_agent_requests"
        | "app.runtime_sessions"
        | "app.tasks"
        | "app.bots"
        | "app.conversations"
        | "app.memory_documents"
        | "control.users"
        | "app.users"
        | "control.workspaces"
        | "control.memberships"
        | "app.memberships" => vec![col("id", "text"), col("status", "text")],
        "app.cli_agent_sessions" => vec![
            col("key", "text"),
            col("state", "text"),
            col("hidden", "integer"),
        ],
        "app.cli_agent_workbench" => vec![
            col("id", "text"),
            col("archived", "integer"),
            col("deleted_at", "integer"),
            col("pending_handoff_json", "ciphertext"),
        ],
        "app.cli_agent_spans" | "app.task_runs" => {
            vec![col("id", "text"), col("ended_at", "integer")]
        }
        "app.tool_calls" => vec![
            col("id", "text"),
            col("status", "text"),
            col("result_hash", "text"),
        ],
        "app.approvals" => vec![
            col("id", "text"),
            col("status", "text"),
            col("decided_at", "integer"),
            col("consumed_at", "integer"),
        ],
        "app.device_calls" => vec![
            col("id", "text"),
            col("status", "text"),
            col("legacy_unknown", "boolean"),
            col("received_at", "integer"),
        ],
        "app.cli_agent_ops" => vec![col("id", "text"), col("finished_at", "integer")],
        "app.message" => vec![col("id", "text"), col("deleted_ms", "integer")],
        "app.message_deletion_jobs" => vec![col("id", "text"), col("completed_at", "integer")],
        "app.memory_forget_rules" => vec![
            col("id", "text"),
            col("status", "text"),
            col("completed_at", "integer"),
        ],
        "app.todos" | "app.conversation_note_items" => {
            vec![col("id", "text"), col("deleted_at", "integer")]
        }
        "app.conversation_inputs" => vec![
            col("id", "text"),
            col("status", "text"),
            col("discarded_reason", "text"),
        ],
        "control.identity_provider" => vec![
            col("id", "integer"),
            col("base_url", "text"),
            col("external_identity_id", "text"),
            col("connected", "boolean"),
        ],
        "control.external_identities" => vec![
            col("id", "text"),
            col("issuer", "text"),
            col("subject", "text"),
            col("status", "text"),
            col("revoked_at", "integer"),
        ],
        "control.deleted_subjects" => vec![col("issuer", "text"), col("subject", "text")],
        "control.user_sessions" | "app.user_sessions" => {
            vec![col("id", "text"), col("revoked_at", "integer")]
        }
        _ => vec![col("id", "text")],
    }
}

fn build_synthetic_snapshot(
    key: &[u8; 32],
    tamper_device_status: bool,
    drop_approval_proof: bool,
) -> domains::DomainSnapshot {
    let mut acc = domains::DomainAccumulator::new(&test_workspace_key(), key);
    for &(projection, _) in domains::CORE_PROJECTIONS {
        let cols = columns_for(projection);
        acc.begin_or_continue_projection(projection, &cols).unwrap();
        match projection {
            "app.devices" => {
                let status = if tamper_device_status {
                    "revoked"
                } else {
                    "active"
                };
                acc.push_row(&[
                    TypedValue::text("dev-1".into()).unwrap(),
                    TypedValue::text(status.into()).unwrap(),
                    TypedValue::Null,
                ])
                .unwrap();
            }
            "app.device_grants" => {
                acc.push_row(&[
                    TypedValue::text("grant-1".into()).unwrap(),
                    TypedValue::text("active".into()).unwrap(),
                ])
                .unwrap();
            }
            "app.cli_agent_sessions" => {
                acc.push_row(&[
                    TypedValue::text("sess-1".into()).unwrap(),
                    TypedValue::text("waiting".into()).unwrap(),
                    TypedValue::Integer(0),
                ])
                .unwrap();
            }
            "app.approvals" => {
                acc.push_row(&[
                    TypedValue::text("appr-1".into()).unwrap(),
                    TypedValue::text("pending".into()).unwrap(),
                    TypedValue::Null,
                    TypedValue::Null,
                ])
                .unwrap();
            }
            "forward.approval_proofs" if !drop_approval_proof => {
                acc.push_row(&[TypedValue::text("appr-1".into()).unwrap()])
                    .unwrap();
            }
            "app.message" => {
                acc.push_row(&[TypedValue::text("msg-1".into()).unwrap(), TypedValue::Null])
                    .unwrap();
                acc.push_row(&[
                    TypedValue::text("msg-2".into()).unwrap(),
                    TypedValue::Integer(1_700_000_000_000),
                ])
                .unwrap();
            }
            "control.identity_provider" => {
                acc.push_row(&[
                    TypedValue::Integer(1),
                    TypedValue::text(ISSUER.into()).unwrap(),
                    TypedValue::text("ext-1".into()).unwrap(),
                    TypedValue::Integer(1),
                ])
                .unwrap();
            }
            "control.external_identities" => {
                acc.push_row(&[
                    TypedValue::text("ext-1".into()).unwrap(),
                    TypedValue::text(ISSUER.into()).unwrap(),
                    TypedValue::text(TEST_SUBJECT.into()).unwrap(),
                    TypedValue::text("active".into()).unwrap(),
                    TypedValue::Null,
                ])
                .unwrap();
            }
            _ => {}
        }
        acc.finish_active_projection().unwrap();
    }
    acc.finish().unwrap()
}

#[test]
fn report_matches_cleanly_and_never_leaks_identity_or_claims_live_online() {
    let cp = test_checkpoint(12, 4);
    let key = [19u8; 32];
    let src = build_synthetic_snapshot(&key, false, false);
    let shd = build_synthetic_snapshot(&key, false, false);

    let report = domains::build_report(&cp, src, shd);
    assert!(report.matched);
    assert!(report.diffs.is_empty());
    assert!(report.read_only_static_only);
    assert!(!report.live_execution_performed);
    assert!(!report.device_live_online_verified);
    assert!(report.device_only_native_sessions_excluded);
    assert!(!report.app_activation_permitted);
    assert_eq!(report.devices.source.devices_active, 1);
    assert_eq!(
        report
            .nexagent_sessions
            .source
            .cli_sessions_active_or_waiting,
        1
    );
    assert_eq!(report.tools_approvals_tasks.source.approvals_pending, 1);
    assert_eq!(report.tools_approvals_tasks.source.approval_proofs_total, 1);
    assert_eq!(report.messages_deletion_lists.source.messages_active, 1);
    assert_eq!(report.messages_deletion_lists.source.messages_deleted, 1);
    assert!(report.identity_ownership.source.owner_binding_verified);
    assert!(report.identity_ownership.source.deleted_subject_absent);

    // Serialized report must never contain raw subject, workspace_key, or row IDs.
    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains(TEST_SUBJECT));
    assert!(!json.contains(&test_workspace_key()));
    assert!(!json.contains("dev-1"));
    assert!(!json.contains("appr-1"));
}

#[test]
fn report_detects_content_drift_and_approval_proof_invariant_violation() {
    let cp = test_checkpoint(12, 4);
    let key = [21u8; 32];
    let src = build_synthetic_snapshot(&key, false, false);
    let shd = build_synthetic_snapshot(&key, true, true);

    let report = domains::build_report(&cp, src, shd);
    assert!(!report.matched);
    assert!(!report.devices.matched);
    assert!(!report.tools_approvals_tasks.matched);
    assert!(report.diffs.iter().any(|d| {
        d.area == DomainArea::Devices
            && d.projection == "app.devices"
            && d.code == DiffCode::ShadowContentDigestMismatch
    }));
    assert!(report.diffs.iter().any(|d| {
        d.area == DomainArea::ToolsApprovalsTasks
            && d.projection == "forward.approval_proofs"
            && d.code == DiffCode::ShadowRowCountMismatch
    }));
    assert!(report.diffs.iter().any(|d| {
        d.area == DomainArea::ToolsApprovalsTasks
            && d.projection == "forward.approval_proofs"
            && d.code == DiffCode::ApprovalProofCountMismatch
    }));
}

#[test]
fn shadow_collector_rejects_mismatched_checkpoint_and_unauthenticated_ciphertext() {
    let binding = test_binding();
    let cp = test_checkpoint(10, 3);
    let other_cp = test_checkpoint(11, 3);
    let key = [31u8; 32];

    let bad_block = Block {
        projection: "app.devices".into(),
        part: 0,
        rows: 0,
        digest: "a".repeat(64),
        ciphertext: "not-valid-aead".into(),
    };
    let payload_digest = wire::payload_digest(std::slice::from_ref(&bad_block)).unwrap();
    let batch = Batch {
        binding: binding.clone(),
        base: None,
        checkpoint: cp.clone(),
        payload_digest: payload_digest.clone(),
    };
    let batch_id = batch.id().unwrap();
    let proof = progress::TargetCommitProof {
        workspace_key: binding.workspace_key.clone(),
        generation: binding.generation.clone(),
        target_wid: binding.target_wid,
        batch_id,
        target_checkpoint: cp.clone(),
        payload_digest,
        target_commit_receipt: "b".repeat(64),
        committed_at_ms: 1_700_000_000_000,
        expected_version: None,
    };
    let view = View {
        batch,
        proof,
        blocks: vec![bad_block],
    };

    // Checkpoint mismatch fails with Conflict before decrypting.
    assert_eq!(
        shadow::collect_from_shadow(&binding, &other_cp, &view, &key).err(),
        Some(Failure::Conflict)
    );

    // Matching checkpoint fails with Integrity on unauthenticated ciphertext.
    assert_eq!(
        shadow::collect_from_shadow(&binding, &cp, &view, &key).err(),
        Some(Failure::Integrity)
    );
}

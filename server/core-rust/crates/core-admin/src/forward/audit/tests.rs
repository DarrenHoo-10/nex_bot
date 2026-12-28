use super::{
    AuditScope, AuditSummary,
    shadow::{validate_inputs, verify_shadow_parts},
    source::verify_offline_snapshot,
};
use crate::{
    forward::{
        Checkpoint, Source, Watermark, progress,
        snapshot::{
            ForgetJournalMeta, MANIFEST_FILENAME, MANIFEST_VERSION, SnapshotFileMeta,
            SnapshotManifest,
        },
        wire::{self, Failure},
    },
    import::Secrets,
};
use ring::digest::{SHA256, digest};
use std::{fmt::Write as _, fs, path::PathBuf};
use uuid::Uuid;

fn hex_of(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn binding() -> wire::Binding {
    wire::Binding {
        workspace_key: "a".repeat(64),
        generation: "1".repeat(32),
        target_wid: Uuid::from_u128(11),
        cut_id: Uuid::from_u128(22),
        cut_epoch: 1,
    }
}

fn checkpoint(core_seq: i64, runtime_seq: i64) -> Checkpoint {
    Checkpoint {
        core: Watermark {
            source: Source::Core,
            workspace_key: "a".repeat(64),
            generation: "1".repeat(32),
            schema_version: 5,
            seq: core_seq,
        },
        runtime: Watermark {
            source: Source::Runtime,
            workspace_key: "a".repeat(64),
            generation: "1".repeat(32),
            schema_version: 3,
            seq: runtime_seq,
        },
    }
}

fn block(
    projection: &str,
    part: i64,
    rows: i64,
    digest_char: char,
    ciphertext: &str,
) -> wire::Block {
    wire::Block {
        projection: projection.to_owned(),
        part,
        rows,
        digest: digest_char.to_string().repeat(64),
        ciphertext: ciphertext.to_owned(),
    }
}

fn make_proof(batch: &wire::Batch, expected_version: Option<i64>) -> progress::TargetCommitProof {
    progress::TargetCommitProof {
        workspace_key: batch.binding.workspace_key.clone(),
        generation: batch.binding.generation.clone(),
        target_wid: batch.binding.target_wid,
        batch_id: batch.id().expect("batch id"),
        target_checkpoint: batch.checkpoint.clone(),
        payload_digest: batch.payload_digest.clone(),
        target_commit_receipt: "f".repeat(64),
        committed_at_ms: 1_700_000_000_000,
        expected_version,
    }
}

#[test]
fn shadow_reconciliation_accepts_randomized_ciphertext_empty_projection_and_incremental_full_audit()
{
    let b = binding();
    let expected_blocks = vec![
        block("app.bots", 0, 2, '1', "ct-recomputed-nonce-1"),
        block("app.bots", 1, 1, '2', "ct-recomputed-nonce-2"),
        block("app.empty_table", 0, 0, '3', "ct-recomputed-empty"),
    ];
    let pg_blocks = vec![
        block("app.bots", 0, 2, '1', "ct-pg-different-nonce-a"),
        block("app.bots", 1, 1, '2', "ct-pg-different-nonce-b"),
        block("app.empty_table", 0, 0, '3', "ct-pg-different-nonce-c"),
    ];
    let full_digest = wire::payload_digest(&expected_blocks).expect("full digest");

    // Baseline batch: full digest equals batch.payload_digest, proof carries local expected_version.
    let baseline = wire::Batch {
        binding: b.clone(),
        base: None,
        checkpoint: checkpoint(10, 4),
        payload_digest: full_digest.clone(),
    };
    let caller_proof = make_proof(&baseline, Some(3));
    let pg_proof = make_proof(&baseline, None);
    let batch_id = validate_inputs(&baseline, &caller_proof).expect("valid inputs");
    let expected_image = wire::Image {
        batch: baseline.clone(),
        blocks: expected_blocks,
    };

    let report = verify_shadow_parts(
        &baseline,
        &caller_proof,
        &batch_id,
        &expected_image,
        &baseline,
        &pg_proof,
        &pg_blocks,
        |_, _| Ok(()),
    )
    .expect("baseline shadow audit succeeds");
    assert_eq!(report.full_projection_digest, full_digest);
    assert_eq!(report.projections_verified, 2);
    assert_eq!(report.empty_projections_verified, 1);
    assert_eq!(report.blocks_verified, 3);
    assert_eq!(report.total_rows, 3);

    // Incremental batch: batch.payload_digest covers only changed projection, while full audit compares all projections.
    let delta_only = vec![block("app.bots", 0, 2, '1', "ct-delta-nonce")];
    let delta_digest = wire::payload_digest(&delta_only).expect("delta digest");
    let incremental = wire::Batch {
        binding: b,
        base: Some(checkpoint(9, 4)),
        checkpoint: checkpoint(10, 4),
        payload_digest: delta_digest,
    };
    let inc_proof = make_proof(&incremental, None);
    let inc_id = validate_inputs(&incremental, &inc_proof).expect("valid incremental");
    let inc_expected = wire::Image {
        batch: wire::Batch {
            payload_digest: full_digest.clone(),
            ..incremental.clone()
        },
        blocks: expected_image.blocks,
    };
    let inc_report = verify_shadow_parts(
        &incremental,
        &inc_proof,
        &inc_id,
        &inc_expected,
        &incremental,
        &inc_proof,
        &pg_blocks,
        |_, _| Ok(()),
    )
    .expect("incremental full shadow audit succeeds");
    assert_eq!(inc_report.full_projection_digest, full_digest);

    // Summary type explicitly forbids app activation and OSS verification claims.
    let summary = AuditSummary {
        scope: AuditScope::ShadowOnly,
        app_activation_permitted: false,
        oss_entities_verified: false,
        batch_id: inc_id,
        target_commit_receipt: inc_proof.target_commit_receipt.clone(),
        committed_at_ms: inc_proof.committed_at_ms,
        full_projection_digest: inc_report.full_projection_digest,
        core_schema_version: 5,
        runtime_schema_version: 3,
        legacy_schema_version: 1,
        core_seq: 10,
        runtime_seq: 4,
        checked_tables: 10,
        sequences_checked: 0,
        attachment_refs_checked: 0,
        ciphertexts_checked: 0,
        projections_verified: inc_report.projections_verified,
        empty_projections_verified: inc_report.empty_projections_verified,
        blocks_verified: inc_report.blocks_verified,
        total_rows: inc_report.total_rows,
        total_ciphertext_bytes: inc_report.total_ciphertext_bytes,
    };
    assert_eq!(summary.scope, AuditScope::ShadowOnly);
    assert!(!summary.app_activation_permitted);
    assert!(!summary.oss_entities_verified);

    let mut store = progress::ProgressStore::open_in_memory().unwrap();
    let mut state = store
        .init_stream(&progress::InitStreamRequest {
            workspace_key: inc_proof.workspace_key.clone(),
            generation: inc_proof.generation.clone(),
            target_wid: inc_proof.target_wid,
            now_ms: 1000,
        })
        .unwrap();
    assert!(summary.ack_line(&incremental, &inc_proof, &state).is_err());
    state.status = progress::SyncStatus::Ready;
    state.baseline_confirmed = true;
    state.last_confirmed_batch_id = Some(inc_proof.batch_id.clone());
    state.last_confirmed_at_ms = Some(inc_proof.committed_at_ms);
    state.confirmed_checkpoint = Some(progress::CheckpointSummary {
        core_schema_version: 5,
        runtime_schema_version: 3,
        core_seq: 10,
        runtime_seq: 4,
    });
    let line = summary.ack_line(&incremental, &inc_proof, &state).unwrap();
    assert_eq!(line.split_ascii_whitespace().count(), 11);
    assert!(line.ends_with(" 5 10 3 4\n"));
    state.status = progress::SyncStatus::Paused;
    assert!(summary.ack_line(&incremental, &inc_proof, &state).is_err());
    state.status = progress::SyncStatus::Ready;
    state.confirmed_checkpoint.as_mut().unwrap().runtime_seq -= 1;
    assert!(summary.ack_line(&incremental, &inc_proof, &state).is_err());
}

#[test]
fn shadow_reconciliation_rejects_binding_receipt_digest_count_and_auth_mismatches() {
    let b = binding();
    let expected_blocks = vec![
        block("app.bots", 0, 1, '1', "ct-1"),
        block("app.empty", 0, 0, '2', "ct-2"),
    ];
    let full_digest = wire::payload_digest(&expected_blocks).expect("digest");
    let batch = wire::Batch {
        binding: b,
        base: None,
        checkpoint: checkpoint(2, 1),
        payload_digest: full_digest,
    };
    let proof = make_proof(&batch, None);
    let batch_id = validate_inputs(&batch, &proof).expect("valid");
    let expected_image = wire::Image {
        batch: batch.clone(),
        blocks: expected_blocks,
    };

    // 1. Receipt mismatch.
    let mut bad_receipt = proof.clone();
    bad_receipt.target_commit_receipt = "e".repeat(64);
    assert_eq!(
        verify_shadow_parts(
            &batch,
            &proof,
            &batch_id,
            &expected_image,
            &batch,
            &bad_receipt,
            &expected_image.blocks,
            |_, _| Ok(()),
        ),
        Err(Failure::Conflict)
    );

    // 2. Missing block / count mismatch.
    assert_eq!(
        verify_shadow_parts(
            &batch,
            &proof,
            &batch_id,
            &expected_image,
            &batch,
            &proof,
            &expected_image.blocks[..1],
            |_, _| Ok(()),
        ),
        Err(Failure::Integrity)
    );

    // 3. Block digest tampered.
    let tampered = vec![
        block("app.bots", 0, 1, '9', "ct-1"),
        block("app.empty", 0, 0, '2', "ct-2"),
    ];
    assert_eq!(
        verify_shadow_parts(
            &batch,
            &proof,
            &batch_id,
            &expected_image,
            &batch,
            &proof,
            &tampered,
            |_, _| Ok(()),
        ),
        Err(Failure::Integrity)
    );

    // 4. Per-block cryptographic authentication fails even when metadata digests match.
    assert_eq!(
        verify_shadow_parts(
            &batch,
            &proof,
            &batch_id,
            &expected_image,
            &batch,
            &proof,
            &expected_image.blocks,
            |_, blk| {
                if blk.projection == "app.empty" {
                    Err(Failure::Integrity)
                } else {
                    Ok(())
                }
            },
        ),
        Err(Failure::Integrity)
    );

    // 5. Batch binding mismatch on PG view.
    let mut wrong_batch = batch.clone();
    wrong_batch.binding.cut_epoch += 1;
    assert_eq!(
        verify_shadow_parts(
            &batch,
            &proof,
            &batch_id,
            &expected_image,
            &wrong_batch,
            &proof,
            &expected_image.blocks,
            |_, _| Ok(()),
        ),
        Err(Failure::Binding)
    );
}

#[test]
fn offline_snapshot_rejects_tampered_manifest_and_wal_sidecar() {
    let dir: PathBuf = std::env::temp_dir().join(format!("nex-audit-test-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).expect("create temp dir");
    let core_bytes = b"not-a-valid-sqlite-yet";
    let runtime_bytes = b"runtime-bytes";
    fs::write(dir.join("core.db"), core_bytes).expect("write core");
    fs::write(dir.join("runtime.db"), runtime_bytes).expect("write runtime");

    let cp = checkpoint(1, 1);
    let manifest = SnapshotManifest {
        version: MANIFEST_VERSION,
        kind: "forward_sqlite_snapshot".to_owned(),
        workspace_key: "a".repeat(64),
        generation: "1".repeat(32),
        captured_at_ms: 1_700_000_000_000,
        checkpoint: cp.clone(),
        core_file: SnapshotFileMeta {
            filename: "core.db".to_owned(),
            bytes: core_bytes.len() as u64,
            sha256: hex_of(digest(&SHA256, core_bytes).as_ref()),
            stripped_cdc_tables: vec![],
            stripped_cdc_triggers: 0,
        },
        runtime_file: SnapshotFileMeta {
            filename: "runtime.db".to_owned(),
            bytes: runtime_bytes.len() as u64,
            sha256: hex_of(digest(&SHA256, runtime_bytes).as_ref()),
            stripped_cdc_tables: vec![],
            stripped_cdc_triggers: 0,
        },
        forget_journal: ForgetJournalMeta {
            present: false,
            sha256: None,
        },
    };
    fs::write(
        dir.join(MANIFEST_FILENAME),
        serde_json::to_vec(&manifest).expect("json"),
    )
    .expect("write manifest");

    let batch = wire::Batch {
        binding: binding(),
        base: None,
        checkpoint: cp,
        payload_digest: "c".repeat(64),
    };
    let secrets = Secrets::from_root(&[7u8; 32], None).expect("secrets");

    // 1. WAL sidecar must be rejected immediately as Integrity.
    fs::write(dir.join("core.db-wal"), b"stale-wal").expect("write wal");
    assert_eq!(
        verify_offline_snapshot(&dir, &batch, &secrets),
        Err(Failure::Integrity)
    );
    fs::remove_file(dir.join("core.db-wal")).expect("remove wal");

    // 2. Wrong workspace binding must be rejected as Binding.
    let mut wrong = batch.clone();
    wrong.binding.workspace_key = "b".repeat(64);
    wrong.checkpoint.core.workspace_key = "b".repeat(64);
    wrong.checkpoint.runtime.workspace_key = "b".repeat(64);
    assert_eq!(
        verify_offline_snapshot(&dir, &wrong, &secrets),
        Err(Failure::Binding)
    );

    // 3. Tampered core.db file digest must be rejected as Integrity.
    fs::write(dir.join("core.db"), b"tampered-core-bytes-123").expect("tamper core");
    assert_eq!(
        verify_offline_snapshot(&dir, &batch, &secrets),
        Err(Failure::Integrity)
    );

    let _ = fs::remove_dir_all(&dir);
}

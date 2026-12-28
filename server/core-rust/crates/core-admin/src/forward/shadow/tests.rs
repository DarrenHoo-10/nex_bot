use super::{
    MAX_BLOCK_BYTES, MAX_BLOCKS, MAX_TOTAL_BYTES, PrepareSpec, View, map_pg_sqlstate,
    prepare::{validate_database_name, validate_role_name},
    read::{
        RawReceipt, RawStream, check_capacity_summary, verify_blocks_for_batch,
        verify_stream_and_receipt,
    },
    valid_core_id, valid_pg_ident,
};
use crate::forward::{Checkpoint, Source, Watermark, wire};
use serde_json::json;
use uuid::Uuid;

fn sample_key() -> String {
    "a".repeat(64)
}

fn sample_generation() -> String {
    "1".repeat(32)
}

fn sample_binding() -> wire::Binding {
    wire::Binding {
        workspace_key: sample_key(),
        generation: sample_generation(),
        target_wid: Uuid::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888),
        cut_id: Uuid::from_u128(0x9999_aaaa_bbbb_cccc_dddd_eeee_ffff_0001),
        cut_epoch: 0,
    }
}

fn sample_checkpoint(binding: &wire::Binding, core_seq: i64, runtime_seq: i64) -> Checkpoint {
    Checkpoint {
        core: Watermark {
            source: Source::Core,
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            schema_version: 162,
            seq: core_seq,
        },
        runtime: Watermark {
            source: Source::Runtime,
            workspace_key: binding.workspace_key.clone(),
            generation: binding.generation.clone(),
            schema_version: 1,
            seq: runtime_seq,
        },
    }
}

fn sample_block(projection: &str, part: i64, rows: i64, tag: char) -> wire::Block {
    wire::Block {
        projection: projection.to_owned(),
        part,
        rows,
        digest: tag.to_string().repeat(64),
        ciphertext: format!("v1:{projection}:{part}:{rows}"),
    }
}

fn raw_stream_and_receipt(
    binding: &wire::Binding,
    batch: &wire::Batch,
    receipt_hex: &str,
    committed_at_ms: i64,
) -> (RawStream, RawReceipt) {
    let batch_id = batch.id().expect("batch id");
    let stream = RawStream {
        workspace_key: binding.workspace_key.clone(),
        generation: binding.generation.clone(),
        cut_id: binding.cut_id,
        cut_epoch: binding.cut_epoch,
        batch_id,
        checkpoint: serde_json::to_value(&batch.checkpoint).expect("checkpoint json"),
    };
    let receipt = RawReceipt {
        batch: serde_json::to_value(batch).expect("batch json"),
        receipt: receipt_hex.to_owned(),
        committed_at_ms,
    };
    (stream, receipt)
}

#[test]
fn baseline_stream_receipt_and_blocks_produce_verified_view() {
    let binding = sample_binding();
    let cp = sample_checkpoint(&binding, 10, 4);
    let blocks = vec![
        sample_block("app.bots", 0, 2, 'b'),
        sample_block("app.devices", 0, 0, 'c'),
        sample_block("app.todos", 0, 5, 'd'),
        sample_block("app.todos", 1, 3, 'e'),
    ];
    let payload_digest = wire::payload_digest(&blocks).expect("payload digest");
    let batch = wire::Batch {
        binding: binding.clone(),
        base: None,
        checkpoint: cp.clone(),
        payload_digest: payload_digest.clone(),
    };
    let receipt_hex = "f".repeat(64);
    let (stream, receipt) = raw_stream_and_receipt(&binding, &batch, &receipt_hex, 1_700_000_000);

    let (verified_batch, proof) =
        verify_stream_and_receipt(&binding, stream, receipt).expect("verified baseline");
    verify_blocks_for_batch(&verified_batch, &blocks, blocks.len()).expect("verified blocks");

    let view = View {
        batch: verified_batch,
        proof,
        blocks,
    };
    assert!(view.batch == batch);
    assert_eq!(view.proof.target_wid, binding.target_wid);
    assert_eq!(view.proof.target_checkpoint, cp);
    assert_eq!(view.proof.payload_digest, payload_digest);
    assert_eq!(view.proof.target_commit_receipt, receipt_hex);
    assert_eq!(view.proof.committed_at_ms, 1_700_000_000);
    assert_eq!(view.proof.expected_version, None);
    assert_eq!(view.blocks.len(), 4);
}

#[test]
fn baseline_rejects_full_block_digest_mismatch() {
    let binding = sample_binding();
    let cp = sample_checkpoint(&binding, 10, 4);
    let blocks = vec![sample_block("app.bots", 0, 1, 'b')];
    let batch = wire::Batch {
        binding,
        base: None,
        checkpoint: cp,
        payload_digest: "0".repeat(64),
    };
    assert_eq!(
        verify_blocks_for_batch(&batch, &blocks, blocks.len()),
        Err(wire::Failure::Integrity)
    );
}

#[test]
fn incremental_full_shadow_view_does_not_compare_full_image_to_delta_payload_digest() {
    let binding = sample_binding();
    let base_cp = sample_checkpoint(&binding, 10, 4);
    let next_cp = sample_checkpoint(&binding, 15, 4);

    // Incremental batch replaced only `app.todos`; `app.bots` stayed untouched in PG.
    let delta_blocks = vec![sample_block("app.todos", 0, 7, '9')];
    let delta_digest = wire::payload_digest(&delta_blocks).expect("delta digest");

    let full_shadow_blocks = vec![
        sample_block("app.bots", 0, 2, 'b'),
        sample_block("app.todos", 0, 7, '9'),
    ];
    let full_digest = wire::payload_digest(&full_shadow_blocks).expect("full digest");
    assert_ne!(full_digest, delta_digest);

    let batch = wire::Batch {
        binding: binding.clone(),
        base: Some(base_cp),
        checkpoint: next_cp,
        payload_digest: delta_digest,
    };
    let receipt_hex = "e".repeat(64);
    let (stream, receipt) = raw_stream_and_receipt(&binding, &batch, &receipt_hex, 1_700_000_123);
    let (verified_batch, proof) =
        verify_stream_and_receipt(&binding, stream, receipt).expect("verified incremental");
    assert_eq!(proof.batch_id, batch.id().unwrap());

    // Must succeed even though full_digest != batch.payload_digest.
    verify_blocks_for_batch(
        &verified_batch,
        &full_shadow_blocks,
        full_shadow_blocks.len(),
    )
    .expect("incremental full shadow image valid");

    // Structural corruption (out-of-order / missing part 0 / empty block list) is still rejected.
    let unordered = vec![
        sample_block("app.todos", 0, 7, '9'),
        sample_block("app.bots", 0, 2, 'b'),
    ];
    assert_eq!(
        verify_blocks_for_batch(&verified_batch, &unordered, unordered.len()),
        Err(wire::Failure::Integrity)
    );
    assert_eq!(
        verify_blocks_for_batch(&verified_batch, &full_shadow_blocks, 1),
        Err(wire::Failure::Integrity)
    );
    assert_eq!(
        verify_blocks_for_batch(&verified_batch, &[], 0),
        Err(wire::Failure::Integrity)
    );
}

#[test]
fn stream_and_receipt_reject_wrong_generation_binding_or_tampered_metadata() {
    let binding = sample_binding();
    let cp = sample_checkpoint(&binding, 12, 3);
    let blocks = vec![sample_block("app.bots", 0, 1, 'a')];
    let batch = wire::Batch {
        binding: binding.clone(),
        base: None,
        checkpoint: cp,
        payload_digest: wire::payload_digest(&blocks).unwrap(),
    };
    let good_receipt = "c".repeat(64);

    // Wrong generation in stream.
    let (mut stream, receipt) = raw_stream_and_receipt(&binding, &batch, &good_receipt, 100);
    stream.generation = "2".repeat(32);
    assert_eq!(
        verify_stream_and_receipt(&binding, stream, receipt).err(),
        Some(wire::Failure::Binding)
    );

    // Wrong cut_epoch in stream.
    let (mut stream, receipt) = raw_stream_and_receipt(&binding, &batch, &good_receipt, 100);
    stream.cut_epoch += 1;
    assert_eq!(
        verify_stream_and_receipt(&binding, stream, receipt).err(),
        Some(wire::Failure::Binding)
    );

    // Mismatched batch_id between stream and receipt batch.
    let (mut stream, receipt) = raw_stream_and_receipt(&binding, &batch, &good_receipt, 100);
    stream.batch_id = "0".repeat(64);
    assert_eq!(
        verify_stream_and_receipt(&binding, stream, receipt).err(),
        Some(wire::Failure::Integrity)
    );

    // Mismatched checkpoint between stream and receipt.
    let (mut stream, receipt) = raw_stream_and_receipt(&binding, &batch, &good_receipt, 100);
    stream.checkpoint = serde_json::to_value(sample_checkpoint(&binding, 99, 3)).unwrap();
    assert_eq!(
        verify_stream_and_receipt(&binding, stream, receipt).err(),
        Some(wire::Failure::Integrity)
    );

    // Unknown field in checkpoint or batch JSON rejected by deny_unknown_fields.
    let (mut stream, receipt) = raw_stream_and_receipt(&binding, &batch, &good_receipt, 100);
    stream.checkpoint = json!({"unexpected": true});
    assert_eq!(
        verify_stream_and_receipt(&binding, stream, receipt).err(),
        Some(wire::Failure::Integrity)
    );

    // Uppercase or short receipt hash rejected.
    let (stream, mut receipt) = raw_stream_and_receipt(&binding, &batch, &good_receipt, 100);
    receipt.receipt = "C".repeat(64);
    assert_eq!(
        verify_stream_and_receipt(&binding, stream, receipt).err(),
        Some(wire::Failure::Integrity)
    );

    // Non-positive committed_at_ms rejected.
    let (stream, mut receipt) = raw_stream_and_receipt(&binding, &batch, &good_receipt, 100);
    receipt.committed_at_ms = 0;
    assert_eq!(
        verify_stream_and_receipt(&binding, stream, receipt).err(),
        Some(wire::Failure::Integrity)
    );

    // Non-advancing incremental batch rejected.
    let bad_inc = wire::Batch {
        binding: binding.clone(),
        base: Some(sample_checkpoint(&binding, 12, 3)),
        checkpoint: sample_checkpoint(&binding, 12, 3),
        payload_digest: wire::payload_digest(&blocks).unwrap(),
    };
    let stream = RawStream {
        workspace_key: binding.workspace_key.clone(),
        generation: binding.generation.clone(),
        cut_id: binding.cut_id,
        cut_epoch: binding.cut_epoch,
        batch_id: "d".repeat(64),
        checkpoint: serde_json::to_value(&bad_inc.checkpoint).unwrap(),
    };
    let receipt = RawReceipt {
        batch: serde_json::to_value(&bad_inc).unwrap(),
        receipt: good_receipt,
        committed_at_ms: 100,
    };
    assert_eq!(
        verify_stream_and_receipt(&binding, stream, receipt).err(),
        Some(wire::Failure::Integrity)
    );
}

#[test]
fn capacity_summary_enforces_exact_contract_limits() {
    assert_eq!(
        check_capacity_summary(
            MAX_BLOCKS as i64,
            1,
            MAX_BLOCK_BYTES as i64,
            MAX_TOTAL_BYTES as i64,
        ),
        Ok(MAX_BLOCKS)
    );
    assert_eq!(
        check_capacity_summary(0, 0, 0, 0),
        Err(wire::Failure::Integrity)
    );
    assert_eq!(
        check_capacity_summary(1, 0, 10, 10),
        Err(wire::Failure::Integrity)
    );
    assert_eq!(
        check_capacity_summary((MAX_BLOCKS + 1) as i64, 1, 10, 100),
        Err(wire::Failure::Capacity)
    );
    assert_eq!(
        check_capacity_summary(
            1,
            1,
            (MAX_BLOCK_BYTES + 1) as i64,
            MAX_BLOCK_BYTES as i64 + 1
        ),
        Err(wire::Failure::Capacity)
    );
    assert_eq!(
        check_capacity_summary(20, 1, MAX_BLOCK_BYTES as i64, (MAX_TOTAL_BYTES + 1) as i64),
        Err(wire::Failure::Capacity)
    );
}

#[test]
fn prepare_spec_and_database_guards_reject_live_site_canary_and_privileged_roles() {
    let binding = sample_binding();
    let valid = PrepareSpec {
        binding: binding.clone(),
        import_role: "fwd_acc01_import".into(),
        shadow_role: "fwd_acc01_shadow".into(),
        legacy_core_id: "personal".into(),
        public_core_id: "core-prod".into(),
    };
    assert_eq!(valid.validate(), Ok(()));

    // Identical import and shadow roles rejected.
    let mut dup = valid.clone();
    dup.shadow_role = dup.import_role.clone();
    assert_eq!(dup.validate(), Err(wire::Failure::Invalid));

    // Same target_wid and cut_id rejected.
    let mut same_uuid = valid.clone();
    same_uuid.binding.cut_id = same_uuid.binding.target_wid;
    assert_eq!(same_uuid.validate(), Err(wire::Failure::Binding));

    // Signup-slot style workspace_key rejected (must be 64 lower hex).
    let mut slot_key = valid.clone();
    slot_key.binding.workspace_key = "signup-work:0001".into();
    assert_eq!(slot_key.validate(), Err(wire::Failure::Binding));

    // Reserved, system, live-site, canary-slot, and non-canonical role names rejected.
    for role in [
        "postgres",
        "public",
        "pg_read_all_data",
        "nex_bootstrap",
        "nex_controller",
        "nex_edge",
        "nex_workspace",
        "nex_shadow",
        "nex_import_edge",
        "nex_import_workspace",
        "test_canary_s0001_edge",
        "test_canary_s0001_second",
        "UpperRole",
        "role-dash",
        "1leading_digit",
        "role;drop",
        "",
    ] {
        assert_eq!(
            validate_role_name(role),
            Err(wire::Failure::Permission),
            "{role:?}"
        );
    }
    assert_eq!(validate_role_name("fwd_acc01_import"), Ok(()));
    assert_eq!(validate_role_name("fwd_acc01_shadow"), Ok(()));

    // Live site, canary, drill, and template databases rejected.
    for db in [
        "postgres",
        "template0",
        "template1",
        "nex_core",
        "nex_drill",
        "test_canary_0123456789abcdef0123456789abcdef",
        "nexbot_0123456789abcdef0123456789abcdef",
        "BadDb",
        "db-name",
    ] {
        assert_eq!(
            validate_database_name(db),
            Err(wire::Failure::Permission),
            "{db:?}"
        );
    }
    assert_eq!(validate_database_name("nex_forward_shadow_0001"), Ok(()));

    assert!(valid_pg_ident("a_1"));
    assert!(!valid_pg_ident(&"a".repeat(64)));
    assert!(valid_core_id("personal"));
    assert!(!valid_core_id(""));
    assert!(!valid_core_id("bad/core"));
    assert!(!valid_core_id("bad\ncore"));

    assert_eq!(map_pg_sqlstate(Some("42501")), wire::Failure::Permission);
    assert_eq!(map_pg_sqlstate(Some("42P01")), wire::Failure::Schema);
    assert_eq!(map_pg_sqlstate(Some("40001")), wire::Failure::Busy);
    assert_eq!(map_pg_sqlstate(Some("57014")), wire::Failure::Busy);
    assert_eq!(map_pg_sqlstate(Some("23505")), wire::Failure::Conflict);
    assert_eq!(map_pg_sqlstate(Some("P7001")), wire::Failure::Conflict);
    assert_eq!(map_pg_sqlstate(None), wire::Failure::Storage);
}

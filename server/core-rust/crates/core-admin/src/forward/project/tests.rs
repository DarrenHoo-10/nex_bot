use super::super::{Checkpoint, Watermark, catalog::SourceTableKind};
use super::*;
use rusqlite::Connection;
use uuid::Uuid;

const WS_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const GEN: &str = "abcdef0123456789abcdef0123456789";

fn sample_binding() -> Binding {
    Binding {
        workspace_key: WS_KEY.to_owned(),
        generation: GEN.to_owned(),
        target_wid: Uuid::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888),
        cut_id: Uuid::from_u128(0xaaaa_bbbb_cccc_dddd_eeee_ffff_0000_1111),
        cut_epoch: 1,
    }
}

fn sample_checkpoint(core_seq: i64, runtime_seq: i64) -> Checkpoint {
    Checkpoint {
        core: Watermark {
            source: Source::Core,
            workspace_key: WS_KEY.to_owned(),
            generation: GEN.to_owned(),
            schema_version: 1,
            seq: core_seq,
        },
        runtime: Watermark {
            source: Source::Runtime,
            workspace_key: WS_KEY.to_owned(),
            generation: GEN.to_owned(),
            schema_version: 1,
            seq: runtime_seq,
        },
    }
}

#[test]
fn verify_block_authenticates_empty_and_typed_blocks_and_rejects_tampering() {
    let binding = sample_binding();
    let key = [42u8; 32];
    let wrong_key = [43u8; 32];

    let cols = vec![
        crypto::ColumnMeta {
            name: "a".into(),
            kind: "text".into(),
            encrypted: false,
        },
        crypto::ColumnMeta {
            name: "b".into(),
            kind: "integer".into(),
            encrypted: false,
        },
        crypto::ColumnMeta {
            name: "c".into(),
            kind: "real".into(),
            encrypted: false,
        },
        crypto::ColumnMeta {
            name: "d".into(),
            kind: "bytes".into(),
            encrypted: false,
        },
    ];

    // Empty projection produces single part=0, rows=0 block.
    let mut sink = crypto::BatchSink::new(&binding, &key);
    sink.begin_projection("app.empty_table", cols.clone())
        .unwrap()
        .finish()
        .unwrap();
    let empty_blocks = sink.finish().unwrap();
    assert_eq!(empty_blocks.len(), 1);
    assert_eq!(empty_blocks[0].part, 0);
    assert_eq!(empty_blocks[0].rows, 0);
    assert!(verify_block(&binding, &empty_blocks[0], &key).is_ok());
    assert_eq!(
        verify_block(&binding, &empty_blocks[0], &wrong_key),
        Err(Failure::Integrity)
    );

    // Non-empty block with mixed typed values seals and verifies cleanly.
    let mut sink = crypto::BatchSink::new(&binding, &key);
    let mut builder = sink.begin_projection("app.devices", cols).unwrap();
    builder
        .push_row(vec![
            crypto::TypedValue::Null,
            crypto::TypedValue::Integer(42),
            crypto::TypedValue::RealBits(3.5_f64.to_bits()),
            crypto::TypedValue::blob(&[0u8, 1, 255]),
        ])
        .unwrap();
    builder.finish().unwrap();
    let blocks = sink.finish().unwrap();
    assert_eq!(blocks.len(), 1);
    assert!(verify_block(&binding, &blocks[0], &key).is_ok());
    assert!(wire::payload_digest(&blocks).is_ok());

    // Tampering with binding, projection, part, rows, digest, or ciphertext fails closed.
    let mut wrong_binding = binding.clone();
    wrong_binding.cut_epoch += 1;
    assert_eq!(
        verify_block(&wrong_binding, &blocks[0], &key),
        Err(Failure::Integrity)
    );

    let mut swapped_proj = Block {
        projection: "app.other".into(),
        part: blocks[0].part,
        rows: blocks[0].rows,
        digest: blocks[0].digest.clone(),
        ciphertext: blocks[0].ciphertext.clone(),
    };
    assert_eq!(
        verify_block(&binding, &swapped_proj, &key),
        Err(Failure::Integrity)
    );

    swapped_proj.projection = blocks[0].projection.clone();
    swapped_proj.part = 1;
    assert_eq!(
        verify_block(&binding, &swapped_proj, &key),
        Err(Failure::Integrity)
    );

    swapped_proj.part = 0;
    swapped_proj.rows = 2;
    assert_eq!(
        verify_block(&binding, &swapped_proj, &key),
        Err(Failure::Integrity)
    );

    swapped_proj.rows = 1;
    swapped_proj.digest = "0".repeat(64);
    assert_eq!(
        verify_block(&binding, &swapped_proj, &key),
        Err(Failure::Integrity)
    );
}

#[test]
fn typed_value_digest_distinguishes_null_text_int_real_and_blob() {
    let binding = sample_binding();
    let key = [7u8; 32];
    let single_col = vec![crypto::ColumnMeta {
        name: "v".into(),
        kind: "text".into(),
        encrypted: false,
    }];

    let digest_for = |val: crypto::TypedValue| -> String {
        let mut sink = crypto::BatchSink::new(&binding, &key);
        let mut b = sink
            .begin_projection("app.typed", single_col.clone())
            .unwrap();
        b.push_row(vec![val]).unwrap();
        b.finish().unwrap();
        let blocks = sink.finish().unwrap();
        blocks[0].digest.clone()
    };

    let d_null = digest_for(crypto::TypedValue::Null);
    let d_empty = digest_for(crypto::TypedValue::text(String::new()).unwrap());
    let d_int = digest_for(crypto::TypedValue::Integer(1));
    let d_text_one = digest_for(crypto::TypedValue::text("1".into()).unwrap());
    let d_real = digest_for(crypto::TypedValue::RealBits(1.0_f64.to_bits()));
    let d_blob = digest_for(crypto::TypedValue::blob(b"1"));

    let distinct: BTreeSet<&String> = [&d_null, &d_empty, &d_int, &d_text_one, &d_real, &d_blob]
        .into_iter()
        .collect();
    assert_eq!(distinct.len(), 6);

    // Deterministic digest across randomized ciphertexts for identical content.
    let mut s1 = crypto::BatchSink::new(&binding, &key);
    let mut b1 = s1
        .begin_projection("app.typed", single_col.clone())
        .unwrap();
    b1.push_row(vec![crypto::TypedValue::text("same".into()).unwrap()])
        .unwrap();
    b1.finish().unwrap();
    let blk1 = s1.finish().unwrap().pop().unwrap();

    let mut s2 = crypto::BatchSink::new(&binding, &key);
    let mut b2 = s2.begin_projection("app.typed", single_col).unwrap();
    b2.push_row(vec![crypto::TypedValue::text("same".into()).unwrap()])
        .unwrap();
    b2.finish().unwrap();
    let blk2 = s2.finish().unwrap().pop().unwrap();

    assert_eq!(blk1.digest, blk2.digest);
    assert_ne!(blk1.ciphertext, blk2.ciphertext);
}

#[test]
fn dependency_resolution_expands_splits_privacy_pi_and_root_fallback() {
    let catalog = Catalog::production().unwrap();
    let (core_maps, _) = bridge::production_tables().unwrap();

    let db = Connection::open_in_memory().unwrap();
    for entry in catalog.entries(Source::Core) {
        if matches!(entry.expected_kind, SourceTableKind::Table) {
            db.execute(&format!("CREATE TABLE \"{}\" (id TEXT)", entry.table), [])
                .unwrap();
        }
    }

    // Full plan when dirty=None.
    let full = deps::resolve_plan(&catalog, &db, &core_maps, None).unwrap();
    assert!(full.pi_evidence);
    assert!(full.sequences);
    assert!(full.forget_journal);
    assert!(full.approval_proofs);
    assert!(full.stock_delegations);
    assert!(full.mappings.contains("control.users"));
    assert!(full.mappings.contains("app.users"));

    // Unknown dirty table fails closed with Failure::Schema.
    let unknown = BTreeSet::from(["totally_unknown_table".to_owned()]);
    assert_eq!(
        deps::resolve_plan(&catalog, &db, &core_maps, Some(&unknown)),
        Err(Failure::Schema)
    );

    // Authority root table degrades conservatively to full projection.
    let root_dirty = BTreeSet::from(["users".to_owned()]);
    assert_eq!(
        deps::resolve_plan(&catalog, &db, &core_maps, Some(&root_dirty)).unwrap(),
        full
    );

    // Group message change expands GroupPrivacy affected tables, group_deliveries, and Pi evidence.
    let group_dirty = BTreeSet::from(["group_messages".to_owned()]);
    let group_plan = deps::resolve_plan(&catalog, &db, &core_maps, Some(&group_dirty)).unwrap();
    assert!(group_plan.pi_evidence);
    assert!(group_plan.mappings.contains("app.group_messages"));
    assert!(group_plan.mappings.contains("app.group_deliveries"));
    assert!(group_plan.mappings.contains("app.conversation_inputs"));
    assert!(group_plan.mappings.contains("app.runtime_input_deliveries"));
    assert!(group_plan.mappings.contains("app.conversation_note_items"));
    assert!(group_plan.mappings.contains("app.runtime_sessions"));

    // Runtime projection_entries dirty activates Pi evidence + runtime_sessions.
    let pi_dirty = BTreeSet::from(["projection_entries".to_owned()]);
    let pi_plan = deps::resolve_plan(&catalog, &db, &core_maps, Some(&pi_dirty)).unwrap();
    assert!(pi_plan.pi_evidence);
    assert!(pi_plan.mappings.contains("app.runtime_sessions"));
}

#[test]
fn project_rejects_invalid_batch_or_dirty_combinations_before_payload_digest() {
    let dir = std::env::temp_dir().join(format!("r449-project-{}", Uuid::new_v4()));
    let secrets = Secrets::from_root(&[9u8; 32], None).unwrap();
    let key = [11u8; 32];

    // Baseline batch with empty payload_digest (not yet computed) must not fail on payload_digest,
    // but baseline + Some(dirty) must be rejected as Invalid.
    let baseline = Batch {
        binding: sample_binding(),
        base: None,
        checkpoint: sample_checkpoint(1, 0),
        payload_digest: String::new(),
    };
    let dirty = BTreeSet::from(["devices".to_owned()]);
    assert_eq!(
        project(&dir, &baseline, Some(&dirty), &secrets, &key).err(),
        Some(Failure::Invalid)
    );

    // Incremental batch with empty dirty set must be rejected as Invalid.
    let incremental = Batch {
        binding: sample_binding(),
        base: Some(sample_checkpoint(1, 0)),
        checkpoint: sample_checkpoint(2, 0),
        payload_digest: String::new(),
    };
    let empty = BTreeSet::new();
    assert_eq!(
        project(&dir, &incremental, Some(&empty), &secrets, &key).err(),
        Some(Failure::Invalid)
    );

    // Non-existent snapshot dir fails cleanly with Source (without touching batch.id()).
    assert_eq!(
        project(&dir, &baseline, None, &secrets, &key).err(),
        Some(Failure::Source)
    );
}

//! Tests for cross-chunk `OwnedStreamMasker` redaction and monotonic per-run `runMask`.
use super::*;
use core_domain::{
    domains::vault::{Masks, VaultKey},
    session::v1::{Event, SessionEvent},
};
use core_store::domains::vault::{Audit, Edit};

fn delta_frame(run: &Run, seq: u64, offset: u64, text: &str) -> RunEvent {
    RunEvent::Message(Frame {
        v: VERSION,
        run: run.id.clone(),
        generation: run.generation as u64,
        seq,
        request_id: None,
        message: Message::TextDelta {
            offset,
            text: text.to_owned(),
        },
    })
}

#[test]
fn run_stream_tracks_utf16_raw_offsets_and_rejects_gaps() {
    let run_masks = Arc::new(RunMasks::new());
    let mut masks = Masks::default();
    masks.include_injected("秘密密钥ABCD");
    let latest = run_masks.merge_for_test(&masks);

    let mut stream = RunStream::new(run_masks);
    // "😀" is 2 UTF-16 code units; "秘密" is 2 UTF-16 code units -> total 4.
    stream.advance_raw_offset(0, "😀秘密").unwrap();
    assert_eq!(stream.push_with_masks("😀秘密", latest.clone()), "😀");
    assert!(stream.has_pending());
    assert_eq!(stream.check_raw_offset(3), Err(CoreError::Conflict));
    stream.advance_raw_offset(4, "密钥ABCD完").unwrap();
    assert_eq!(
        stream.push_with_masks("密钥ABCD完", latest.clone()),
        "[已隐藏]完"
    );
    assert_eq!(stream.flush_with_masks(latest), "");
}

#[tokio::test]
async fn stream_masker_masks_split_deltas_and_preserves_trailing_text_on_flush() {
    isolated(|db| async move {
        let mut d = driver(&db).await;
        let key = Arc::new(VaultKey::from_root(&[11; 32], None).unwrap());
        d.vault = Some(key.clone());

        let mut tx = d.tx().await;
        tx.vault_create(
            &key,
            &json!({
                "scene": "stream-test",
                "form": {"fields": [
                    {"key": "api", "label": "API Key", "type": "password"},
                    {"key": "zh", "label": "中文口令", "type": "password"}
                ]},
                "values": {
                    "api": "sk-split-secret-9988",
                    "zh": "秘密口令甲乙"
                }
            }),
            "fixture",
            &Audit::app("fixture", None),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let (run, _start) = d.claim(false).await;
        let guard = d.engine.run_masks.register(d.ctx.wid(), &run);
        {
            let mut read = d.store.read(&d.ctx).await.unwrap();
            guard.masks().refresh(&mut read, &key).await.unwrap();
        }
        let mut stream = RunStream::new(guard.masks().clone());
        let mut cache = MediaCache::new();
        let c = call();

        // Chunk 1: prefix of ASCII secret is held back and never written to DB.
        let chunk1 = "密钥是 sk-split-";
        d.process_with_state(
            &run,
            delta_frame(&run, 1, 0, chunk1),
            &c,
            &mut cache,
            &mut stream,
        )
        .await
        .unwrap();
        let live1: String =
            sqlx::query_scalar("SELECT stream_text FROM app.chat_dispatch WHERE task_id='t'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(live1, "密钥是 ");
        assert!(!live1.contains("sk-split"));

        // Chunk 2: completes secret and ends with normal Chinese suffix matching prefix of "秘密口令甲乙".
        let chunk2 = "secret-9988，正常结尾秘密";
        let offset2 = chunk1.encode_utf16().count() as u64;
        d.process_with_state(
            &run,
            delta_frame(&run, 2, offset2, chunk2),
            &c,
            &mut cache,
            &mut stream,
        )
        .await
        .unwrap();
        let live2: String =
            sqlx::query_scalar("SELECT stream_text FROM app.chat_dispatch WHERE task_id='t'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(live2, "密钥是 [已隐藏]，正常结尾");
        assert!(stream.has_pending());

        // Flush on Finish preserves the normal trailing Chinese text ("秘密") in stream_progress.
        d.process_with_state(
            &run,
            RunEvent::Message(Frame {
                v: VERSION,
                run: run.id.clone(),
                generation: run.generation as u64,
                seq: 3,
                request_id: Some("fin-1".into()),
                message: Message::Finish {
                    output: vec![Content::Text {
                        text: "密钥是 sk-split-secret-9988，正常结尾秘密".into(),
                    }],
                    consumed_input_ids: vec!["i".into()],
                    progress_length: 0,
                },
            }),
            &c,
            &mut cache,
            &mut stream,
        )
        .await
        .unwrap();

        let (content, progress): (String, Option<String>) = sqlx::query_as(
            "SELECT content, stream_progress FROM app.transcript WHERE task_id='t' ORDER BY created_at DESC LIMIT 1",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(content, "密钥是 [已隐藏]，正常结尾秘密");
        assert_eq!(
            progress.as_deref(),
            Some("密钥是 [已隐藏]，正常结尾秘密")
        );
    })
    .await;
}

#[tokio::test]
async fn monotonic_run_mask_retains_deleted_and_rotated_secrets_until_run_ends() {
    isolated(|db| async move {
        let mut d = driver(&db).await;
        let key = Arc::new(VaultKey::from_root(&[13; 32], None).unwrap());
        d.vault = Some(key.clone());

        let mut tx = d.tx().await;
        let item = tx
            .vault_create(
                &key,
                &json!({
                    "scene": "rotate-test",
                    "form": {"fields": [{"key": "tok", "label": "Token", "type": "password"}]},
                    "values": {"tok": "old-secret-alpha-1111"}
                }),
                "fixture",
                &Audit::app("fixture", None),
            )
            .await
            .unwrap();
        let item_id = item["id"].as_str().unwrap().to_owned();
        tx.commit().await.unwrap();

        let (run, start) = d.claim(false).await;
        let guard = d.engine.run_masks.register(d.ctx.wid(), &run);
        {
            let mut read = d.store.read(&d.ctx).await.unwrap();
            guard.masks().refresh(&mut read, &key).await.unwrap();
        }
        let mut stream = RunStream::new(guard.masks().clone());
        let mut cache = MediaCache::new();
        let c = call();

        // Rotate the secret mid-run, then delete it entirely before any output or tool result!
        let mut tx = d.tx().await;
        tx.vault_edit(
            &key,
            &item_id,
            Edit::Patch,
            &json!({"expectedVersion": 1, "values": {"tok": "new-secret-beta-2222"}}),
            &Audit::app("fixture", None),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        // Trigger a refresh while the rotated secret is live, then delete the item.
        {
            let mut read = d.store.read(&d.ctx).await.unwrap();
            guard.masks().refresh(&mut read, &key).await.unwrap();
        }
        let mut tx = d.tx().await;
        tx.vault_edit(
            &key,
            &item_id,
            Edit::Delete,
            &json!({}),
            &Audit::app("fixture", None),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        // 1. Live streaming still masks BOTH old and rotated-then-deleted secrets across chunks.
        let part1 = "old-secret-";
        let part2 = "alpha-1111 and new-secret-";
        let part3 = "beta-2222!";
        d.process_with_state(&run, delta_frame(&run, 1, 0, part1), &c, &mut cache, &mut stream)
            .await
            .unwrap();
        let off2 = part1.encode_utf16().count() as u64;
        d.process_with_state(&run, delta_frame(&run, 2, off2, part2), &c, &mut cache, &mut stream)
            .await
            .unwrap();
        let off3 = off2 + part2.encode_utf16().count() as u64;
        d.process_with_state(&run, delta_frame(&run, 3, off3, part3), &c, &mut cache, &mut stream)
            .await
            .unwrap();
        let live: String =
            sqlx::query_scalar("SELECT stream_text FROM app.chat_dispatch WHERE task_id='t'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(live, "[已隐藏] and [已隐藏]!");

        // 2. ActiveToolPorts redacts tool results with the active run's monotonic mask.
        let tool_ports = ActiveToolPorts::new(
            d.engine.ports.clone(),
            d.engine.run_masks.clone(),
            d.ctx.wid(),
            Some("t".into()),
            d.vault.clone(),
        );
        let mut tool_result = ToolResult {
            call_id: "call-1".into(),
            outcome: ToolOutcome::Succeeded,
            result: json!({"text": "saw old-secret-alpha-1111 and new-secret-beta-2222"}),
            media: vec![],
        };
        {
            let mut tx = d.tx().await;
            tool_ports
                .mask_result(&mut tx, "call-1", &mut tool_result)
                .await
                .unwrap();
        }
        assert_eq!(
            tool_result.result["text"],
            "saw [已隐藏] and [已隐藏]"
        );

        // 3. Checkpoint sanitization masks deleted secrets before persisting session_event.
        let mut snapshot = d
            .store
            .read(&d.ctx)
            .await
            .unwrap()
            .load_run(&run, start)
            .await
            .unwrap()
            .history;
        snapshot.events = vec![SessionEvent {
            conversation_id: run.conversation.clone(),
            event_id: "ev-masked".into(),
            parent_id: Some(snapshot.checkpoint.branch_head.clone()),
            schema_version: 1,
            seq: 1,
            created_ms: now(),
            source_ref: None,
            event: Event::Assistant {
                content: vec![Content::Text {
                    text: "cp old-secret-alpha-1111 / new-secret-beta-2222".into(),
                }],
            },
        }];
        snapshot.checkpoint.through = 1;
        snapshot.checkpoint.branch_head = "ev-masked".into();
        d.process_with_state(
            &run,
            RunEvent::Checkpoint {
                seq: 4,
                request_id: "cp-1".into(),
                id: "cp-1".into(),
                snapshot: Box::new(snapshot),
            },
            &c,
            &mut cache,
            &mut stream,
        )
        .await
        .unwrap();
        let saved_ev: String = sqlx::query_scalar(
            "SELECT payload::text FROM app.session_event WHERE event_id='ev-masked'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(!saved_ev.contains("old-secret-alpha-1111"));
        assert!(!saved_ev.contains("new-secret-beta-2222"));

        // 4. Final Finish persistence masks deleted secrets in transcript, message, and task summary.
        d.process_with_state(
            &run,
            RunEvent::Message(Frame {
                v: VERSION,
                run: run.id.clone(),
                generation: run.generation as u64,
                seq: 5,
                request_id: Some("fin-2".into()),
                message: Message::Finish {
                    output: vec![Content::Text {
                        text: "final old-secret-alpha-1111 + new-secret-beta-2222".into(),
                    }],
                    consumed_input_ids: vec!["i".into()],
                    progress_length: 0,
                },
            }),
            &c,
            &mut cache,
            &mut stream,
        )
        .await
        .unwrap();
        let (summary, message): (String, String) = sqlx::query_as(
            "SELECT t.result_summary, m.content FROM app.tasks t JOIN app.message m ON m.task_id=t.id WHERE t.id='t'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(summary, "final [已隐藏] + [已隐藏]");
        assert_eq!(message, "final [已隐藏] + [已隐藏]");

        // 5. Dropping guard releases the run mask from registry.
        drop(guard);
        assert!(d.engine.run_masks.for_run(d.ctx.wid(), &run.id).is_none());
        assert!(d.engine.run_masks.for_task(d.ctx.wid(), "t").is_none());
    })
    .await;
}

use super::*;
use core_domain::{domains::vault::VaultKey, legacy_digest::hash};
use core_store::domains::{
    devices::{DeviceReceipt, PreparedDeviceResult},
    vault::{Audit, Edit},
};
use devices::{Link, ReceiptStatus, Runtime as _};

fn proof<'a>(op: &'a Operation, wire: &'a str) -> devices::ReceiptProof<'a> {
    devices::ReceiptProof {
        id: &op.call_id,
        device: &op.target,
        digest: &op.hash,
        wire_hash: wire,
        failed: false,
    }
}

pub(super) fn owner() -> devices::Owner {
    devices::Owner {
        workspace: "personal".into(),
        user: "fixture".into(),
        core: "personal".into(),
        public_core: "public".into(),
        nex_user: None,
        host: None,
    }
}

// Bind an actual D04 connection to the tool attempt created by the D08 driver.
pub(super) async fn device(db: &Database, d: &Driver) -> Link {
    let link = Link {
        device: "d".into(),
        credential: "credential".into(),
        generation: 1,
        socket: uuid::Uuid::new_v4(),
        phone: false,
        session: None,
    };
    db.seed(
        &d.store,
        &d.ctx,
        &d.fence,
        include_str!("../../../../../../fixtures/D08/device-review.sql"),
    )
    .await;
    db.seed(&d.store,&d.ctx,&d.fence,&format!("
        INSERT INTO app.device_credentials(wid,id,device_id,family_id,generation,access_hash,refresh_hash,status,
          issued_at,access_expires_at,refresh_idle_expires_at,family_expires_at)
          VALUES(app.current_wid(),'credential','d','family',1,repeat('a',64),repeat('b',64),'active',
                 1,9000000000000,9000000000000,9000000000000);
        UPDATE app.devices SET connection='{socket}';
        UPDATE app.device_dispatch SET connection='{socket}',cut_id='{cut}',cut_epoch={cut_epoch},owner_epoch={epoch};
        DELETE FROM app.device_receipt_reviews WHERE call_id='call';
        UPDATE app.device_calls SET status='running',lease_issued_at=1,lease_expires_at=99 WHERE id='call';",
        socket=link.socket,cut=d.fence.cut_id(),cut_epoch=d.fence.cut_epoch(),epoch=d.fence.epoch())).await;
    link
}

pub(super) async fn outside(d: &Driver, key: &VaultKey, body: Value) -> PreparedDeviceResult {
    let masks = d
        .store
        .read(&d.ctx)
        .await
        .unwrap()
        .device_masks(key)
        .await
        .unwrap();
    tokio::task::spawn_blocking(move || masks.prepare(&body))
        .await
        .unwrap()
        .unwrap()
}

async fn register(
    d: &Driver,
    link: &Link,
    p: &devices::ReceiptProof<'_>,
    result: &PreparedDeviceResult,
) -> Result<ReceiptStatus> {
    let peer = bridge();
    let receipt = DeviceReceipt {
        link,
        proof: p,
        result,
        runtime: &peer,
    };
    d.store.register_result(&d.ctx, &d.fence, &receipt).await
}

async fn add_mask(d: &Driver, key: &VaultKey) -> String {
    let mut tx = d.tx().await;
    let item=tx.vault_create(key,&json!({"scene":"site","form":{"fields":[{"key":"pwd","label":"PIN","type":"password"}]},
          "values":{"pwd":"fixture-canary"}}),"fixture",&Audit::app("fixture",None)).await.unwrap();
    tx.commit().await.unwrap();
    item["id"].as_str().unwrap().into()
}

#[tokio::test]
async fn device_policy_change_rejects_both_ledgers_until_remasked() {
    async fn run(db: Database) {
        let d = driver(&db).await;
        let (_, _, op) = registration::sending(&d).await;
        let link = device(&db, &d).await;
        let key = VaultKey::from_root(&[1; 32], None).unwrap();
        let body = json!({"text":"fixture-canary"});
        let wire = hash(&body.to_string());
        let p = proof(&op, &wire);
        let stale = outside(&d, &key, body.clone()).await;
        let id = add_mask(&d, &key).await;
        let audit = Audit::app("fixture", None);
        let reject = |res| {
            assert!(matches!(
                res,
                Err(CoreError::Vault {
                    code: Some("device_masks_changed"),
                    ..
                })
            ))
        };
        reject(register(&d, &link, &p, &stale).await);
        let masked = outside(&d, &key, body.clone()).await;
        let mut tx = d.tx().await;
        tx.vault_edit(&key, &id, Edit::Delete, &json!({}), &audit)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        reject(register(&d, &link, &p, &masked).await);
        let mut tx = d.tx().await;
        tx.vault_edit(
            &key,
            &id,
            Edit::Restore,
            &json!({"expectedVersion":2}),
            &audit,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        reject(register(&d, &link, &p, &masked).await);
        let untouched:bool=sqlx::query_scalar("SELECT (SELECT received_at IS NULL AND result_json IS NULL AND result_hash IS NULL AND wire_hash IS NULL FROM app.device_calls)
           AND (SELECT status='executing' AND result_json IS NULL AND result_hash IS NULL FROM app.tool_calls)
           AND (SELECT state='sending' FROM app.outbox WHERE kind='runtime.tool')
           AND NOT EXISTS(SELECT FROM app.runtime_receipt WHERE kind='tool')
           AND NOT EXISTS(SELECT FROM app.runtime_deliveries)").fetch_one(&db.admin).await.unwrap();
        assert!(untouched);
        let fresh = outside(&d, &key, body).await;
        assert_eq!(
            register(&d, &link, &p, &fresh).await,
            Ok(ReceiptStatus::Settled)
        );
        let text = d
            .store
            .read(&d.ctx)
            .await
            .unwrap()
            .device_call_result(&owner(), "d", "call")
            .await
            .unwrap()
            .unwrap();
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["text"], "[已隐藏]");
        assert!(!text.contains("fixture-canary"));
        let stored:bool=sqlx::query_scalar("SELECT d.result_in_tool AND d.result_json='null' AND d.result_hash=t.result_hash
          AND d.wire_hash=$1 AND t.result_hash=$2 FROM app.device_calls d JOIN app.tool_calls t USING(wid,id)")
            .bind(&wire).bind(hash(&text)).fetch_one(&db.admin).await.unwrap();
        assert!(stored);
    }
    isolated(run).await;
}

#[tokio::test]
async fn large_device_result_is_written_once_by_the_runtime_bridge() {
    async fn run(db: Database) {
        let d = driver(&db).await;
        let (_, _, op) = registration::sending(&d).await;
        let link = device(&db, &d).await;
        let key = VaultKey::from_root(&[1; 32], None).unwrap();
        add_mask(&d, &key).await;
        let size = 35 * 1024 * 1024;
        let body = format!(r#""{}fixture-canary""#, "z".repeat(size));
        let wire = hash(&body);
        let frame = format!(
            r#"{{"type":"result","callId":"call","argumentHash":"{}","resultHash":"{wire}","result":{body}}}"#,
            op.hash
        );
        drop(body);
        d.store.renew(&d.ctx, &d.fence).await.unwrap();
        let received = Instant::now();
        let (value, verified) = tokio::task::spawn_blocking(move || {
            let receipt: core_wire::domains::devices::Receipt<'_> =
                serde_json::from_str(&frame).unwrap();
            let digest = hash(&devices::device_result_json(receipt.result.get()).unwrap());
            assert_eq!(receipt.result_hash, digest);
            let value: Value = serde_json::from_str(receipt.result.get()).unwrap();
            (
                value,
                (
                    receipt.call_id,
                    receipt.argument_hash,
                    digest,
                    receipt.failed,
                ),
            )
        })
        .await
        .unwrap();
        let p = devices::ReceiptProof {
            id: &verified.0,
            device: &link.device,
            digest: &verified.1,
            wire_hash: &verified.2,
            failed: verified.3,
        };
        let result = outside(&d, &key, value).await;
        let prepared = received.elapsed();
        let start = Instant::now();
        let status = register(&d, &link, &p, &result).await.unwrap();
        let write = start.elapsed();
        eprintln!(
            "D04/D08 35 MiB prepare={prepared:?} register+commit={write:?} total={:?}",
            received.elapsed()
        );
        assert_eq!(status, ReceiptStatus::Settled);
        assert_eq!(
            register(&d, &link, &p, &result).await,
            Ok(ReceiptStatus::Settled)
        );
        let (length,only_copy,compression):(i32,bool,Option<String>)=sqlx::query_as(
            "SELECT octet_length(t.result_json),d.result_in_tool AND d.result_json='null'
            AND d.result_hash=t.result_hash AND d.wire_hash=$1 AND r.digest=t.result_hash AND r.device_receipt
            AND (SELECT count(*)=1 FROM app.runtime_deliveries)
            AND (SELECT count(*)=1 FROM app.audit_records WHERE action='tool.receipt')
            AND (SELECT state='sent' AND attempts=1 FROM app.outbox WHERE kind='runtime.tool'),
            pg_column_compression(t.result_json) FROM app.tool_calls t JOIN app.device_calls d USING(wid,id)
            JOIN app.runtime_receipt r ON r.run_id=t.delivery_run AND r.kind='tool'")
            .bind(&wire).fetch_one(&db.admin).await.unwrap();
        assert!(only_copy);
        assert_eq!(length as usize, size + "\"[已隐藏]\"".len());
        let mut read = d.store.read(&d.ctx).await.unwrap();
        let saved = read
            .device_call_result(&owner(), "d", "call")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.len(), length as usize);
        assert!(saved.ends_with("[已隐藏]\"") && !saved.contains("fixture-canary"));
        let stored: String =
            sqlx::query_scalar("SELECT result_hash FROM app.tool_calls WHERE id='call'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(hash(&saved), stored);
        assert_ne!(stored, wire);
        drop(read);
        eprintln!("D04/D08 tool result compression={compression:?}");
        let lz4: bool = sqlx::query_scalar(
            "SELECT 'lz4'=ANY(enumvals) FROM pg_settings WHERE name='default_toast_compression'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        if lz4 {
            assert_eq!(compression.as_deref(), Some("lz4"));
        }
        // Measure registration through COMMIT after masking and encoding.
        // Local PG17 measured 153 ms in one run and up to 493 ms on the shared
        // host. Use D04's one-second limit, below the 2 s writer deadline.
        assert!(write < Duration::from_secs(1), "{write:?}");
    }
    isolated(run).await;
}

#[tokio::test]
async fn invalid_tool_proofs_and_forgotten_tasks_never_fall_back_to_device_storage() {
    async fn run(db: Database) {
        let d = driver(&db).await;
        let (_, _, op) = registration::sending(&d).await;
        let _link = device(&db, &d).await;
        let wire = hash("null");
        let masked = devices::MaskedResult {
            json: "null",
            digest: &wire,
        };
        let peer = bridge();
        for bad in [
            devices::ReceiptProof {
                device: "another",
                ..proof(&op, &wire)
            },
            devices::ReceiptProof {
                digest: "another",
                ..proof(&op, &wire)
            },
            proof(&op, ""),
        ] {
            assert!(peer.settle(&mut d.tx().await, &bad, masked).await.is_err());
        }
        let p = proof(&op, &wire);
        use core_domain::access::Principal;
        for (principal, session) in [
            (Principal::User("another".into()), Some("another-session")),
            (Principal::Device("another".into()), None),
            (Principal::ExternalBot("b".into()), None),
        ] {
            let ctx = super::wake::caller(db.wid, principal, session)
                .await
                .unwrap();
            let mut tx = d.store.write(&ctx, &d.fence).await.unwrap();
            assert_eq!(
                peer.settle(&mut tx, &p, masked).await,
                Err(CoreError::NotFound)
            );
        }
        db.seed(
            &d.store,
            &d.ctx,
            &d.fence,
            "INSERT INTO app.memory_forgotten_tasks VALUES(app.current_wid(),'t')",
        )
        .await;
        assert_eq!(
            peer.settle(&mut d.tx().await, &p, masked).await,
            Err(CoreError::NotFound)
        );
        let clear:bool=sqlx::query_scalar("SELECT (SELECT received_at IS NULL FROM app.device_calls)
          AND (SELECT status='executing' FROM app.tool_calls) AND NOT EXISTS(SELECT FROM app.runtime_receipt WHERE kind='tool')")
           .fetch_one(&db.admin).await.unwrap();
        assert!(clear);
    }
    isolated(run).await;
}

#[tokio::test]
async fn only_a_device_dispatch_without_a_tool_keeps_its_body() {
    async fn run(db: Database) {
        let d = driver(&db).await;
        let (_, _, op) = registration::sending(&d).await;
        let link = device(&db, &d).await;
        db.seed(&d.store,&d.ctx,&d.fence,"INSERT INTO app.device_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,
          local_grant_id,grant_version,local_policy_version,status,delivery_count,lease_seq,deadline_at,created_at,version,result_in_tool)
          VALUES(app.current_wid(),'native','personal','fixture','b','device','d','g','l',1,1,'unknown',1,1,100,1,1,false);
          INSERT INTO app.device_dispatch(wid,id,device_id,credential_id,connection,cut_id,cut_epoch,owner_epoch,task_id,conversation_id,tool,argument_hash,read_only)
          SELECT wid,'native',device_id,credential_id,connection,cut_id,cut_epoch,owner_epoch,task_id,conversation_id,tool,argument_hash,read_only
            FROM app.device_dispatch WHERE id='call'").await;
        let raw = json!({"native":true});
        let wire = hash(&raw.to_string());
        let p = devices::ReceiptProof {
            id: "native",
            ..proof(&op, &wire)
        };
        let result = outside(
            &d,
            &VaultKey::from_root(&[1; 32], None).unwrap(),
            raw.clone(),
        )
        .await;
        assert_eq!(
            register(&d, &link, &p, &result).await,
            Ok(ReceiptStatus::Settled)
        );
        let mut read = d.store.read(&d.ctx).await.unwrap();
        assert_eq!(
            read.device_call_result(&owner(), "d", "native")
                .await
                .unwrap(),
            Some(raw.to_string())
        );
        let ok:bool=sqlx::query_scalar("SELECT (SELECT NOT result_in_tool AND result_json=$1 FROM app.device_calls WHERE id='native')
          AND (SELECT status='executing' AND result_hash IS NULL FROM app.tool_calls)
          AND NOT EXISTS(SELECT FROM app.runtime_receipt WHERE kind='tool')").bind(raw.to_string()).fetch_one(&db.admin).await.unwrap();
        assert!(ok);
    }
    isolated(run).await;
}

#[tokio::test]
async fn prepared_device_receipt_can_reconcile_an_unknown_attempt() {
    isolated(|db| async move {
        let d = driver(&db).await;
        let (run, attempt, op) = registration::sending(&d).await;
        let mut tx = d.tx().await;
        tx.settle_tool_effect(&attempt, &op, Dispatch::Unknown, &Fake)
            .await
            .unwrap();
        tx.interrupt_run(&run, RunOutcome::UnknownEffect, &Fake)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let key = VaultKey::from_root(&[1; 32], None).unwrap();
        let raw = r#"{ "items": [1.0, 2] }"#;
        let wire = hash(&devices::device_result_json(raw).unwrap());
        let p = proof(&op, &wire);
        let link = device(&db, &d).await;
        let result = outside(&d, &key, serde_json::from_str(raw).unwrap()).await;
        assert_eq!(
            register(&d, &link, &p, &result).await,
            Ok(ReceiptStatus::Settled)
        );
        let state: bool = sqlx::query_scalar(
            "SELECT (SELECT status='succeeded' FROM app.tool_calls)
            AND (SELECT state='sent' AND attempts=1 FROM app.outbox)
            AND (SELECT count(*)=1 FROM app.call_reconciliations)
            AND (SELECT status='queued' FROM app.tasks)",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(state);
    })
    .await;
}

#[tokio::test]
async fn worker_completion_preserves_the_authoritative_device_receipt() {
    async fn run(db: Database) {
        let d = driver(&db).await;
        let (_, attempt, op) = registration::sending(&d).await;
        let key = VaultKey::from_root(&[1; 32], None).unwrap();
        let raw = r#"{"device":"original"}"#;
        let wire = hash(&devices::device_result_json(raw).unwrap());
        let p = proof(&op, &wire);
        let link = device(&db, &d).await;
        let prepared = outside(&d, &key, serde_json::from_str(raw).unwrap()).await;
        assert_eq!(
            register(&d, &link, &p, &prepared).await,
            Ok(ReceiptStatus::Settled)
        );

        let snapshot="SELECT jsonb_build_array(c.version,c.status,c.result_json,c.result_hash,o.state,o.attempts,
            o.receipt_ref,r.digest,(SELECT count(*) FROM app.runtime_deliveries),
            (SELECT count(*) FROM app.audit_records WHERE action='tool.receipt'),r.device_receipt)
            FROM app.tool_calls c JOIN app.outbox o USING(effect_key)
            JOIN app.runtime_receipt r ON r.run_id=c.delivery_run AND r.request_id=o.attempt_id::text AND r.kind='tool'";
        let before: Value = sqlx::query_scalar(snapshot)
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(before[3], wire);
        assert_eq!(before[4], "sent");
        assert_eq!(before[9], 1);
        assert_eq!(before[10], true);
        // Only the original device receipt is idempotent. A changed
        // wire proof or outcome must not turn into a worker completion.
        let altered = json!({"device":"changed"});
        let altered_wire = hash(&altered.to_string());
        let altered_result = outside(&d, &key, altered).await;
        assert_eq!(
            register(&d, &link, &proof(&op, &altered_wire), &altered_result).await,
            Err(CoreError::Conflict)
        );
        let flipped = devices::ReceiptProof {
            failed: true,
            ..proof(&op, &wire)
        };
        assert_eq!(
            register(&d, &link, &flipped, &prepared).await,
            Err(CoreError::Conflict)
        );
        for observed in [
            Dispatch::Delivered(ToolResult {
                call_id: op.call_id.clone(),
                outcome: ToolOutcome::Succeeded,
                result: json!({"worker":"transport"}),
                media: vec![],
            }),
            Dispatch::Unknown,
        ] {
            let receipt = ToolReceipt {
                attempt: &attempt,
                operation: &op,
                result: &observed,
                mask: &Fake,
            };
            assert_eq!(
                d.store.register_result(&d.ctx, &d.fence, &receipt).await,
                Ok(())
            );
            let after: Value = sqlx::query_scalar(snapshot)
                .fetch_one(&db.admin)
                .await
                .unwrap();
            assert_eq!(after, before);
        }
        let mut wrong = op;
        wrong.version += 1;
        let receipt = ToolReceipt {
            attempt: &attempt,
            operation: &wrong,
            result: &Dispatch::Unknown,
            mask: &Fake,
        };
        assert_eq!(
            d.store.register_result(&d.ctx, &d.fence, &receipt).await,
            Err(CoreError::InputMismatch)
        );
    }
    isolated(run).await;
}

#[tokio::test]
async fn stopped_device_exec_accepts_the_receipt_before_lease_expiry() {
    isolated(|db| async move {
        let d = driver(&db).await;
        let (run, intent) = proposal(&d, "device.exec").await;
        let mut tx = d.tx().await;
        assert!(matches!(
            tx.propose(&run, &intent, &Fake).await.unwrap(),
            Reply::Pending(PendingState::Approval)
        ));
        tx.interrupt_run(&run, RunOutcome::AwaitingApproval, &Fake)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = d.tx().await;
        tx.lock_workflow().await.unwrap();
        let pending = tx.operation("call").await.unwrap();
        tx.decide_tool("call", &pending.hash, pending.version, true)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let _ = d.claim(false).await;
        let mut tx = d.tx().await;
        tx.lock_workflow().await.unwrap();
        let attempt = tx.claim_due(TOOLS, 1).await.unwrap().pop().unwrap();
        let op = tx.begin_effect(&attempt, &Fake).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let raw = r#"{"result":"device reply"}"#;
        let wire = hash(&devices::device_result_json(raw).unwrap());
        let p = proof(&op, &wire);
        let key = VaultKey::from_root(&[1; 32], None).unwrap();
        let link = device(&db, &d).await;
        let prepared = outside(&d, &key, serde_json::from_str(raw).unwrap()).await;
        let mut tx = d.tx().await;
        tx.stop_tasks(std::slice::from_ref(&op.task), "stop", &Local)
            .await
            .unwrap();
        let before: bool = sqlx::query_scalar(
            "SELECT c.status='executing' AND o.state='sending' AND o.claim_until>clock_timestamp()
            FROM app.tool_calls c JOIN app.outbox o USING(effect_key)",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(before);
        tx.commit().await.unwrap();
        let stopped: bool = sqlx::query_scalar(
            "SELECT c.status='unknown' AND o.state='unknown' AND o.claim_until IS NULL
            FROM app.tool_calls c JOIN app.outbox o USING(effect_key)",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(stopped);
        assert_eq!(
            register(&d, &link, &p, &prepared).await,
            Ok(ReceiptStatus::Settled)
        );
        assert_eq!(
            register(&d, &link, &p, &prepared).await,
            Ok(ReceiptStatus::Settled)
        );
        let mut tx = d.tx().await;
        tx.lock_workflow().await.unwrap();
        assert!(tx.claim_due(TOOLS, 1).await.unwrap().is_empty());
        tx.commit().await.unwrap();
        let mut tx = d.tx().await;
        assert_eq!(tx.drain_stops(&Fake).await.unwrap().attempted, 1);
        tx.commit().await.unwrap();
        let ok: bool = sqlx::query_scalar(
            "SELECT (SELECT state='sent' AND attempts=1 AND attempt_id=$1 FROM app.outbox)
            AND (SELECT status='succeeded' AND result_hash=$2 FROM app.tool_calls)
            AND (SELECT count(*)=1 FROM app.call_reconciliations)
            AND (SELECT status='cancelled' AND ended_at IS NOT NULL FROM app.tasks)",
        )
        .bind(attempt.attempt_id)
        .bind(&wire)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(ok);
    })
    .await;
}

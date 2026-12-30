use super::*;
use core_domain::domains::vault::VaultKey;
use core_store::{
    domains::{
        devices::{DeviceReceipt, PreparedDeviceResult},
        vault::Audit,
    },
    postgres::PgStore,
};

// Both tests time registration through COMMIT. Masking and encoding must
// finish outside the write transaction. Leave room for disk variance.
const LARGE_RECEIPT_WRITE_LIMIT: Duration = Duration::from_secs(1);

// This ordinary text looks like a missing old vault reference.
pub(super) const LITERAL: &str = r#"{"text":"sec_abcdefghijkl.field"}"#;

pub(super) fn vault_key() -> VaultKey {
    VaultKey::from_root(&[71; 32], None).unwrap()
}

pub(super) async fn add_mask(
    store: &PgStore,
    ctx: &WorkspaceContext,
    f: &WriteFence,
    value: &str,
) -> String {
    let mut tx = store.write(ctx, f).await.unwrap();
    let item = tx.vault_create(&vault_key(), &json!({"scene":"test", "form":{"fields":[{"label":"test","type":"password","key":"field"}]},
        "values":{"field":value}}), "test", &Audit::app("test", None)).await.unwrap();
    tx.commit().await.unwrap();
    item["id"].as_str().unwrap().to_owned()
}

pub(super) async fn prepared(
    store: &PgStore,
    ctx: &WorkspaceContext,
    value: Value,
) -> PreparedDeviceResult {
    let masks = store
        .read(ctx)
        .await
        .unwrap()
        .device_masks(&vault_key())
        .await
        .unwrap();
    tokio::task::spawn_blocking(move || masks.prepare(&value))
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn large_device_receipt_stays_well_inside_the_write_limit() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (fixture, link) = pending_call(&db, &store, &ctx, &f, &"a".repeat(64), "large").await;
        let secret = "A".repeat(1023) + "B";
        add_mask(&store, &ctx, &f, &secret).await;
        let size = 35 * 1024 * 1024;
        let payload = "A".repeat(size) + &secret;
        let wire = hash(&format!("\"{payload}\""));
        let proof = ReceiptProof {
            id: "large",
            device: &link.device,
            digest: &hash("{}"),
            wire_hash: &wire,
            failed: false,
        };
        let start = std::time::Instant::now();
        let result = prepared(&store, &ctx, Value::String(payload)).await;
        let prep = start.elapsed();
        let receipt = DeviceReceipt {
            link: &link,
            proof: &proof,
            result: &result,
            runtime: &fixture,
        };
        let start = std::time::Instant::now();
        let status = store.register_result(&ctx, &f, &receipt).await.unwrap();
        let elapsed = start.elapsed();
        eprintln!(
            "D04 35 MiB with 1024-byte mask, preparation {prep:?}, registration including commit {elapsed:?}"
        );
        assert_eq!(status, ReceiptStatus::Settled);
        let expected = hash(&format!(r#""{}[已隐藏]""#, "A".repeat(size)));
        let stored_once: bool = sqlx::query_scalar(
            "SELECT d.status='succeeded' AND d.result_json='null' AND d.result_in_tool
             AND d.result_hash=$1 AND d.wire_hash=$2 AND d.received_at IS NOT NULL
             AND t.status='succeeded' AND t.result_hash=d.result_hash AND t.result_json IS NOT NULL
             AND strpos(t.result_json,'[已隐藏]')>0
             FROM app.device_calls d JOIN app.tool_calls t USING(wid,id) WHERE d.id='large'",
        )
        .bind(&expected)
        .bind(&wire)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(stored_once);
        assert_ne!(expected, wire);
        assert!(elapsed < LARGE_RECEIPT_WRITE_LIMIT, "{elapsed:?}");
    }
    isolated(run).await;
}

#[tokio::test]
async fn rotated_masks_reject_old_preparation_without_settling() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (fixture, link) = pending_call(&db, &store, &ctx, &f, &"a".repeat(64), "rotated").await;
        let data = json!({"text":"prior-value private-value"});
        let proof = ReceiptProof {
            id: "rotated",
            device: &link.device,
            digest: &hash("{}"),
            wire_hash: &hash(&data.to_string()),
            failed: false,
        };
        let stale = prepared(&store, &ctx, data.clone()).await;
        let id = add_mask(&store, &ctx, &f, "prior-value").await;
        let receipt = DeviceReceipt {
            link: &link,
            proof: &proof,
            result: &stale,
            runtime: &fixture,
        };
        assert!(matches!(
            store.register_result(&ctx, &f, &receipt).await,
            Err(CoreError::Vault {
                code: Some("device_masks_changed"),
                ..
            })
        ));
        assert_eq!(fixture.count.load(Ordering::SeqCst), 0);
        let untouched: bool = sqlx::query_scalar(
            "SELECT d.received_at IS NULL AND d.result_json='null'
            AND d.result_hash IS NULL AND d.wire_hash IS NULL AND t.status='executing'
            AND t.result_json IS NULL AND t.result_hash IS NULL
            FROM app.device_calls d JOIN app.tool_calls t USING(wid,id) WHERE d.id='rotated'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(untouched);
        let app = device_app(&store, &ctx, &link.device);
        // Hold a real vault edit uncommitted. The receipt references the old
        // epoch and must re-mask both values once the edit commits.
        let mut edit = store.write(&ctx, &f).await.unwrap();
        edit.vault_edit(
            &vault_key(),
            &id,
            core_store::domains::vault::Edit::Patch,
            &json!({"expectedVersion":1,"values":{"field":"private-value"}}),
            &Audit::app("test", None),
        )
        .await
        .unwrap();
        let rotate = async {
            timeout(Duration::from_secs(1), async {
                loop {
                    if sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock')")
                        .fetch_one(&db.admin).await.unwrap() {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            }).await.expect("receipt did not wait for the vault edit");
            edit.commit().await.unwrap();
        };
        let budget = call();
        let (outcome, ()) = tokio::join!(
            dcp::register_device_result(&app, &ctx, &f, &link, (&proof, data), &fixture, &budget),
            rotate
        );
        assert_eq!(outcome.unwrap(), ReceiptStatus::Settled);
        let stored: String = sqlx::query_scalar(
            "SELECT result_json FROM app.tool_calls WHERE wid=$1 AND id='rotated'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(stored, r#"{"text":"[已隐藏] [已隐藏]","masked":2}"#);
        assert_eq!(fixture.count.load(Ordering::SeqCst), 1);
        // Losing the ACK and reusing the very first snapshot must only
        // compare the original wire proof, never try to settle it again.
        assert_eq!(
            store.register_result(&ctx, &f, &receipt).await.unwrap(),
            ReceiptStatus::Settled
        );
        assert_eq!(fixture.count.load(Ordering::SeqCst), 1);
    }
    isolated(run).await;
}

#[tokio::test]
async fn tool_owns_one_large_body_and_duplicate_ack_reuses_the_digest() {
    async fn run(db: Database) {
        // One runtime connection also proves that the read snapshot has
        // been returned before registration can begin.
        let store = db.single_store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (fixture, link) = pending_call(&db, &store, &ctx, &f, &"a".repeat(64), "tool").await;
        let secret = "A".repeat(1023) + "B";
        add_mask(&store, &ctx, &f, &secret).await;
        let size = 35 * 1024 * 1024;
        let body = format!(r#""{}{}""#, "A".repeat(size), secret);
        let wire = hash(&body);
        let message = format!(
            r#"{{"type":"result","callId":"tool","argumentHash":"{}","resultHash":"{wire}","result":{body}}}"#,
            hash("{}")
        );
        drop(body);
        let received = std::time::Instant::now();
        let (mut frame, meta) = tokio::task::spawn_blocking(move || dcp::decode_frame(&message))
            .await
            .unwrap()
            .unwrap();
        let (id, digest, wire, failed) = meta.unwrap();
        let proof = ReceiptProof {
            id: &id,
            device: &link.device,
            digest: &digest,
            wire_hash: &wire,
            failed,
        };
        let result = prepared(&store, &ctx, frame["result"].take()).await;
        let receipt = DeviceReceipt {
            link: &link,
            proof: &proof,
            result: &result,
            runtime: &fixture,
        };
        let writing = std::time::Instant::now();
        let status = store.register_result(&ctx, &f, &receipt).await.unwrap();
        let elapsed = writing.elapsed();
        eprintln!(
            "D04 tool 35 MiB receive through commit {:?}, registration including commit {elapsed:?}",
            received.elapsed()
        );
        assert_eq!(status, ReceiptStatus::Settled);
        assert_eq!(
            store.register_result(&ctx, &f, &receipt).await.unwrap(),
            ReceiptStatus::Settled
        );
        assert_eq!(fixture.count.load(Ordering::SeqCst), 1);
        let (single,stored_hash):(bool,String)=sqlx::query_as("SELECT d.result_in_tool AND d.result_json='null'
             AND d.result_hash=t.result_hash AND d.wire_hash=$1 AND t.status='succeeded' AND t.version=2
             AND t.result_json IS NOT NULL, d.result_hash FROM app.device_calls d JOIN app.tool_calls t USING(wid,id)
             WHERE d.id='tool'").bind(&wire).fetch_one(&db.admin).await.unwrap();
        assert!(single);
        let json: String =
            sqlx::query_scalar("SELECT result_json FROM app.tool_calls WHERE wid=$1 AND id='tool'")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(json.len(), size + "\"[已隐藏]\"".len());
        assert!(json.ends_with("[已隐藏]\""));
        assert_eq!(hash(&json), stored_hash);
        assert_ne!(wire, stored_hash);
        assert!(elapsed < LARGE_RECEIPT_WRITE_LIMIT, "{elapsed:?}");
    }
    isolated(run).await;
}

#[tokio::test]
async fn incompressible_35_mib_tool_result_reaches_disk_once() {
    isolated(|db| large_tool_result(db, true)).await;
}

#[tokio::test]
async fn structured_35_mib_tool_result_is_prepared_before_writing() {
    isolated(|db| large_tool_result(db, false)).await;
}

// This isolated store has no service lease worker. Keep the same writer
// generation alive during CPU work, including slow debug builds.
async fn with_lease<T>(store: &PgStore, work: impl Future<Output = T>) -> T {
    tokio::pin!(work);
    loop {
        tokio::select! {
            value = &mut work => return value,
            () = tokio::time::sleep(Duration::from_secs(5)) => store.renew_current().await.unwrap(),
        }
    }
}

async fn large_tool_result(db: Database, binary: bool) {
    const SIZE: usize = 35 * 1024 * 1024;
    let store = db.single_store().await;
    let (ctx, _) = workspace(db.wid, 1);
    let f = ctx.claim(&store, &call()).await.unwrap();
    db.seed(&store, &ctx, &f, SEED).await;
    let (fixture, link) = pending_call(&db, &store, &ctx, &f, &"c".repeat(64), "large-tool").await;
    add_mask(&store, &ctx, &f, "fixture-absent-mask").await;
    let (frame, size) = with_lease(&store, tokio::task::spawn_blocking(move || {
        use std::fmt::Write;
        let mut body = String::with_capacity(SIZE+256);
        if binary {
            use base64::{Engine,engine::general_purpose::STANDARD};
            use ring::rand::{SecureRandom,SystemRandom};
            let mut bytes = vec![0;SIZE/4*3];
            SystemRandom::new().fill(&mut bytes).unwrap();
            body.push('"');
            STANDARD.encode_string(&bytes,&mut body);
            body.push('"');
        } else {
            body.push('[');
            let text = "structured-row".repeat(11);
            let mut i = 0;
            while body.len() < SIZE {
                write!(body,r#"{{"id":{i},"value":"{text}","ok":true}},"#).unwrap();
                i+=1;
            }
            body.pop();
            body.push(']');
        }
        let frame=format!(r#"{{"type":"result","callId":"large-tool","argumentHash":"{}","resultHash":"{}","result":{body}}}"#,hash("{}"), hash(&body));
        (Message::Text(frame.into()),body.len())
    })).await.unwrap();
    store.renew_current().await.unwrap();
    let mut budget = call();
    let received = Instant::now();
    let dcp::Incoming::Text(mut frame, Some((id, digest, wire, failed))) =
        with_lease(&store, dcp::Incoming::decode(frame, &mut budget))
            .await
            .unwrap()
    else {
        panic!("missing receipt")
    };
    let proof = ReceiptProof {
        id: &id,
        device: &link.device,
        digest: &digest,
        wire_hash: &wire,
        failed,
    };
    let masks = store
        .read(&ctx)
        .await
        .unwrap()
        .device_call_masks(&vault_key(), &proof, None)
        .await
        .unwrap();
    let result = with_lease(
        &store,
        tokio::task::spawn_blocking(move || masks.prepare(&frame["result"].take())),
    )
    .await
    .unwrap()
    .unwrap();
    let receipt = DeviceReceipt {
        link: &link,
        proof: &proof,
        result: &result,
        runtime: &fixture,
    };
    let writing = Instant::now();
    let status = store.register_result(&ctx, &f, &receipt).await;
    let elapsed = writing.elapsed();
    let total = received.elapsed();
    let kind = if binary {
        "incompressible"
    } else {
        "structured"
    };
    eprintln!(
        "D04 {kind} 35 MiB receive through commit {total:?}, registration including commit {elapsed:?}"
    );
    assert_eq!(status.unwrap(), ReceiptStatus::Settled);
    budget.check().unwrap();
    let (single,len,disk):(bool,i32,i32)=sqlx::query_as(
        "SELECT d.result_in_tool AND d.result_json='null' AND d.result_hash=t.result_hash
         AND d.wire_hash=$1 AND t.result_hash=$1, octet_length(t.result_json),pg_column_size(t.result_json)
         FROM app.device_calls d JOIN app.tool_calls t USING(wid,id) WHERE d.id='large-tool'")
        .bind(&wire).fetch_one(&db.admin).await.unwrap();
    assert!(single);
    assert_eq!(len as usize, size);
    eprintln!("D04 {kind} payload {len} bytes, stored {disk} bytes");
    if binary {
        assert!(disk as usize > SIZE / 10 * 9);
    }
}

#[tokio::test]
async fn missing_tool_attempt_is_retryable_only_while_the_workspace_lease_is_live() {
    use core_store::domains::runtime::bridge::DeviceRecovery;
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (fixture, link) = pending_call(&db, &store, &ctx, &f, &"b".repeat(64), "missing").await;
        let (parts, _) = axum::http::Request::new(()).into_parts();
        let device =
            http::RequestAuth::authorize(&fixture, RouteId("/dcp/v1/connect"), &parts, &call())
                .await
                .unwrap();
        let digest = hash("{}");
        let proof = ReceiptProof {
            id: "missing",
            device: &link.device,
            digest: &digest,
            wire_hash: &digest,
            failed: false,
        };
        let masked = MaskedResult {
            json: "{}",
            digest: &digest,
        };
        let mut tx = store.write(&device, &f).await.unwrap();
        assert_eq!(
            DeviceRecovery.settle(&mut tx, &proof, masked).await,
            Err(CoreError::Busy)
        );
        drop(tx);
        let mut tx = store.write(&device, &f).await.unwrap();
        sqlx::query(
            "UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second'
             WHERE wid=$1",
        )
        .bind(db.wid)
        .execute(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            DeviceRecovery.settle(&mut tx, &proof, masked).await,
            Err(CoreError::StaleFence)
        );
    })
    .await
}

#[tokio::test]
async fn unsettled_tool_does_not_disconnect_or_ack_before_a_late_receipt_commits() {
    use core_store::domains::runtime::bridge::DeviceRecovery;
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let machine = "d".repeat(64);
        // Prepare two interrupted dispatches. The first tool still says
        // executing but has lost its run lease. The other is already terminal.
        for id in ["late", "terminal"] {
            let (fixture, link) = pending_call(&db, &store, &ctx, &f, &machine, id).await;
            let mut tx = store.write(&ctx, &f).await.unwrap();
            tx.mark_interrupted(Some(&link.device), Some(id), true, &fixture)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.tool_calls SET status='cancelled',version=version+1 WHERE id='terminal';
             UPDATE app.tasks SET status='cancelled',ended_at=2 WHERE id='task';
             UPDATE app.task_runs SET status='interrupted',ended_at=2 WHERE id='run'",
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let pair = tx
            .pair_device(&owner(), "test", None, "linux", Some(&machine), &[])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let app = device_app_with_runtime(
            &store,
            &ctx,
            &pair.device_id,
            owner(),
            Some(Arc::new(DeviceRecovery)),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let server = tokio::spawn(http::serve(
            listener,
            http::router(&[ROUTES], app),
            stop.clone(),
        ));
        let mut node = connect_device(addr, &pair.token).await;
        for _ in 0..2 {
            assert_eq!(json_frame(&mut node).await["type"], "cancel");
        }
        assert_eq!(json_frame(&mut node).await["type"], "reconcile");
        let result = |id: &str| {
            Wire::text(
                json!({
                    "type":"result", "callId":id, "argumentHash":hash("{}"),
                    "resultHash":hash("{}"), "result":{}
                })
                .to_string(),
            )
        };
        node.send(result("late")).await.unwrap();
        node.send(result("terminal")).await.unwrap();
        let ack = json_frame(&mut node).await;
        assert_eq!(ack["type"], "ack");
        assert_eq!(ack["callId"], "terminal");
        let untouched: bool = sqlx::query_scalar(
            "SELECT c.status='cancelled' AND c.result_hash IS NULL AND d.received_at IS NOT NULL
               AND (SELECT received_at IS NULL FROM app.device_calls WHERE id='late')
             FROM app.tool_calls c JOIN app.device_calls d USING(wid,id) WHERE c.id='terminal'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(untouched);
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.tool_calls SET status='unknown',version=version+1 WHERE id='late'",
        )
        .await;
        for _ in 0..2 {
            node.send(result("late")).await.unwrap();
            let ack = json_frame(&mut node).await;
            assert_eq!(ack["type"], "ack");
            assert_eq!(ack["callId"], "late");
        }
        let settled: bool = sqlx::query_scalar(
            "SELECT t.status='cancelled' AND c.status='succeeded' AND c.result_hash=d.result_hash
               AND (SELECT count(*) FROM app.call_reconciliations WHERE tool_call_id='late')=1
             FROM app.tool_calls c JOIN app.device_calls d USING(wid,id)
             JOIN app.tasks t ON (t.wid,t.id)=(c.wid,c.task_id) WHERE c.id='late'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(settled);
        drop(node);
        stop.cancel();
        server.await.unwrap().unwrap();
    })
    .await
}

#[tokio::test]
async fn stopped_task_receipt_settles_once_without_reopening_the_task() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (fixture, link) = pending_call(&db, &store, &ctx, &f, &"b".repeat(64), "stopped").await;
        let app = device_app(&store, &ctx, &link.device);
        Gateway::cancel_task(&app, &ctx, &f, "task").await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.tasks SET status='cancelled',ended_at=2 WHERE id='task';
            UPDATE app.task_runs SET status='interrupted',ended_at=2 WHERE id='run';
            UPDATE app.tool_calls SET status='unknown' WHERE id='stopped';",
        )
        .await;
        let proof = ReceiptProof {
            id: "stopped",
            device: &link.device,
            digest: &hash("{}"),
            wire_hash: &hash(r#"{"2":1,"z":0}"#),
            failed: true,
        };
        for _ in 0..2 {
            dcp::register_device_result(
                &app,
                &ctx,
                &f,
                &link,
                (&proof, json!({"z":-0.0,"2":1.0})),
                &fixture,
                &call(),
            )
            .await
            .unwrap();
        }
        assert_eq!(fixture.count.load(Ordering::SeqCst), 1);
        let settled: bool = sqlx::query_scalar(
            "SELECT d.status='failed' AND d.result_in_tool AND d.result_json='null'
          AND t.status='failed' AND t.version=2 AND t.result_hash=d.result_hash
          AND a.status='cancelled' AND a.ended_at=2 AND r.decision='matched_receipt'
          FROM app.device_calls d JOIN app.tool_calls t USING(wid,id)
          JOIN app.tasks a ON a.wid=t.wid AND a.id=t.task_id
          JOIN app.device_receipt_reviews r ON r.wid=d.wid AND r.call_id=d.id WHERE d.id='stopped'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(settled);
        let body: String = sqlx::query_scalar(
            "SELECT result_json FROM app.tool_calls WHERE wid=$1 AND id='stopped'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(body, r#"{"2":1,"z":0}"#);
    }
    isolated(run).await;
}

#[tokio::test]
async fn device_ledger_rejects_sql_null_and_result_bodies() {
    async fn run(db: Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        pending_call(&db, &store, &ctx, &f, &"a".repeat(64), "pending").await;
        db.seed(&store, &ctx, &f, r#"DO $$
            BEGIN
                IF NOT EXISTS (SELECT FROM app.device_calls WHERE id='pending' AND result_json='null') THEN
                    RAISE EXCEPTION 'missing JSON null default';
                END IF;
                BEGIN
                    UPDATE app.device_calls SET result_json='{}' WHERE id='pending';
                    RAISE EXCEPTION 'accepted a result body';
                EXCEPTION WHEN check_violation THEN NULL;
                END;
                BEGIN
                    UPDATE app.device_calls SET result_json=NULL WHERE id='pending';
                    RAISE EXCEPTION 'accepted SQL null';
                EXCEPTION WHEN not_null_violation THEN NULL;
                END;
            END $$"#).await;
    }
    isolated(run).await;
}

#[derive(Clone, Copy)]
enum Privacy {
    Forgetting,
    Scrubbed,
    DeletedBot,
    DeletedTool,
}

#[tokio::test]
async fn forgetting_before_settlement_rejects_the_body_before_background_cleanup() {
    isolated(|db| privacy(db, Privacy::Forgetting)).await;
}

#[tokio::test]
async fn replay_cannot_restore_a_scrubbed_tool_body() {
    isolated(|db| privacy(db, Privacy::Scrubbed)).await;
}

#[tokio::test]
async fn replay_cannot_restore_a_deleted_bots_result() {
    isolated(|db| privacy(db, Privacy::DeletedBot)).await;
}

#[tokio::test]
async fn replay_cannot_restore_a_deleted_tool_result() {
    isolated(|db| privacy(db, Privacy::DeletedTool)).await;
}

async fn privacy(db: Database, state: Privacy) {
    use core_domain::domains::bots::{Cleaner, CleanupOwner, Phase};
    use core_store::domains::bots::{Cleaners, fixture::FixtureCleaner};
    let store = db.store().await;
    let (ctx, _) = workspace(db.wid, 1);
    let f = ctx.claim(&store, &call()).await.unwrap();
    db.seed(&store, &ctx, &f, SEED).await;
    let (fixture, link) = pending_call(&db, &store, &ctx, &f, &"d".repeat(64), "private").await;
    let marker = "fixture-private-receipt";
    let raw = json!({"text":marker});
    let wire = hash(&raw.to_string());
    let proof = ReceiptProof {
        id: "private",
        device: &link.device,
        digest: &hash("{}"),
        wire_hash: &wire,
        failed: false,
    };
    let result = prepared(&store, &ctx, raw).await;
    let receipt = DeviceReceipt {
        link: &link,
        proof: &proof,
        result: &result,
        runtime: &fixture,
    };

    if matches!(state, Privacy::Forgetting) {
        // The foreground privacy barrier wins before registration. The
        // asynchronous cleaner has not changed retention_stage yet.
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.memory_forgotten_tasks(wid,task_id)
            VALUES(app.current_wid(),'task')",
        )
        .await;
        assert!(matches!(
            store.register_result(&ctx, &f, &receipt).await,
            Err(CoreError::Conflict)
        ));
        let pending: bool = sqlx::query_scalar(
            "SELECT d.received_at IS NULL AND d.result_json='null'
            AND t.retention_stage=0 AND t.result_json IS NULL AND t.result_hash IS NULL
            FROM app.device_calls d JOIN app.tool_calls t USING(wid,id) WHERE d.id='private'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(pending);
    } else {
        assert_eq!(
            store.register_result(&ctx, &f, &receipt).await.unwrap(),
            ReceiptStatus::Settled
        );
        let only_in_tool:bool = sqlx::query_scalar("SELECT d.result_json='null' AND d.result_in_tool
            AND strpos(t.result_json,$1)>0 FROM app.device_calls d JOIN app.tool_calls t USING(wid,id)
            WHERE d.id='private'").bind(marker).fetch_one(&db.admin).await.unwrap();
        assert!(only_in_tool);
        match state {
            Privacy::Scrubbed => db.seed(&store,&ctx,&f,
                "UPDATE app.tool_calls SET retention_stage=2,result_json='null' WHERE id='private'").await,
            Privacy::DeletedTool => db.seed(&store,&ctx,&f,
                // The cross-domain FK requires pruning the device proof first.
                "DELETE FROM app.device_calls WHERE id='private';
                 DELETE FROM app.tool_calls WHERE id='private'").await,
            Privacy::DeletedBot => {
                // D06 authorizes changes to a deleted bot only while dispatching
                // its own cleanup operation. Enter at the D08 task step.
                let mut owners=std::collections::BTreeSet::new();
                let mut phase=Phase::References;
                loop {
                    owners.extend(phase.owners().iter().copied());
                    if phase==Phase::Finish {
                        break;
                    }
                    phase=Phase::parse(phase.next()).unwrap();
                }
                let cleaners=Cleaners::new(owners.into_iter().map(|owner| {
                    let handler:Arc<dyn Cleaner<PgWrite>>=Arc::new(FixtureCleaner(owner));
                    (owner,handler)
                })).unwrap();
                let step=Phase::Tasks.owners().iter().position(|owner| *owner==CleanupOwner::D08).unwrap();
                db.seed(&store,&ctx,&f,&format!("INSERT INTO app.bot_lifecycle_operations(wid,id,preview_id,bot_id,created_at,phase,cleanup_step)
                    VALUES(app.current_wid(),'op','preview','b',1,'tasks',{step});
                    UPDATE app.bots SET status='deleted' WHERE id='b'")).await;
                let mut tx = store.write(&ctx,&f).await.unwrap();
                let work=tx.next_cleanup().await.unwrap().unwrap();
                tx.clean_bot(&cleaners,&work).await.unwrap();
                tx.commit().await.unwrap();
            }
            Privacy::Forgetting => unreachable!(),
        }
        let replay = store.register_result(&ctx, &f, &receipt).await;
        if matches!(state, Privacy::DeletedTool) {
            assert_eq!(replay, Err(CoreError::Forbidden));
        } else {
            assert_eq!(replay, Ok(ReceiptStatus::Settled));
        }
        assert_eq!(fixture.count.load(Ordering::SeqCst), 1);
    }
    let absent: bool = sqlx::query_scalar(
        "SELECT (EXISTS (SELECT FROM app.device_calls WHERE id='private' AND result_json='null') = $2)
         AND (EXISTS (SELECT FROM app.tool_calls WHERE id='private') = $2)
         AND NOT EXISTS (SELECT FROM app.device_calls d WHERE strpos(to_jsonb(d)::text,$1)>0)
         AND NOT EXISTS (SELECT FROM app.tool_calls t WHERE strpos(to_jsonb(t)::text,$1)>0)",
    )
    .bind(marker)
    .bind(!matches!(state, Privacy::DeletedTool))
    .fetch_one(&db.admin)
    .await
    .unwrap();
    assert!(absent);
}

pub(super) async fn inject(tx: &mut PgWrite, op: &mut Operation) -> Result<()> {
    let items = tx.vault_list("").await?;
    let id = items["items"][0]["id"]
        .as_str()
        .ok_or(CoreError::NotFound)?;
    let audit = Audit {
        sink: Some("exec"),
        ..Audit::app("bot:b", Some(&op.id))
    };
    let material = tx
        .vault_resolve(&vault_key(), id, 1, &["field".into()], &audit)
        .await?;
    op.tool = "device.exec".into();
    op.args = injected_args(id);
    op.envelope = op.args.to_string();
    op.digest = hash(&op.envelope);
    op.secret = Some(json!({"env":{"TOKEN":material.field("field").unwrap()}}));
    Ok(())
}

#[tokio::test]
async fn a_literal_reference_in_uninjected_arguments_does_not_suppress_the_result() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &f, SEED).await;
        let (fixture, link) = pending_call(&db, &store, &ctx, &f, &"b".repeat(64), "literal").await;
        let raw = json!({"text":"ordinary result"});
        let proof = ReceiptProof {
            id: "literal",
            device: &link.device,
            digest: &hash(LITERAL),
            wire_hash: &hash(&raw.to_string()),
            failed: false,
        };
        let app = device_app(&store, &ctx, &link.device);
        dcp::register_device_result(
            &app,
            &ctx,
            &f,
            &link,
            (&proof, raw.clone()),
            &fixture,
            &call(),
        )
        .await
        .unwrap();
        let ok: bool = sqlx::query_scalar(
            "SELECT p.mask_refs='false'::jsonb AND t.result_json=$1
           FROM app.device_dispatch p JOIN app.tool_calls t USING(wid,id) WHERE p.id='literal'",
        )
        .bind(raw.to_string())
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(ok);
    })
    .await;
}

#[tokio::test]
async fn deleting_during_execution_keeps_injected_masks_until_settlement() {
    isolated(|db| injected_result(db, false, false, false)).await;
}

#[tokio::test]
async fn editing_during_execution_masks_both_the_new_and_injected_value() {
    isolated(|db| injected_result(db, true, false, false)).await;
}

#[tokio::test]
async fn restarting_after_edit_discards_the_unrecoverable_result() {
    isolated(|db| injected_result(db, true, true, false)).await;
    isolated(|db| injected_result(db, true, true, true)).await;
}

#[tokio::test]
async fn restarting_after_delete_recovers_even_legacy_soft_deleted_fields() {
    isolated(|db| injected_result(db, false, true, false)).await;
    isolated(|db| injected_result(db, false, true, true)).await;
}

#[path = "injection_tests.rs"]
mod injection_tests;

const ORIGINAL: &str = "fixture-dispatch-canary";

struct Dispatch {
    app: AppState,
    c: Arc<Connection>,
    digest: String,
    request: Call,
    waiting: futures_util::future::BoxFuture<'static, Result<Value>>,
    _frames: mpsc::Receiver<Outbound>,
}

fn injected_args(item: &str) -> Value {
    json!({"secretEnv":{"TOKEN":format!("{item}.field")}})
}

fn injected_parent(device: &str, id: &str, item: &str) -> String {
    let tool = if id == "injected-read" {
        "device.info"
    } else {
        "device.exec"
    };
    tool_parent_with_args(device, id, tool, &injected_args(item).to_string())
}

async fn dispatch(
    db: &Database,
    item: &str,
    store: &PgStore,
    ctx: &WorkspaceContext,
    f: &WriteFence,
    id: &'static str,
) -> Dispatch {
    let mut tx = store.write(ctx, f).await.unwrap();
    let link = attach(&mut tx, &"e".repeat(64)).await;
    let mut h = hello();
    h["identity"]["supported"] = json!(["device.info", "device.exec", "secret-material"]);
    tx.device_hello(&link, &Hello::parse(&h, false, false).unwrap())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    db.seed(store, ctx, f, CALL_PARENTS).await;
    db.seed(store, ctx, f, &injected_parent(&link.device, id, item))
        .await;
    let (c, mut frames) = connection(link);
    let app = device_app(store, ctx, &c.link.device);
    let g = app.service::<Gateway>().unwrap();
    g.links
        .lock()
        .unwrap()
        .insert(c.link.device.clone(), c.clone());
    let request = Call {
        deadline: Instant::now() + Duration::from_secs(180),
        cancel: Default::default(),
    };
    let mut waiting = {
        let (app, ctx, f, device, op) = (
            app.clone(),
            ctx.clone(),
            f.clone(),
            c.link.device.clone(),
            request.clone(),
        );
        Box::pin(async move { Gateway::execute(&app, &ctx, &f, id, &device, &op).await })
    };
    let frame = tokio::select! {
        outbound=frames.recv()=>outbound.unwrap(),
        _=&mut waiting=>panic!("call was not dispatched"),
    };
    let command: Value = serde_json::from_str(frame.frame.to_text().unwrap()).unwrap();
    assert!(command["secretMaterial"]["env"]["TOKEN"] == ORIGINAL);
    assert_eq!(g.injections.lock().unwrap().len(), 1);
    let digest = command["argumentHash"].as_str().unwrap().to_owned();
    Dispatch {
        app,
        c,
        digest,
        request,
        waiting,
        _frames: frames,
    }
}

async fn injected_result(db: Database, edit: bool, restart: bool, legacy: bool) {
    use core_store::domains::vault::Edit;
    let (ctx, _) = workspace(db.wid, 1);
    let mut store = db.store().await;
    let mut f = ctx.claim(&store, &call()).await.unwrap();
    db.seed(&store, &ctx, &f, SEED).await;
    let original = ORIGINAL;
    let newer = "fixture-replaced-canary";
    let item = add_mask(&store, &ctx, &f, original).await;
    let machine = "e".repeat(64);
    let Dispatch {
        mut app,
        mut c,
        digest,
        waiting,
        _frames,
        ..
    } = dispatch(&db, &item, &store, &ctx, &f, "injected").await;
    if legacy {
        db.seed(
            &store,
            &ctx,
            &f,
            "UPDATE app.device_dispatch SET mask_refs=NULL",
        )
        .await;
    }
    let mut tx = store.write(&ctx, &f).await.unwrap();
    tx.vault_edit(
        &vault_key(),
        &item,
        if edit { Edit::Patch } else { Edit::Delete },
        &json!({"expectedVersion":1,"values":{"field":newer}}),
        &Audit::app("test", None),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    if restart {
        drop(waiting);
        drop(app);
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE boot IS NOT NULL")
            .execute(&db.admin).await.unwrap();
        store = db.fresh_store().await;
        f = ctx.claim(&store, &call()).await.unwrap();
        app = device_app(&store, &ctx, &c.link.device);
        let g = app.service::<Gateway>().unwrap();
        assert!(g.injections.lock().unwrap().is_empty());
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.sweep_devices(true, g.ports.runtime.as_ref())
            .await
            .unwrap();
        c = connection(attach(&mut tx, &machine).await).0;
        tx.commit().await.unwrap();
    }
    let body =
        json!({"text": if edit {format!("{original} {newer}")} else {original.into()}, "masked":3});
    let proof = ReceiptProof {
        id: "injected",
        device: &c.link.device,
        digest: &digest,
        wire_hash: &hash(&body.to_string()),
        failed: false,
    };
    let g = app.service::<Gateway>().unwrap();
    for _ in 0..2 {
        dcp::register_device_result(
            &app,
            &ctx,
            &f,
            &c.link,
            (&proof, body.clone()),
            g.ports.runtime.as_ref(),
            &call(),
        )
        .await
        .unwrap();
        assert!(g.injections.lock().unwrap().is_empty());
    }
    let saved: String =
        sqlx::query_scalar("SELECT result_json FROM app.tool_calls WHERE wid=$1 AND id='injected'")
            .bind(db.wid)
            .fetch_one(&db.admin)
            .await
            .unwrap();
    let expected = if edit && restart {
        json!("结果含已失效的密钥，未保存")
    } else if edit {
        json!({"text":"[已隐藏] [已隐藏]","masked":5})
    } else {
        json!({"text":"[已隐藏]","masked":4})
    };
    // Never include plaintext or a raw result in failure output.
    assert!(serde_json::from_str::<Value>(&saved).is_ok_and(|v| v == expected));
    for table in [
        "device_dispatch",
        "device_calls",
        "tool_calls",
        "sync_event",
        "outbox",
        "vault_events",
        "device_receipt_reviews",
    ] {
        let leaked: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS(SELECT FROM app.{table} x
            WHERE strpos(to_jsonb(x)::text,$1)>0 OR strpos(to_jsonb(x)::text,$2)>0)"
        ))
        .bind(original)
        .bind(newer)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(!leaked, "unexpected plaintext in {table}");
    }
}

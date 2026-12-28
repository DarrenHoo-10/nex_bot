//! Use the real import, activation fence, recovery sweeps and due queues. Any
//! request to start work during recovery or reconnect is a bug. Only the
//! explicit matching-receipt fixture may settle a historical call.
use super::{CopyDb, Mapping, cross_domain::seed_import_parents, isolated, plan, run};
use crate::mapping::{devices, groups};
use core_domain::{
    access::{Grant, GrantVerifier, Principal, SignedEnvelope, Verification, WorkspaceContext},
    domains::{devices as device, groups as group, sync_push::Pending, vault::VaultKey},
    ports::{Authorize, Call},
};
use core_store::{
    Store, WriteTx,
    domains::groups::Services,
    events::EffectState,
    postgres::{
        PgWrite,
        fixture::{Database, call},
    },
};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use uuid::Uuid;

const HEAD: &str =
    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())";

struct Job(Uuid, &'static str);

impl GrantVerifier for Job {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> core_domain::Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::Job(self.1.into()),
            Default::default(),
            1,
            None,
        ))
    }
}

async fn job_workspace(wid: Uuid, name: &'static str) -> WorkspaceContext {
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: None,
        session_version: None,
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .unwrap();
    Job(wid, name)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "POST",
            RouteId("/fixture"),
            &call(),
        )
        .await
        .unwrap()
}

async fn import(
    db: &Database,
    copy: &CopyDb,
    tables: &[Mapping],
    name: &str,
    expected: (u64, i64, i64),
) {
    db.phase("IMPORTING").await;
    let mut plan = plan(db.wid);
    seed_import_parents(db, &plan, &copy.0, tables).await;
    for seal in [false, true] {
        plan.seal = seal;
        let report = run(db, copy, tables, &plan)
            .await
            .expect("import and verify");
        let range = &report.carried_unknown[name];
        eprintln!(
            "verified {name} seal={seal} {range:?}, inserted={}",
            report.inserted
        );
        assert_eq!(
            (
                range.count,
                range.earliest_at.unwrap(),
                range.latest_at.unwrap()
            ),
            expected
        );
        assert_eq!(range.untimed, 0);
        if seal {
            assert_eq!(report.inserted, 0);
        }
    }
    db.phase("RUST_ACTIVE").await;
}

async fn empty_outbox(db: &Database) {
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM app.outbox WHERE wid=$1")
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
    assert_eq!(n, 0);
    eprintln!("outbox rows: {n}");
}

fn device_copy() -> CopyDb {
    let copy = CopyDb::new(include_str!("../../../../../fixtures/D04/legacy.sql"));
    rusqlite::Connection::open(&copy.0)
        .unwrap()
        .execute_batch(
            "DELETE FROM device_resource_leases;
         UPDATE device_local_grants SET scope_json='{\"exec\":true}';
         UPDATE device_credentials SET access_expires_at=4102444800000,
             refresh_idle_expires_at=4102444800000,family_expires_at=4102444800001;",
        )
        .unwrap();
    copy
}

fn link() -> device::Link {
    device::Link {
        device: "dev".into(),
        credential: "cred".into(),
        generation: 1,
        socket: Uuid::new_v4(),
        phone: false,
        session: None,
    }
}

fn operation(id: &str, digest: String) -> device::Operation {
    device::Operation {
        id: id.into(),
        device: "dev".into(),
        task: "t".into(),
        bot: "bot".into(),
        conversation: "conv".into(),
        tool: "device.exec".into(),
        envelope: "{}".into(),
        digest,
        policy: 1,
        args: serde_json::json!({}),
        phone_allowed: false,
        running: true,
        secret: None,
    }
}

#[tokio::test]
async fn legacy_unknown_device_is_neither_replayed_nor_a_lock_on_new_work() {
    async fn scenario(db: Database) {
        let copy = device_copy();
        import(&db, &copy, devices::TABLES, "device_calls", (1, 10, 10)).await;
        let ctx = job_workspace(db.wid, "devices.recover").await;
        let store = db.fresh_store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        empty_outbox(&db).await;
        for recover in [true, false] {
            // A time-bounded sweep may yield before finishing its page.
            // Resume in a fresh transaction, as the device worker does.
            let mut pages = 0;
            let mut tx = loop {
                let mut tx = store.write(&ctx, &fence).await.unwrap();
                if !tx
                    .sweep_devices(recover, &DeviceRuntime::Idle)
                    .await
                    .unwrap()
                {
                    break tx;
                }
                tx.commit().await.unwrap();
                empty_outbox(&db).await;
                pages += 1;
                assert!(pages < 16, "device sweep failed to drain a single call");
            };
            assert!(tx.claim_due("device.call", 1).await.unwrap().is_empty());
            assert_eq!(
                tx.device_effect("dev", "op").await.unwrap(),
                Some(EffectState::Unknown)
            );
            assert_eq!(
                tx.device_effect("other", "op").await.unwrap(),
                Some(EffectState::Unknown)
            );
            assert!(tx.device_intent("device.call", "op", "dev").await.is_err());
            assert!(
                tx.device_intent("device.call", "op", "other")
                    .await
                    .is_err()
            );
            tx.commit().await.unwrap();
            empty_outbox(&db).await;
        }
        let old: (String,bool,i64) = sqlx::query_as("SELECT status,legacy_unknown,delivery_count FROM app.device_calls WHERE wid=$1 AND id='op'")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert_eq!(old, ("unknown".into(), true, 1));

        // Exercise the actual same-device admission check with a different id.
        db.seed(&store,&ctx,&fence,"INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,
            bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,
            target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
            SELECT app.current_wid(),k,'t','run','w','u','conv','bot','rs','entry',k,'device.exec','1',
            'device','dev','{}','{}',repeat('b',64),'ready',3 FROM (VALUES ('new'),('next')) x(k)").await;
        let link = link();
        let op = operation("new", "b".repeat(64));
        assert!(!op.read_only());
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.attach_device(&link).await.unwrap();
        assert!(
            tx.device_reconcile(&link, &DeviceRuntime::Idle)
                .await
                .unwrap()
                .is_empty()
        );
        tx.commit().await.unwrap();
        empty_outbox(&db).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let key = tx.device_intent("device.call", "new", "dev").await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let attempt = tx.device_claim(&key).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.begin_device_call(&link, &attempt, &op)
            .await
            .expect("new work admitted");
        // Simulate a new Rust call interrupted before its receipt. Its write
        // protection must still apply even on a device with imported history.
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            tx.mark_interrupted(None, Some("new"), true, &DeviceRuntime::Interrupted)
                .await
                .unwrap(),
            ["new"]
        );
        let key = tx
            .device_intent("device.call", "next", "dev")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let attempt = tx.device_claim(&key).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let next = operation("next", "b".repeat(64));
        assert!(matches!(
            tx.begin_device_call(&link, &attempt, &next).await,
            Err(core_domain::CoreError::Legacy { .. })
        ));
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn late_legacy_receipt_must_match_and_settles_only_once() {
    async fn scenario(db: Database) {
        let copy = device_copy();
        import(&db, &copy, devices::TABLES, "device_calls", (1, 10, 10)).await;
        let ctx = job_workspace(db.wid, "devices.recover").await;
        let store = db.fresh_store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let link = link();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.attach_device(&link).await.unwrap();
        assert!(
            tx.device_reconcile(&link, &DeviceRuntime::Idle)
                .await
                .unwrap()
                .is_empty()
        );
        tx.commit().await.unwrap();
        empty_outbox(&db).await;
        let runtime = DeviceRuntime::Receipt(AtomicUsize::new(0));
        let result = serde_json::json!({"ok":true});
        let vault_key = VaultKey::from_root(&[71; 32], None).unwrap();
        let prepared = store
            .read(&ctx)
            .await
            .unwrap()
            .device_masks(&vault_key)
            .await
            .unwrap()
            .prepare(&result)
            .unwrap();
        let wire = core_domain::legacy_digest::hash(&result.to_string());
        let digest = "a".repeat(64);
        let proof = device::ReceiptProof {
            id: "op",
            device: "dev",
            digest: &digest,
            wire_hash: &wire,
            failed: false,
        };
        let bad = device::ReceiptProof {
            digest: "other",
            ..proof
        };
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(matches!(
            tx.accept_device_result(&link, &bad, &prepared, &runtime)
                .await,
            Err(core_domain::CoreError::Forbidden)
        ));
        tx.commit().await.unwrap();
        for expected in [
            device::ReceiptStatus::Settled,
            device::ReceiptStatus::Duplicate,
        ] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert_eq!(
                tx.accept_device_result(&link, &proof, &prepared, &runtime)
                    .await
                    .unwrap(),
                expected
            );
            assert!(tx.device_intent("device.call", "op", "dev").await.is_err());
            tx.commit().await.unwrap();
        }
        let changed = device::ReceiptProof {
            wire_hash: "conflicting",
            ..proof
        };
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(matches!(
            tx.accept_device_result(&link, &changed, &prepared, &runtime)
                .await,
            Err(core_domain::CoreError::Conflict)
        ));
        tx.commit().await.unwrap();
        let DeviceRuntime::Receipt(count) = runtime else {
            unreachable!()
        };
        assert_eq!(count.load(Ordering::Relaxed), 1);
        let old: (String, bool, i64, String) = sqlx::query_as("SELECT status,legacy_unknown,delivery_count,wire_hash FROM app.device_calls WHERE wid=$1 AND id='op'")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        assert_eq!(old, ("succeeded".into(), true, 1, wire));
        let single:bool=sqlx::query_scalar("SELECT d.result_in_tool AND d.result_json='null'
              AND d.result_hash=t.result_hash AND t.result_json=$2
              FROM app.device_calls d JOIN app.tool_calls t USING(wid,id) WHERE d.wid=$1 AND d.id='op'")
             .bind(db.wid).bind(result.to_string()).fetch_one(&db.admin).await.unwrap();
        assert!(single);
        empty_outbox(&db).await;
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn legacy_finished_and_cancelled_device_calls_never_replay_or_wake() {
    async fn scenario(db: Database) {
        let copy = device_copy();
        let digest = "1".repeat(64);
        rusqlite::Connection::open(&copy.0)
            .unwrap()
            .execute_batch(&format!(
                "INSERT INTO device_calls VALUES
                    ('done','w','u','bot','device','dev','g','shared',1,1,'succeeded',1,1,NULL,NULL,111,'{digest}','null',20,11,1,0,'{digest}'),
                    ('fail','w','u','bot','device','dev','g','shared',1,1,'failed',1,1,NULL,NULL,111,'{digest}','null',21,12,1,0,'{digest}'),
                    ('stop','w','u','bot','device','dev','g','shared',1,1,'cancelled',1,1,NULL,NULL,111,NULL,'null',NULL,13,1,0,NULL);"
            ))
            .unwrap();
        db.phase("IMPORTING").await;
        let mut plan = plan(db.wid);
        seed_import_parents(&db, &plan, &copy.0, devices::TABLES).await;
        {
            let batch: Uuid =
                sqlx::query_scalar("SELECT batch_id FROM control.import_batch WHERE wid=$1")
                    .bind(db.wid)
                    .fetch_one(&db.admin)
                    .await
                    .unwrap();
            let mut tx = db.import.begin().await.unwrap();
            sqlx::query("SELECT set_config('app.wid',$1,true)")
                .bind(db.wid.to_string())
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("SELECT control.bind_batch($1)")
                .bind(batch)
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,
                    bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,
                    target_id,arguments_json,canonical_envelope,argument_hash,status,created_at)
                 SELECT app.current_wid(),k,'t','run','w','u','conv','bot','rs','entry',k,'device.exec','1',
                    'device','dev','{}','{}',repeat('a',64),'ready',2 FROM (VALUES ('done'),('fail'),('stop')) x(k)",
            )
            .execute(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        for seal in [false, true] {
            plan.seal = seal;
            let report = run(&db, &copy, devices::TABLES, &plan).await.unwrap();
            assert_eq!(report.carried_unknown["device_calls"].count, 1);
            if seal {
                assert_eq!(report.inserted, 0);
            }
        }
        db.phase("RUST_ACTIVE").await;
        let ctx = job_workspace(db.wid, "devices.recover").await;
        let store = db.fresh_store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        empty_outbox(&db).await;

        let legacy_flags: Vec<(String, String, bool)> = sqlx::query_as(
            "SELECT id,status,legacy_unknown FROM app.device_calls WHERE wid=$1 ORDER BY id",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            legacy_flags,
            [
                ("done".into(), "succeeded".into(), false),
                ("fail".into(), "failed".into(), false),
                ("op".into(), "unknown".into(), true),
                ("stop".into(), "cancelled".into(), false),
            ]
        );

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        for (id, expected) in [
            ("done", EffectState::Sent),
            ("fail", EffectState::Sent),
            ("stop", EffectState::Cancelled),
            ("op", EffectState::Unknown),
        ] {
            for target_dev in ["dev", "other"] {
                assert_eq!(
                    tx.device_effect(target_dev, id).await.unwrap(),
                    Some(expected),
                    "device_effect({target_dev}, {id})"
                );
                assert!(
                    matches!(
                        tx.device_intent("device.call", id, target_dev).await,
                        Err(core_domain::CoreError::Conflict)
                    ),
                    "device_intent({target_dev}, {id})"
                );
            }
        }
        tx.commit().await.unwrap();
        empty_outbox(&db).await;

        // Native outbox state still takes precedence before begin_device_call creates a device_calls row.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        tx.device_intent("device.call", "native-new", "dev")
            .await
            .unwrap();
        assert_eq!(
            tx.device_effect("dev", "native-new").await.unwrap(),
            Some(EffectState::Ready)
        );
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn cross_device_unknown_check_uses_native_unknown_partial_index() {
    async fn scenario(db: Database) {
        let copy = device_copy();
        import(&db, &copy, devices::TABLES, "device_calls", (1, 10, 10)).await;
        let ctx = job_workspace(db.wid, "devices.recover").await;
        let store = db.fresh_store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        // Seed 10,000 historical rows (8,000 succeeded + 2,000 legacy_unknown) under admin.
        use sqlx::Executor;
        let wid = db.wid;
        db.admin
            .execute(
                format!(
                    "ALTER TABLE app.device_calls DISABLE TRIGGER USER;
                     ALTER TABLE app.device_dispatch DISABLE TRIGGER USER;
                     ALTER TABLE app.tool_calls DISABLE TRIGGER USER;
                     INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,
                        bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,
                        target_id,arguments_json,canonical_envelope,argument_hash,status,created_at,legacy_seq)
                     SELECT '{wid}','hist-'||g,'t','run','w','u','conv','bot','rs','entry','p-'||g,'device.exec','1',
                        'device','dev','{{}}','{{}}',repeat('a',64),CASE WHEN g<=2000 THEN 'unknown' ELSE 'ready' END,g,1000+g
                     FROM generate_series(1,10000) g;
                     INSERT INTO app.device_calls(wid,id,workspace_id,owner_user_id,bot_id,target_kind,device_id,grant_id,
                        local_grant_id,grant_version,local_policy_version,status,legacy_unknown,delivery_count,lease_seq,
                        deadline_at,result_hash,result_json,received_at,created_at,version,result_in_tool)
                     SELECT '{wid}','hist-'||g,'w','u','bot','device','dev','g','shared',1,1,
                        CASE WHEN g<=2000 THEN 'unknown' ELSE 'succeeded' END,
                        (g<=2000),1,1,g+1000,
                        CASE WHEN g<=2000 THEN NULL ELSE repeat('b',64) END,
                        'null',
                        CASE WHEN g<=2000 THEN NULL ELSE g+10 END,
                        g,1,false
                     FROM generate_series(1,10000) g;
                     INSERT INTO app.device_dispatch(wid,id,device_id,credential_id,connection,cut_id,cut_epoch,owner_epoch,
                        task_id,conversation_id,tool,operation,argument_hash,read_only)
                     SELECT '{wid}','hist-'||g,'dev','cred',gen_random_uuid(),'{cut}',1,1,'t','conv','device.exec',NULL,repeat('a',64),false
                     FROM generate_series(1,10000) g;
                     ALTER TABLE app.tool_calls ENABLE TRIGGER USER;
                     ALTER TABLE app.device_dispatch ENABLE TRIGGER USER;
                     ALTER TABLE app.device_calls ENABLE TRIGGER USER;
                     ANALYZE app.device_calls;
                     ANALYZE app.device_dispatch;"
                , cut = db.cut)
                .as_str(),
            )
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let (_, plan) = tx.explain_device_guards("dev").await.unwrap();
        assert!(
            plan.contains("device_calls_native_unknown"),
            "expected partial index device_calls_native_unknown, got: {plan}"
        );
        assert!(
            !plan.contains("Seq Scan"),
            "unexpected Seq Scan in plan: {plan}"
        );
        drop(tx);

        // Verify the split same-device checks in begin_device_call avoid scanning
        // the 2,000 legacy_unknown rows (PK lookup + partial indexes only).
        let mut rtx = db.runtime.begin().await.unwrap();
        sqlx::query("SELECT set_config('app.wid',$1,true)")
            .bind(db.wid.to_string())
            .execute(&mut *rtx)
            .await
            .unwrap();
        let replay_plan: String = sqlx::query_scalar::<_, String>(
            "EXPLAIN (ANALYZE, COSTS OFF)
             SELECT EXISTS(SELECT FROM app.device_calls
             WHERE wid=$1 AND id=$2 AND device_id=$3
               AND status IN ('delivered','running','unknown'))",
        )
        .bind(db.wid)
        .bind("fresh-id")
        .bind("dev")
        .fetch_all(&mut *rtx)
        .await
        .unwrap()
        .join("\n");
        assert!(
            replay_plan.contains("device_calls_pkey") && !replay_plan.contains("Seq Scan"),
            "expected device_calls_pkey point lookup, got:\n{replay_plan}"
        );
        let inflight_plan: String = sqlx::query_scalar::<_, String>(
            "EXPLAIN (ANALYZE, COSTS OFF)
             SELECT EXISTS(SELECT FROM app.device_calls
             WHERE wid=$1 AND device_id=$2 AND status IN ('delivered','running'))",
        )
        .bind(db.wid)
        .bind("dev")
        .fetch_all(&mut *rtx)
        .await
        .unwrap()
        .join("\n");
        assert!(
            (inflight_plan.contains("device_calls_one_inflight")
                || inflight_plan.contains("device_call_recovery"))
                && !inflight_plan.contains("Seq Scan")
                && !inflight_plan.contains("Rows Removed by Filter"),
            "expected partial index on delivered/running with 0 filtered rows, got:\n{inflight_plan}"
        );
        let native_unknown_plan: String = sqlx::query_scalar::<_, String>(
            "EXPLAIN (ANALYZE, COSTS OFF)
             SELECT EXISTS(SELECT FROM app.device_calls
             WHERE wid=$1 AND device_id=$2 AND status='unknown' AND NOT legacy_unknown)",
        )
        .bind(db.wid)
        .bind("dev")
        .fetch_all(&mut *rtx)
        .await
        .unwrap()
        .join("\n");
        assert!(
            native_unknown_plan.contains("device_calls_native_unknown")
                && !native_unknown_plan.contains("Seq Scan")
                && !native_unknown_plan.contains("Rows Removed by Filter"),
            "expected device_calls_native_unknown with 0 filtered rows, got:\n{native_unknown_plan}"
        );
        rtx.rollback().await.unwrap();
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn historical_group_deliveries_survive_recovery_and_normal_drain() {
    async fn scenario(db: Database) {
        let copy = CopyDb::new("
            CREATE TABLE native_groups(id PRIMARY KEY,name,rules,version,archived,read_seq,updated_at,lead_bot_id,dispatch_consent);
            CREATE TABLE group_roots(id PRIMARY KEY,used,stopped,session_id,fallback_used);
            CREATE TABLE group_messages(seq INTEGER PRIMARY KEY AUTOINCREMENT,id,group_id,root_id,sender_id,author,content,mentions,
                quote_id,route,note,snapshot,rule_version,defaults_version,source_task,created_at,return_pending,deleted_at);
            CREATE TABLE group_deliveries(id PRIMARY KEY,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,
                external_unread,attempt,dispatch_id,dispatch_sent_at);
            INSERT INTO native_groups VALUES('g','name','{}',1,0,0,1,'b',NULL);
            INSERT INTO group_roots VALUES('r',2,0,'s',0);
            INSERT INTO group_messages VALUES(1,'m','g','r',NULL,'owner','hello','[]',NULL,'quiet','',NULL,NULL,NULL,NULL,10,0,NULL);
            INSERT INTO group_deliveries VALUES
                ('a','g','r','m','b','respond','unknown','',NULL,0,1,NULL,NULL),
                ('b','g','r','m','b','opinion','uncertain','',NULL,0,1,'dispatch',27),
                ('c','g','r','m','b','summary','needs_reconciliation','',NULL,0,1,NULL,NULL);");
        let tables: Vec<_> = groups::TABLES
            .iter()
            .copied()
            .filter(|m| {
                matches!(
                    m.source,
                    "native_groups" | "group_roots" | "group_messages" | "group_deliveries"
                )
            })
            .collect();
        import(&db, &copy, &tables, "group_deliveries", (3, 10, 27)).await;
        let ctx = job_workspace(db.wid, "groups.drain").await;
        let store = db.fresh_store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        let key = VaultKey::from_root(&[7; 32], None).unwrap();
        let svc = Services {
            port: &NoWork,
            key: &key,
        };
        empty_outbox(&db).await;
        for recover in [true, false] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            tx.recover_effects().await.unwrap();
            assert!(!tx.drain_groups(&svc, recover).await.unwrap());
            assert!(tx.claim_due("groups.external", 1).await.unwrap().is_empty());
            tx.commit().await.unwrap();
            let states: Vec<String> = sqlx::query_scalar(
                "SELECT status FROM app.group_deliveries WHERE wid=$1 ORDER BY id",
            )
            .bind(db.wid)
            .fetch_all(&db.admin)
            .await
            .unwrap();
            assert_eq!(states, ["unknown", "uncertain", "needs_reconciliation"]);
            empty_outbox(&db).await;
        }
    }
    isolated(scenario).await;
}

struct NoWork;

// D08 test port. The original argument hash is the same one inserted by
// seed_import_parents. No command or real device is involved in these tests.
enum DeviceRuntime {
    Idle,
    Interrupted,
    Receipt(AtomicUsize),
}
impl device::Runtime<PgWrite> for DeviceRuntime {
    fn task_label<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, String> {
        unreachable!()
    }
    fn prepare<'a>(&'a self, _: &'a mut PgWrite, id: &'a str) -> Pending<'a, device::Operation> {
        assert!(matches!(self, Self::Receipt(_)));
        assert_eq!(id, "op");
        Box::pin(async move { Ok(operation(id, "a".repeat(64))) })
    }
    fn settle<'a>(
        &'a self,
        tx: &'a mut PgWrite,
        proof: &'a device::ReceiptProof<'a>,
        masked: device::MaskedResult<'a>,
    ) -> Pending<'a, device::Settled> {
        let Self::Receipt(count) = self else {
            unreachable!()
        };
        assert_eq!(count.fetch_add(1, Ordering::Relaxed), 0);
        Box::pin(tx.fixture_store_tool_result(proof, masked))
    }
    fn reviewed<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a device::ReceiptReview,
        _: device::Resolution,
    ) -> Pending<'a, ()> {
        unreachable!()
    }
    fn unknown<'a>(&'a self, _: &'a mut PgWrite, ids: &'a [String]) -> Pending<'a, ()> {
        assert!(matches!(self, Self::Interrupted));
        assert_eq!(ids, ["new"]);
        Box::pin(async { Ok(()) })
    }
    fn retired<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a device::ReceiptProof<'a>,
    ) -> Pending<'a, bool> {
        assert!(matches!(self, Self::Receipt(_)));
        Box::pin(async { Ok(false) })
    }
}

impl group::Reader<PgWrite> for NoWork {
    fn bot<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, group::Bot> {
        unreachable!()
    }
    fn joined<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, i64> {
        unreachable!()
    }
}

impl group::Runtime<PgWrite> for NoWork {
    fn pending_answers<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
    ) -> Pending<'a, Vec<group::PendingAnswer>> {
        unreachable!()
    }
    fn membership<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: Option<i64>,
    ) -> Pending<'a, ()> {
        unreachable!()
    }
    fn ancestors<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Vec<String>> {
        unreachable!()
    }
    fn start<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: group::Delivery<'a>,
    ) -> Pending<'a, group::Admission> {
        unreachable!()
    }
    fn task<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'static str) -> Pending<'a, ()> {
        unreachable!()
    }
    fn dispatch<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'static str,
        _: Value,
    ) -> Pending<'a, bool> {
        unreachable!()
    }
    fn erase<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: bool) -> Pending<'a, Vec<String>> {
        unreachable!()
    }
    fn cleanup<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, bool> {
        unreachable!()
    }
    fn audit<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'static str,
        _: &'a str,
        _: Value,
    ) -> Pending<'a, ()> {
        unreachable!()
    }
    fn public_prose(&self, _: &str) -> String {
        unreachable!()
    }
    fn mime(&self, _: &[u8]) -> core_domain::Result<String> {
        unreachable!()
    }
    fn read_file(&self, _: &str, _: &str, _: &str) -> core_domain::Result<Value> {
        unreachable!()
    }
}

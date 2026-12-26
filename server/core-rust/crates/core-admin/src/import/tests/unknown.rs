//! Use the real import, activation fence, recovery sweeps and due queues. Any
//! request to start work or settle an old result in these fixtures is a bug.
use super::{CopyDb, Mapping, cross_domain::seed_import_parents, isolated, plan, run};
use crate::mapping::{devices, groups};
use core_domain::{
    access::test_support::job_workspace,
    domains::{devices as device, groups as group, sync_push::Pending, vault::VaultKey},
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
use serde_json::Value;
use uuid::Uuid;

const HEAD: &str =
    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())";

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
}

#[tokio::test]
async fn legacy_unknown_device_is_neither_replayed_nor_a_lock_on_new_work() {
    async fn scenario(db: Database) {
        let copy = CopyDb::new(&format!(
            "{} DELETE FROM device_resource_leases;
            UPDATE device_credentials SET access_expires_at=4102444800000,
                refresh_idle_expires_at=4102444800000,family_expires_at=4102444800001;",
            include_str!("../../../../../fixtures/D04/legacy.sql")
        ));
        import(&db, &copy, devices::TABLES, "device_calls", (1, 10, 10)).await;
        let ctx = job_workspace(db.wid, "devices.recover");
        let store = db.fresh_store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        empty_outbox(&db).await;
        for recover in [true, false] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert!(!tx.sweep_devices(recover, &NoWork).await.unwrap());
            assert!(tx.claim_due("device.call", 1).await.unwrap().is_empty());
            assert_eq!(
                tx.device_effect("dev", "op").await.unwrap(),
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
            VALUES(app.current_wid(),'new','t','run','w','u','conv','bot','rs','entry','new','device.info','1',
            'device','dev','{}','{}',repeat('b',64),'ready',3)").await;
        let link = device::Link {
            device: "dev".into(),
            credential: "cred".into(),
            generation: 1,
            socket: Uuid::new_v4(),
            phone: false,
            session: None,
        };
        let op = device::Operation {
            id: "new".into(),
            device: link.device.clone(),
            task: "t".into(),
            bot: "bot".into(),
            conversation: "conv".into(),
            tool: "device.info".into(),
            envelope: "{}".into(),
            digest: "b".repeat(64),
            policy: 1,
            args: serde_json::json!({}),
            phone_allowed: false,
            running: true,
            secret: None,
        };
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.attach_device(&link).await.unwrap();
        assert!(
            tx.device_reconcile(&link, &NoWork)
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
        tx.begin_device_call(&link, &attempt, &op, &Default::default())
            .await
            .expect("new work admitted");
        // No network send. Drop this isolated transaction.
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
        let ctx = job_workspace(db.wid, "groups.drain");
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

impl device::Runtime<PgWrite> for NoWork {
    fn task_label<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, String> {
        unreachable!()
    }
    fn prepare<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, device::Operation> {
        unreachable!()
    }
    fn masked<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: Value) -> Pending<'a, Value> {
        unreachable!()
    }
    fn settle<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a device::ReceiptProof<'a>,
        _: &'a Value,
    ) -> Pending<'a, bool> {
        unreachable!()
    }
    fn reviewed<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a device::ReceiptReview,
        _: device::Resolution,
    ) -> Pending<'a, ()> {
        unreachable!()
    }
    fn unknown<'a>(&'a self, _: &'a mut PgWrite, _: &'a [String]) -> Pending<'a, ()> {
        unreachable!()
    }
    fn retired<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a device::ReceiptProof<'a>,
    ) -> Pending<'a, bool> {
        unreachable!()
    }
}

impl group::Runtime<PgWrite> for NoWork {
    fn bot<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, group::Bot> {
        unreachable!()
    }
    fn joined<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a str) -> Pending<'a, i64> {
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

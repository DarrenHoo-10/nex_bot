//! Use the real import, activation fence, recovery sweeps and due queues. Any
//! request to start work or settle an old result in these fixtures is a bug.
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
use uuid::Uuid;

const HEAD: &str =
    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())";

struct Job(Uuid);

impl GrantVerifier for Job {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> core_domain::Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::Job("groups.drain".into()),
            Default::default(),
            1,
            None,
        ))
    }
}

async fn group_context(wid: Uuid) -> WorkspaceContext {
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
    Job(wid)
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
    expected: Option<(&str, u64, i64, i64)>,
) {
    db.phase("IMPORTING").await;
    let mut plan = plan(db.wid);
    seed_import_parents(db, &plan, &copy.0, tables).await;
    for seal in [false, true] {
        plan.seal = seal;
        let report = run(db, copy, tables, &plan)
            .await
            .expect("import and verify");
        if let Some((name, count, first, last)) = expected {
            let range = &report.carried_unknown[name];
            assert_eq!(
                (
                    range.count,
                    range.earliest_at,
                    range.latest_at,
                    range.untimed
                ),
                (count, Some(first), Some(last), 0)
            );
        } else {
            assert!(report.carried_unknown.is_empty());
        }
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
async fn device_history_survives_sweeps_but_admission_is_still_a_domain_gap() {
    async fn scenario(db: Database) {
        // Exercise the mapping independently of preflight. D04 still fences
        // new work on an unknown device call, so this is not a cutover pass.
        let copy = CopyDb::new(&format!(
            "{} DELETE FROM device_resource_leases;",
            include_str!("../../../../../fixtures/D04/legacy.sql")
        ));
        import(&db, &copy, devices::TABLES, None).await;
        let ctx = core_store::test_support::workspace(db.wid, 1).0;
        let store = db.fresh_store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, HEAD).await;
        empty_outbox(&db).await;
        for recover in [true, false] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert!(!tx.sweep_devices(recover, &NoWork).await.unwrap());
            assert!(tx.claim_due("device.call", 1).await.unwrap().is_empty());
            tx.commit().await.unwrap();
            empty_outbox(&db).await;
        }
        let old: (String, i64) = sqlx::query_as(
            "SELECT status,delivery_count FROM app.device_calls WHERE wid=$1 AND id='op'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(old, ("unknown".into(), 1));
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
        import(&db, &copy, &tables, Some(("group_deliveries", 3, 10, 27))).await;
        let ctx = group_context(db.wid).await;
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

use super::*;
use crate::{
    Store, WriteTx,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};
use core_wire::internal::Target;
fn event(id: &str, group: bool, text: &str) -> Incoming {
    Incoming::parse("app",&json!({"header":{"app_id":"app","tenant_key":"tenant","event_type":"im.message.receive_v1"},"event":{
 "sender":{"tenant_key":"tenant","sender_type":"user","sender_id":{"open_id":"alice"}},
 "message":{"chat_type":if group{"group"}else{"p2p"},"chat_id":if group{"group"}else{"direct"},"message_id":id,"content":json!({"text":text}).to_string()}}}),false).unwrap()
}
#[tokio::test]
async fn unbind_ack_loss_takeover_and_reconcile() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        let p = Uuid::new_v4();
        let n = Uuid::new_v4();
        for id in [p, n] {
            sqlx::query("INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id) VALUES($1,$2,$2,'public')").bind(id).bind(id.to_string()).execute(&db.admin).await.unwrap();
        }
        db.seed(&store,&ctx,&f,&format!("INSERT INTO control.identity(wid,issuer,subject,target_wid,version,verified_at) VALUES('{}','x','a','{p}',1,now()),('{}','x','b','{n}',1,now());
 INSERT INTO control.shared_feishu_apps(wid,connector_id,app_id,brand,app_secret,bot_id,user_scopes_json,connection,created_at,profile_revision)
 VALUES('{}','c','app','feishu','cipher','bot','[]','connected',1,0)",db.wid,db.wid,db.wid)).await;
        let main = RouteTarget {
            target: Target::Workspace,
            wid: p,
        };
        let old = RouteTarget {
            target: Target::Legacy,
            wid: n,
        };
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let a = tx.feishu_account(p).await.unwrap();
        let b = tx.feishu_account(n).await.unwrap();
        let code = tx.feishu_change(&a, "bind", "app", "").await.unwrap();
        let bind = event("bind", false, code["code"].as_str().unwrap());
        assert_eq!(tx.binding_candidate(&bind, p).await.unwrap(), Some(p));
        assert!(tx.feishu_receive(&bind, Some(&a), p).await.unwrap());
        assert!(!tx.feishu_receive(&bind, Some(&a), p).await.unwrap());
        assert!(tx.binding_candidate(&bind, p).await.unwrap().is_none());
        assert!(tx.feishu_change(&a, "claim", "app", "group").await.is_err());
        tx.feishu_receive(&event("1", false, "hello"), Some(&a), p)
            .await
            .unwrap();
        let first = tx.next_feishu(main, 100).await.unwrap().unwrap();
        assert!(tx.next_feishu(old, 200).await.unwrap().is_none());
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let again = tx.next_feishu(main, 5200).await.unwrap().unwrap();
        assert_eq!(again.digest, first.digest);
        let mut r = Receipt {
            receipt_id: "original".into(),
            digest: first.digest.clone(),
            source_key: "wrong".into(),
            response: None,
        };
        assert!(tx.finish_feishu(&again, Some(&r)).await.is_err());
        r.source_key = first.source_key.clone();
        assert!(tx.finish_feishu(&again, Some(&r)).await.unwrap());
        assert!(!tx.finish_feishu(&first, Some(&r)).await.unwrap());
        assert!(
            tx.feishu_resource_parent(p, &first.scope, "1")
                .await
                .is_ok()
        );
        assert!(
            tx.feishu_resource_parent(n, &first.scope, "1")
                .await
                .is_err()
        );
        assert!(
            tx.feishu_resource_parent(p, &first.scope, "other")
                .await
                .is_err()
        );
        let s = SendPart {
            scope: first.scope.clone(),
            source_key: "reply".into(),
            part: 0,
            uuid: "u".into(),
            operation: "send".into(),
            target_id: Some("1".into()),
            msg_type: "text".into(),
            content: "{}".into(),
            inline: false,
        };
        assert!(tx.reserve_feishu(n, &s, true).await.is_err());
        let Reservation::Start(attempt) = tx.reserve_feishu(p, &s, true).await.unwrap() else {
            panic!()
        };
        let mut forged = s.clone();
        forged.uuid = "u2".into();
        assert!(matches!(
            tx.reserve_feishu(p, &forged, true).await,
            Err(CoreError::InputMismatch)
        ));
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(
            matches!(tx.reserve_feishu(p,&s,true).await.unwrap(),Reservation::Recorded(o) if o.state=="sending")
        );
        sqlx::query("UPDATE control.feishu_sends SET started_at=1 WHERE wid=$1")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .unwrap();
        tx.recover_feishu().await.unwrap();
        assert!(
            tx.confirm_feishu(attempt, &transport::unknown())
                .await
                .is_err()
        );
        assert!(
            matches!(tx.reserve_feishu(p,&s,true).await.unwrap(),Reservation::Recorded(o) if o.state=="unknown")
        );
        tx.decide_feishu(p, &s, "verified", Some("om_1"))
            .await
            .unwrap();
        assert!(
            matches!(tx.reserve_feishu(p,&s,true).await.unwrap(),Reservation::Recorded(o) if o.state=="sent")
        );
        let mut rotated = s.clone();
        rotated.source_key = "rotated".into();
        rotated.uuid = "original".into();
        let Reservation::Start(stale) = tx.reserve_feishu(p, &rotated, true).await.unwrap() else {
            panic!()
        };
        tx.confirm_feishu(stale, &transport::unknown())
            .await
            .unwrap();
        let next = tx
            .decide_feishu(p, &rotated, "verified missing", None)
            .await
            .unwrap()
            .replacement_uuid
            .unwrap();
        assert_ne!(next, rotated.uuid);
        let replay = tx
            .decide_feishu(p, &rotated, "verified missing", None)
            .await
            .unwrap();
        assert_eq!(replay.replacement_uuid.as_ref(), Some(&next));
        assert!(tx.reserve_feishu(p, &rotated, true).await.is_err());
        let history: Value = sqlx::query_scalar(
            "SELECT replacements FROM control.feishu_sends WHERE source_key='rotated'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(history[0]["uuid"], rotated.uuid);
        assert_eq!(history[0]["next"], next);
        let mut reuse = rotated.clone();
        reuse.source_key = "new-operation".into();
        assert!(tx.reserve_feishu(p, &reuse, true).await.is_err());
        let old_part = rotated.clone();
        rotated.uuid = next;
        tx.close_feishu_send(p, &old_part, "lost rotation acknowledgement")
            .await
            .unwrap();
        tx.close_feishu_send(p, &old_part, "lost rotation acknowledgement")
            .await
            .unwrap();
        assert!(
            matches!(tx.reserve_feishu(p,&rotated,true).await.unwrap(),Reservation::Recorded(o) if o.state=="cancelled")
        );
        let mut missing = s.clone();
        missing.source_key = "missing".into();
        missing.uuid = "missing-id".into();
        let proof = tx
            .decide_feishu(p, &missing, "checked missing", None)
            .await
            .unwrap();
        assert!(tx.reserve_feishu(p, &missing, true).await.is_err());
        missing.uuid = proof.replacement_uuid.unwrap();
        assert!(matches!(
            tx.reserve_feishu(p, &missing, true).await.unwrap(),
            Reservation::Start(_)
        ));
        // A lost request can be closed even before G receives the delayed send.
        let mut cancel = s.clone();
        cancel.source_key = "cancel".into();
        cancel.uuid = "cancel-id".into();
        assert_eq!(
            tx.close_feishu_send(p, &cancel, "owner")
                .await
                .unwrap()
                .state,
            "cancelled"
        );
        assert!(
            matches!(tx.reserve_feishu(p,&cancel,true).await.unwrap(),Reservation::Recorded(o) if o.state=="cancelled")
        );
        let mut late = s.clone();
        late.source_key = "late".into();
        late.uuid = "late-id".into();
        let Reservation::Start(id) = tx.reserve_feishu(p, &late, true).await.unwrap() else {
            panic!()
        };
        assert!(tx.close_feishu_send(p, &late, "too early").await.is_err());
        tx.confirm_feishu(id, &transport::unknown()).await.unwrap();
        tx.confirm_feishu(
            id,
            &Outcome {
                state: "sent".into(),
                message_id: Some("om_late".into()),
                evidence: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            tx.feishu_send_status(p, &late)
                .await
                .unwrap()
                .unwrap()
                .state,
            "sent"
        );
        let mut interrupted = s.clone();
        interrupted.source_key = "interrupted".into();
        interrupted.uuid = "interrupted-id".into();
        let Reservation::Start(id) = tx.reserve_feishu(p, &interrupted, true).await.unwrap() else {
            panic!()
        };
        tx.confirm_feishu(id, &transport::unknown()).await.unwrap();
        tx.close_feishu_send(p, &interrupted, "owner")
            .await
            .unwrap();
        tx.close_feishu_send(p, &interrupted, "owner")
            .await
            .unwrap();
        assert!(
            tx.confirm_feishu(
                id,
                &Outcome {
                    state: "sent".into(),
                    message_id: Some("om_stale".into()),
                    evidence: None
                }
            )
            .await
            .is_err()
        );
        assert!(
            matches!(tx.reserve_feishu(p,&interrupted,true).await.unwrap(),Reservation::Recorded(o) if o.state=="cancelled")
        );
        let generation = Uuid::new_v4();
        tx.handoff_feishu("app", generation, Some("1"), 1, 3, "unconfirmed")
            .await
            .unwrap();
        tx.first_feishu("app", generation, "2").await.unwrap();
        tx.first_feishu("app", generation, "3").await.unwrap();
        tx.feishu_receive(&event("2", false, "old"), Some(&a), p)
            .await
            .unwrap();
        tx.feishu_receive(&event("3", true, "group"), Some(&a), p)
            .await
            .unwrap();
        tx.feishu_change(&a, "claim", "app", "group").await.unwrap();
        let raced = event("raced", false, "before");
        let snapshot = tx.feishu_observation(&raced).await.unwrap();
        tx.feishu_change(&a, "unbind", "app", "").await.unwrap();
        let code = tx.feishu_change(&b, "bind", "app", "").await.unwrap();
        tx.feishu_receive(
            &event("4", false, code["code"].as_str().unwrap()),
            Some(&b),
            p,
        )
        .await
        .unwrap();
        assert!(
            tx.feishu_receive_checked(&raced, Some(&a), p, Some(&snapshot))
                .await
                .unwrap()
        );
        assert!(tx.feishu_change(&b, "claim", "app", "group").await.is_err());
        assert!(
            !tx.feishu_receive(&event("2", false, "old"), Some(&b), p)
                .await
                .unwrap()
        );
        assert!(tx.feishu_live(p, &s.scope).await.is_err());
        assert!(tx.next_feishu(old, 99999).await.unwrap().is_none());
        tx.feishu_receive(&event("5", false, "new"), Some(&b), p)
            .await
            .unwrap();
        let new = tx.next_feishu(old, 99999).await.unwrap().unwrap();
        assert_eq!(new.message_id, "5");
        assert!(new.scope.binding_version > first.scope.binding_version);
        let mut clock = 99999;
        for i in 1..10 {
            clock += 5000_i64 << (i - 1).min(6);
            let replay = tx.next_feishu(old, clock).await.unwrap().unwrap();
            assert_eq!(replay.digest, new.digest);
            assert!(tx.next_feishu(old, clock + 4999).await.unwrap().is_none());
        }
        assert!(tx.next_feishu(old, clock + 999999).await.unwrap().is_none());
        for delta in [1200000, 2400000] {
            clock += delta;
            assert_eq!(
                tx.next_feishu(old, clock).await.unwrap().unwrap().digest,
                new.digest
            )
        }
        assert!(
            tx.next_feishu(old, clock + 5000000)
                .await
                .unwrap()
                .is_none()
        );
        tx.recover_feishu().await.unwrap();
        assert_eq!(
            tx.next_feishu(old, clock).await.unwrap().unwrap().digest,
            new.digest
        );
        tx.purge_feishu(&a.issuer, &a.subject).await.unwrap();
        assert!(tx.clean_feishu_account().await.unwrap());
        tx.feishu_live(n, &new.scope).await.unwrap();
        tx.commit().await.unwrap();
        let log: (String, String) =
            sqlx::query_as("SELECT first_key,latest_key FROM control.feishu_handoffs")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(log, ("2".into(), "3".into()));
        assert!(
            sqlx::query("SELECT * FROM control.shared_feishu_apps")
                .fetch_all(&db.runtime)
                .await
                .is_err()
        );
    }
    isolated(scenario).await
}
#[tokio::test]
async fn concurrent_claim_and_history_plan() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        for batch in 0..20 {
            if batch % 4 == 0 {
                store.renew(&ctx, &f).await.unwrap();
            }
            db.seed(&store,&ctx,&f,&format!("INSERT INTO control.feishu_router_inbox(wid,app_id,tenant_key,chat_id,message_id,payload,state)
 SELECT '{}','a','t','c',i::text,'{{}}','routed' FROM generate_series({}, {}) i",db.wid,batch*500+1,(batch+1)*500)).await;
        }
        sqlx::query("ANALYZE control.feishu_router_inbox")
            .execute(&db.admin)
            .await
            .unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let plan:Vec<String>=sqlx::query_scalar("EXPLAIN SELECT next_at FROM control.feishu_router_inbox WHERE wid=$1 AND target_wid=$2 AND state='pending' ORDER BY next_at LIMIT 1")
 .bind(db.wid).bind(db.wid).fetch_all(tx.connection()).await.unwrap();
        assert!(plan.join(" ").contains("feishu_due"), "{plan:?}");
        let mut second = store.write(&ctx, &f).await.unwrap();
        tx.consume_nonce("test", now() + 5000).await.unwrap();
        let (result, commit) =
            tokio::join!(second.consume_nonce("test", now() + 5000), tx.commit());
        commit.unwrap();
        // D02 treats a concurrent replay as busy. The original nonce is
        // still single-use even when the replay is tried after commit.
        assert_eq!(result, Err(CoreError::Busy));
        assert_eq!(
            second.consume_nonce("test", now() + 5000).await,
            Err(CoreError::Busy)
        );
        second.commit().await.unwrap();
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM control.identity_nonce WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(count, 1);
    }
    isolated(scenario).await
}

async fn socket_fixture(tx: &mut PgWrite) -> Account {
    let w = tx.context().wid();
    sqlx::query("INSERT INTO control.shared_feishu_apps(wid,connector_id,app_id,brand,app_secret,bot_id,user_scopes_json,connection,created_at,profile_revision)
        VALUES($1,'fixture','app','feishu','fixture','bot','[]','idle',1,0)").bind(w).execute(tx.connection()).await.unwrap();
    sqlx::query("INSERT INTO control.identity(wid,issuer,subject,target_wid,version,verified_at) VALUES($1,'fixture','principal',$1,1,now())").bind(w).execute(tx.connection()).await.unwrap();
    sqlx::query(
        "INSERT INTO control.feishu_account_bindings(wid,app_id,tenant_key,open_id,issuer,subject)
        VALUES($1,'app','tenant','alice','fixture','principal')",
    )
    .bind(w)
    .execute(tx.connection())
    .await
    .unwrap();
    tx.feishu_account(w).await.unwrap()
}
async fn open_socket(tx: &mut PgWrite) -> Uuid {
    let generation = Uuid::new_v4();
    tx.claim_feishu_socket("app", generation).await.unwrap();
    tx.activate_feishu_socket("app", generation).await.unwrap();
    tx.handoff_feishu("app", generation, Some("last"), 1, now(), "unconfirmed")
        .await
        .unwrap();
    generation
}
#[tokio::test]
async fn switch_single_owner_reports_missing_versions() {
    isolated(|db|async move{
        let store=db.edge_store().await;
        let ctx=workspace(db.wid,1).0;
        let f=ctx.claim(&store,&call()).await.unwrap();
        let mut tx=store.write(&ctx,&f).await.unwrap();
        let a=socket_fixture(&mut tx).await;
        sqlx::query("INSERT INTO control.feishu_router_inbox(wid,app_id,tenant_key,chat_id,message_id,payload,state,target_issuer,target_subject,actor_open_id)
        VALUES($1,'app','tenant','direct','legacy','{}','pending','fixture','principal','alice'),($1,'app','tenant','group','legacy_group','{}','pending','fixture','principal','alice')")
           .bind(db.wid).execute(tx.connection()).await.unwrap();
        tx.recover_feishu().await.unwrap();
        tx.recover_feishu().await.unwrap();
        open_socket(&mut tx).await;
        assert!(tx.claim_feishu_socket("app",Uuid::new_v4()).await.is_err());
        assert!(!tx.feishu_receive(&event("legacy",false,"redelivery"),Some(&a),db.wid).await.unwrap());
        tx.commit().await.unwrap();
        let mut read=store.read(&ctx).await.unwrap();
        let report=read.feishu_apps(&a,true).await.unwrap();
        assert_eq!(report[0]["handoff"]["missingBindingVersion"],2);
        assert_eq!(report[0]["legacyUnprocessed"],2);
        assert_eq!(report[0]["handoff"]["pending"],0);
        assert!(read.feishu_apps(&a,false).await.unwrap()[0]["handoff"].is_null());
    }).await
}
#[tokio::test]
async fn rollback_requires_closed_generation_and_keeps_boundary() {
    isolated(|db|async move{
        let store=db.edge_store().await;
        let ctx=workspace(db.wid,1).0;
        let f=ctx.claim(&store,&call()).await.unwrap();
        let mut tx=store.write(&ctx,&f).await.unwrap();
        socket_fixture(&mut tx).await;
        let g=open_socket(&mut tx).await;
        tx.first_feishu("app",g,"boundary").await.unwrap();
        tx.feishu_disconnect("app",Uuid::new_v4()).await.unwrap();
        assert!(tx.claim_feishu_socket("app",Uuid::new_v4()).await.is_err());
        tx.feishu_disconnect("app",g).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&f).await.unwrap();
        let status:(String,String,bool)=sqlx::query_as("SELECT connection,latest_key,closed_at IS NOT NULL AND ws_generation IS NULL FROM control.shared_feishu_apps JOIN control.feishu_handoffs USING(wid,app_id)").fetch_one(tx.connection()).await.unwrap();
        assert_eq!(status,("idle".into(),"boundary".into(),true));
        assert!(tx.activate_feishu_socket("app",g).await.is_err());
    }).await
}
#[tokio::test]
async fn workspace_crash_pinned_replay_leaves_gateway_connected() {
    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let a = socket_fixture(&mut tx).await;
        open_socket(&mut tx).await;
        let target = RouteTarget {
            target: Target::Workspace,
            wid: db.wid,
        };
        tx.feishu_receive(&event("queued", false, "input"), Some(&a), db.wid)
            .await
            .unwrap();
        let first = tx.next_feishu(target, 100).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let replay = tx.next_feishu(target, 5200).await.unwrap().unwrap();
        assert_eq!(first.digest, replay.digest);
        let ack = Receipt {
            source_key: first.source_key,
            digest: first.digest,
            receipt_id: "receipt".into(),
            response: None,
        };
        assert!(tx.finish_feishu(&replay, Some(&ack)).await.unwrap());
        assert!(tx.next_feishu(target, 100000).await.unwrap().is_none());
        assert_eq!(
            tx.feishu_apps(&a, true).await.unwrap()[0]["status"],
            "connected"
        );
        tx.commit().await.unwrap();
    })
    .await
}
#[tokio::test]
async fn gateway_crash_new_epoch_fences_old_socket_and_deduplicates() {
    isolated(|db| async move {
        let ctx = workspace(db.wid, 1).0;
        let old = {
            let store = db.edge_store().await;
            let f = ctx.claim(&store, &call()).await.unwrap();
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let a = socket_fixture(&mut tx).await;
            let g = open_socket(&mut tx).await;
            assert!(
                tx.feishu_receive(&event("once", false, "input"), Some(&a), db.wid)
                    .await
                    .unwrap()
            );
            tx.commit().await.unwrap();
            g
        };
        db.phase("RUST_ACTIVE").await;
        let store = db.edge_store().await;
        let f = ctx.claim(&store, &call()).await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.recover_feishu().await.unwrap();
        let next = open_socket(&mut tx).await;
        tx.feishu_disconnect("app", old).await.unwrap();
        assert!(tx.activate_feishu_socket("app", old).await.is_err());
        let current: Uuid =
            sqlx::query_scalar("SELECT ws_generation FROM control.shared_feishu_apps")
                .fetch_one(tx.connection())
                .await
                .unwrap();
        assert_eq!(current, next);
        assert!(
            !tx.feishu_receive(&event("once", false, "input"), None, db.wid)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
    })
    .await
}

#[tokio::test]
async fn reclaims_real_version_and_deduplicates_business_rejections() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let a = socket_fixture(&mut tx).await;
        sqlx::query("UPDATE control.shared_feishu_apps SET bot_open_id='robot'")
            .execute(tx.connection())
            .await
            .unwrap();
        sqlx::query("INSERT INTO control.feishu_group_claims(wid,app_id,tenant_key,chat_id,issuer,subject,actor_open_id,version,enabled)
            VALUES($1,'app','tenant','group','fixture','principal','alice',4,false)").bind(db.wid).execute(tx.connection()).await.unwrap();
        let mut mention = event("first", true, "hi");
        mention.event["message"]["mentions"] = json!([{"id":{"open_id":"robot"}}]);
        assert!(tx.feishu_receive(&mention, Some(&a), db.wid).await.unwrap());
        let version: i64 = sqlx::query_scalar(
            "SELECT binding_version FROM control.feishu_router_inbox WHERE message_id='first'",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(version, 5);
        let claim = tx.feishu_change(&a, "claim", "app", "group").await.unwrap();
        assert_eq!(claim["version"], 5);
        let target = RouteTarget {
            wid: db.wid,
            target: Target::Workspace,
        };
        let mut delivered = false;
        for _ in 0..2 {
            let d = tx.next_feishu(target, 1).await.unwrap().unwrap();
            if d.message_id == "first" {
                delivered = true;
                assert_eq!(d.scope.binding_version, 5)
            }
        }
        assert!(delivered);
        sqlx::query("UPDATE control.feishu_group_claims SET enabled=false,subject='different'")
            .execute(tx.connection())
            .await
            .unwrap();
        let mut conflict = event("conflict", true, "hi");
        conflict.event["message"]["mentions"] = mention.event["message"]["mentions"].clone();
        let mut foreign = event("foreign", false, "hi");
        foreign.tenant = "another".into();
        let code = tx.feishu_change(&a, "bind", "app", "").await.unwrap();
        let mut occupied = event("occupied", false, code["code"].as_str().unwrap());
        occupied.actor = "another".into();
        for x in [foreign, conflict, occupied] {
            assert!(tx.feishu_receive(&x, Some(&a), db.wid).await.unwrap());
            assert!(!tx.feishu_receive(&x, Some(&a), db.wid).await.unwrap());
            let status: String = sqlx::query_scalar(
                "SELECT state FROM control.feishu_router_inbox WHERE message_id=$1",
            )
            .bind(&x.id)
            .fetch_one(tx.connection())
            .await
            .unwrap();
            assert_eq!(status, "ignored");
        }
        tx.commit().await.unwrap();
        let kept: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.feishu_router_inbox WHERE state='ignored'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(kept, 3);
        // The occupied actor's event is deduplicated, but its failed binding
        // must leave the code available to the intended actor.
        let unused: bool =
            sqlx::query_scalar("SELECT consumed_at IS NULL FROM control.feishu_account_codes")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert!(unused);
    }
    isolated(scenario).await
}
#[tokio::test]
async fn bulk_inbox_recovery_and_purge_leave_edge_head_empty() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let a = socket_fixture(&mut tx).await;
        sqlx::query("INSERT INTO control.feishu_router_inbox(wid,app_id,tenant_key,chat_id,message_id,payload,state,target_issuer,target_subject)
            SELECT $1,'app','tenant','direct',i::text,'{}','pending','fixture','principal' FROM generate_series(1,500) i").bind(db.wid).execute(tx.connection()).await.unwrap();
        assert!(tx.commit().await.unwrap().cursor.is_none());
        for n in [128, 256, 384, 500] {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            assert_eq!(tx.recover_feishu().await.unwrap(), n < 500);
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM control.feishu_router_inbox WHERE skip_reason IS NOT NULL",
            )
            .fetch_one(tx.connection())
            .await
            .unwrap();
            assert_eq!(count, n);
            tx.commit().await.unwrap();
        }
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.purge_feishu(&a.issuer, &a.subject).await.unwrap();
        assert!(tx.feishu_account(db.wid).await.is_err());
        tx.commit().await.unwrap();
        for n in [372, 244, 116, 0] {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            assert!(tx.clean_feishu_account().await.unwrap());
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM control.feishu_router_inbox WHERE target_subject IS NOT NULL",
            )
            .fetch_one(tx.connection())
            .await
            .unwrap();
            assert_eq!(count, n);
            tx.commit().await.unwrap();
        }
        let empty: bool = sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM control.edge_head)")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert!(empty);
    }
    isolated(scenario).await
}
#[tokio::test]
async fn card_lane_does_not_wait_for_ordinary_message() {
    async fn scenario(db: crate::postgres::fixture::Database) {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let f = ctx.claim(&store, &call()).await.unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let a = socket_fixture(&mut tx).await;
        tx.feishu_receive(&event("old", false, "first"), Some(&a), db.wid)
            .await
            .unwrap();
        sqlx::query("INSERT INTO control.feishu_router_inbox(wid,app_id,tenant_key,chat_id,message_id,payload,state,target_issuer,target_subject,actor_open_id,target_wid,identity_version,binding_version,kind,next_at)
            VALUES($1,'app','tenant','direct','card:click','{}','pending','fixture','principal','alice',$1,1,1,'card',10)").bind(db.wid).execute(tx.connection()).await.unwrap();
        let route = RouteTarget {
            wid: db.wid,
            target: Target::Legacy,
        };
        let card = tx.next_feishu(route, 20).await.unwrap().unwrap();
        assert_eq!(card.kind, "card");
        assert_eq!(
            tx.next_feishu_lane(route, 20, false)
                .await
                .unwrap()
                .unwrap()
                .message_id,
            "old"
        );
        assert_eq!(tx.feishu_lane_due(db.wid, true).await.unwrap(), Some(5020));
        tx.commit().await.unwrap();

        let mut notices = store.subscribe_topics();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let receipt = Receipt {
            receipt_id: "ack".into(),
            digest: card.digest.clone(),
            source_key: card.source_key.clone(),
            response: Some(json!({"toast":{"content":"ok","type":"success"}})),
        };
        assert!(tx.finish_feishu(&card, Some(&receipt)).await.unwrap());
        assert!(notices.try_recv().is_err());
        assert!(tx.commit().await.unwrap().cursor.is_none());
        let notice = notices.try_recv().unwrap();
        assert_eq!(notice.wid, db.wid);
        assert_eq!(notice.topic, "feishu.card");
        assert!(notice.cursor.is_none());
        let mut read = store.read(&ctx).await.unwrap();
        let click = Incoming::parse(
            "app",
            &json!({"header":{"event_id":"click"},"event":{
                "operator":{"tenant_key":"tenant","open_id":"alice"},
                "context":{"open_chat_id":"direct"}
            }}),
            true,
        )
        .unwrap();
        assert_eq!(
            read.feishu_card_result(&click).await.unwrap(),
            receipt.response
        );
    }
    isolated(scenario).await
}

#[tokio::test]
async fn gateway_registration_replays_without_new_events_or_stale_ack() {
    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let account = socket_fixture(&mut tx).await;
        let generation = Uuid::new_v4();
        tx.claim_feishu_socket("app", generation).await.unwrap();
        tx.commit().await.unwrap();
        let opened = SocketOpened {
            app: "app",
            generation,
            last: None,
            disconnected: 1,
            authenticated: now(),
            catchup: "gap",
        };
        store.register_result(&ctx, &fence, &opened).await.unwrap();
        store.register_result(&ctx, &fence, &opened).await.unwrap();
        assert_eq!(
            store
                .register_result(
                    &ctx,
                    &fence,
                    &SocketOpened {
                        catchup: "changed",
                        ..opened
                    }
                )
                .await,
            Err(CoreError::Conflict)
        );

        let target = RouteTarget {
            target: Target::Workspace,
            wid: db.wid,
        };
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.feishu_receive(&event("msg", false, "input"), Some(&account), db.wid)
            .await
            .unwrap();
        let (_, stale) = tx
            .claim_feishu_dispatch(target, 100, false)
            .await
            .unwrap()
            .unwrap();
        let (d, attempt) = tx
            .claim_feishu_dispatch(target, 5200, false)
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        let receipt = Receipt {
            source_key: d.source_key.clone(),
            digest: d.digest.clone(),
            receipt_id: "ack".into(),
            response: None,
        };
        let ack = DispatchResult {
            delivery: &d,
            receipt: &receipt,
            attempt,
        };
        assert_eq!(
            store
                .register_result(
                    &ctx,
                    &fence,
                    &DispatchResult {
                        attempt: stale,
                        ..ack
                    }
                )
                .await,
            Err(CoreError::StaleFence)
        );
        store.register_result(&ctx, &fence, &ack).await.unwrap();
        let changed = Receipt {
            receipt_id: "different".into(),
            ..receipt.clone()
        };
        assert_eq!(
            store
                .register_result(
                    &ctx,
                    &fence,
                    &DispatchResult {
                        receipt: &changed,
                        ..ack
                    }
                )
                .await,
            Err(CoreError::Conflict)
        );

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let s = SendPart {
            scope: d.scope.clone(),
            source_key: "reply".into(),
            part: 0,
            uuid: "u".into(),
            operation: "send".into(),
            target_id: Some("msg".into()),
            msg_type: "text".into(),
            content: "{}".into(),
            inline: false,
        };
        let Reservation::Start(attempt) = tx.reserve_feishu(db.wid, &s, true).await.unwrap() else {
            panic!()
        };
        tx.commit().await.unwrap();
        let outcome = Outcome {
            state: "sent".into(),
            message_id: Some("om_sent".into()),
            evidence: None,
        };
        let sent = GatewaySendResult {
            attempt,
            outcome: &outcome,
        };
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        sqlx::query("UPDATE control.feishu_sends SET started_at=started_at-61000 WHERE attempt=$1")
            .bind(attempt)
            .execute(tx.connection())
            .await
            .unwrap();
        tx.expire_feishu_sends().await.unwrap();
        let state: String =
            sqlx::query_scalar("SELECT state FROM control.feishu_sends WHERE attempt=$1")
                .bind(attempt)
                .fetch_one(tx.connection())
                .await
                .unwrap();
        assert_eq!(state, "unknown");
        tx.commit().await.unwrap();
        let failed = Outcome {
            state: "failed".into(),
            message_id: None,
            evidence: None,
        };
        assert_eq!(
            store
                .register_result(
                    &ctx,
                    &fence,
                    &GatewaySendResult {
                        attempt,
                        outcome: &failed
                    }
                )
                .await,
            Err(CoreError::Conflict)
        );
        store.register_result(&ctx, &fence, &sent).await.unwrap();
        let recorded: (String, Option<String>) =
            sqlx::query_as("SELECT state,message_id FROM control.feishu_sends WHERE attempt=$1")
                .bind(attempt)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(recorded, ("sent".into(), outcome.message_id.clone()));
        let mut notices = store.subscribe_topics();
        store.register_result(&ctx, &fence, &sent).await.unwrap();
        store.register_result(&ctx, &fence, &ack).await.unwrap();
        assert!(notices.try_recv().is_err());
        let other = Outcome {
            message_id: Some("om_other".into()),
            ..outcome.clone()
        };
        assert_eq!(
            store
                .register_result(
                    &ctx,
                    &fence,
                    &GatewaySendResult {
                        attempt,
                        outcome: &other
                    }
                )
                .await,
            Err(CoreError::Conflict)
        );
        let closed = SocketClosed {
            app: "app",
            generation,
        };
        store.register_result(&ctx, &fence, &closed).await.unwrap();
        store.register_result(&ctx, &fence, &closed).await.unwrap();
        assert_eq!(
            store.register_result(&ctx, &fence, &opened).await,
            Err(CoreError::StaleFence)
        );
    })
    .await
}

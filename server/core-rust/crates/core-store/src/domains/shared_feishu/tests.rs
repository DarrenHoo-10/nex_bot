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
        tx.recover_feishu().await.unwrap();
        assert_eq!(
            tx.next_feishu(old, clock).await.unwrap().unwrap().digest,
            new.digest
        );
        tx.purge_feishu(&a.issuer, &a.subject).await.unwrap();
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
        assert_eq!(result, Err(CoreError::Unauthorized));
    }
    isolated(scenario).await
}

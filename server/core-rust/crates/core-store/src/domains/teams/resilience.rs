use super::*;
use crate::{events::EffectState, postgres::PgStore};
use core_domain::access::WriteFence;

const SCHEMA_HEAD: &str =
    "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());";

async fn take_over(db: &Database, ctx: &WorkspaceContext) -> (PgStore, WriteFence) {
    sqlx::query(
        "UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1",
    )
    .bind(db.wid)
    .execute(&db.admin)
    .await
    .unwrap();
    let store = db.fresh_store().await;
    let fence = ctx.claim(&store, &call()).await.unwrap();
    (store, fence)
}

#[tokio::test]
async fn concurrent_claim_and_reboot_never_resend_an_inflight_operation() {
    isolated(|db| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SCHEMA_HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[8; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        let action = json!({"op":"stop","id":"stop:w","sessionKey":"dev:pi:w"});
        tx.team_stage(&cipher, action.clone(), 1).await.unwrap();
        tx.commit().await.unwrap();
        let claim = || async {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let picked = tx.team_claim(&cipher, false, false).await.unwrap();
            tx.commit().await.unwrap();
            picked
        };
        let (left, right) = tokio::join!(claim(), claim());
        let stale = left.xor(right).expect("exactly one claimant");
        assert_eq!(stale.operation, action);
        assert!(!stale.lookup());
        let (next, new_fence) = take_over(&db, &ctx).await;
        let mut tx = next.write(&ctx, &new_fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        tx.recover_effects().await.unwrap();
        assert!(
            tx.team_claim(&cipher, false, false)
                .await
                .unwrap()
                .is_none()
        );
        let probe = tx
            .team_claim(&cipher, true, false)
            .await
            .unwrap()
            .expect("check original receipt");
        assert!(probe.lookup());
        assert_eq!(probe.operation, action);
        tx.commit().await.unwrap();
        let mut tx = next.write(&ctx, &new_fence).await.unwrap();
        assert!(
            tx.team_settle(&cipher, stale, &json!({"ok":true}))
                .await
                .is_err()
        );
        drop(tx);
        let mut tx = next.write(&ctx, &new_fence).await.unwrap();
        tx.team_settle(
            &cipher,
            probe,
            &json!({"ok":true,"sourceKey":"stop:w","key":"dev:pi:w"}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let key = EffectKey::new(TOPIC, "stop:w", "stop", 0).unwrap();
        assert_eq!(
            next.read(&ctx)
                .await
                .unwrap()
                .effect_state(&key)
                .await
                .unwrap(),
            Some(EffectState::Sent)
        );
        assert!(store.write(&ctx, &fence).await.is_err());
    })
    .await
}

#[tokio::test]
async fn unstarted_claim_is_recoverable_after_restart() {
    isolated(|db| async move {
        let ctx = context(db.wid).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SCHEMA_HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[9; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        tx.team_stage(
            &cipher,
            json!({"op":"stop","id":"unsent","sessionKey":"dev:pi:w"}),
            1,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let reserved = tx.claim_due(TOPIC, 1).await.unwrap().pop().unwrap();
        tx.commit().await.unwrap();
        let (store, fence) = take_over(&db, &ctx).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        tx.recover_effects().await.unwrap();
        let job = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        assert!(!job.lookup());
        assert_eq!(job.operation["id"], reserved.payload_ref);
        tx.commit().await.unwrap();
    })
    .await
}

#[tokio::test]
async fn ten_thousand_mail_rows_use_run_and_window_index() {
    isolated(|db|async move{
 let ctx=context(db.wid).await;
 let store=db.store().await;
 let fence=ctx.claim(&store,&call()).await.unwrap();
 db.seed(&store,&ctx,&fence,SCHEMA_HEAD).await;
 let cipher=WorkspaceCipher::from_workspace_key(&[6;32]).unwrap();
 let body=cipher.encrypt("synthetic").unwrap();
 let mut tx=store.write(&ctx,&fence).await.unwrap();
 tx.lock_workflow().await.unwrap();
 sqlx::query("INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
 SELECT app.current_wid(),'r'||i,'dev:pi:'||i,'dev','history','/tmp','{}','finished',1,2 FROM generate_series(1,100) i")
 .execute(tx.connection()).await.unwrap();
 tx.commit().await.unwrap();
 for start in (1..=10_000_i32).step_by(250){
 store.renew(&ctx,&fence).await.unwrap();
 let mut tx=store.write(&ctx,&fence).await.unwrap();
 tx.lock_workflow().await.unwrap();
 sqlx::query("INSERT INTO app.cli_team_mail(wid,id,run_id,seq,sender,recipient,type,subject,body,status,created_at,payload_json)
 SELECT app.current_wid(),'m'||i,'r'||((i-1)%100+1),(i-1)/100+1,'lead','worker:w','message','fixture',$1,'read',i::bigint*60000,jsonb_build_object('callRequestId','request-'||i)::text
 FROM generate_series($2::integer,$3::integer) i")
 .bind(&body).bind(start).bind(start+249).execute(tx.connection()).await.unwrap();
 tx.commit().await.unwrap();
 }
 sqlx::query("ANALYZE app.cli_team_mail").execute(&db.admin).await.unwrap();
 let mut tx=store.read(&ctx).await.unwrap();
 let plan:V=sqlx::query_scalar("EXPLAIN (ANALYZE,BUFFERS,FORMAT JSON) SELECT count(*) FROM app.cli_team_mail WHERE wid=app.current_wid() AND run_id=$1 AND created_at>=$2")
 .bind("r100").bind(600_000_000_i64-3_600_000).fetch_one(tx.connection()).await.unwrap();
 let root=&plan[0]["Plan"];
 // RLS can introduce Result, Gather or nested bitmap nodes.
 fn quota_index(plan:&V)->Option<&V>{
 if plan["Index Name"]=="team_mail_hour"{return Some(plan)}
 plan["Plans"].as_array()?.iter().find_map(quota_index)
 }
 let scan=quota_index(root).unwrap_or_else(||panic!("expected team_mail_hour in {root}"));
 eprintln!("D23 quota 10000 rows, scan {} index {} matched {} blocks {}",scan["Node Type"],scan["Index Name"],scan["Actual Rows"],root["Shared Hit Blocks"]);
 assert_eq!(scan["Actual Rows"],1);
 let missing:V=sqlx::query_scalar("EXPLAIN (ANALYZE,BUFFERS,FORMAT JSON) SELECT id FROM app.cli_team_mail
   WHERE wid=app.current_wid() AND type='message' AND payload_json IS NOT NULL
   AND payload_json::jsonb ? 'callRequestId' AND payload_json::jsonb->>'callRequestId'='absent'
   ORDER BY created_at DESC,id DESC LIMIT 1").fetch_one(tx.connection()).await.unwrap();
 assert!(missing.to_string().contains("team_mail_call"),"{missing}");
 }).await
}
#[tokio::test]
async fn unavailable_receipt_backs_off_then_requires_matching_evidence() {
    async fn scenario(db: Database) {
        let ctx = test_context(db.wid, Principal::Job("teams".into())).await;
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SCHEMA_HEAD).await;
        let cipher = WorkspaceCipher::from_workspace_key(&[9; 32]).unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.lock_workflow().await.unwrap();
        tx.team_stage(
            &cipher,
            json!({"op":"stop","id":"stop:test","sessionKey":"dev:pi:w"}),
            1,
        )
        .await
        .unwrap();
        let command = tx.team_claim(&cipher, false, false).await.unwrap().unwrap();
        tx.team_settle(&cipher, command, &json!({"ok":false,"uncertain":true}))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        for delay in [30000, 60000, 120000, 240000, 480000, 900000, 900000, 0] {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.lock_workflow().await.unwrap();
            // Advance only the fixture's due time, keeping the real Core clock.
            sqlx::query("UPDATE app.cli_team_effects SET due_ms=1 WHERE wid=app.current_wid()")
                .execute(tx.connection())
                .await
                .unwrap();
            let at = tx.team_time().await.unwrap();
            let lookup = tx.team_claim(&cipher, true, false).await.unwrap().unwrap();
            assert!(lookup.lookup());
            tx.team_settle(&cipher, lookup, &json!({"ok":false,"error":"offline"}))
                .await
                .unwrap();
            let due: i64 = sqlx::query_scalar(
                "SELECT due_ms FROM app.cli_team_effects WHERE wid=app.current_wid()",
            )
            .fetch_one(tx.connection())
            .await
            .unwrap();
            if delay == 0 {
                assert_eq!(due, i64::MAX)
            } else {
                assert!(due >= at + delay && due <= tx.team_time().await.unwrap() + delay)
            }
            tx.commit().await.unwrap();
        }
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(tx.team_claim(&cipher, true, false).await.unwrap().is_none());
        assert!(
            tx.team_claim(&cipher, false, false)
                .await
                .unwrap()
                .is_none()
        );
        assert!(!tx.team_receipt_ready("stop", "another").await.unwrap());
        assert!(tx.team_receipt_ready("stop", "stop:test").await.unwrap());
        let late = tx.team_claim(&cipher, true, false).await.unwrap().unwrap();
        tx.team_settle(
            &cipher,
            late,
            &json!({"ok":true,"sourceKey":"stop:test","key":"dev:pi:w"}),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let key = EffectKey::new(TOPIC, "stop:test", "stop", 0).unwrap();
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&key)
                .await
                .unwrap(),
            Some(EffectState::Sent)
        )
    }
    isolated(scenario).await
}

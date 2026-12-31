use super::*;
use crate::{
    Store,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};

const SEED: &str = "
INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
INSERT INTO app.users VALUES(app.current_wid(),'fixture','active');
INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
 VALUES(app.current_wid(),'bot','personal','fixture','active');
INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,workspace_id)
 SELECT app.current_wid(),k,'bot','fixture','open','personal' FROM unnest(ARRAY['one','two','three']) k;
INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
 SELECT wid,'session-'||id,'personal','fixture',id,'bot',id,'1','1','active',100 FROM app.conversations;
INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,workspace_id)
 SELECT wid,'task-'||id,'bot','fixture',id,'queued',100,101,'personal' FROM app.conversations;
INSERT INTO app.agent_task_links(wid,task_id,bot_id,origin,source_key)
 SELECT wid,id,'bot',CASE conversation_id WHEN 'one' THEN 'owner' WHEN 'two' THEN 'job' ELSE 'routine' END,id FROM app.tasks;
INSERT INTO app.chat_dispatch(wid,task_id,selection,due_ms)
 SELECT wid,id,'{}',CASE conversation_id WHEN 'one' THEN 30000 WHEN 'two' THEN 10000 ELSE 20000 END FROM app.tasks;
";

#[tokio::test]
async fn owner_keeps_priority_and_exclusion_is_by_conversation() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        {
            let mut read = store.read(&ctx).await.unwrap();
            let mut excluded = Vec::new();
            for id in ["one", "two", "three"] {
                let due = read.due_run(false, &excluded).await.unwrap().unwrap();
                assert_eq!(due.conversation(), id);
                excluded.push(id.to_owned());
            }
            assert!(read.due_run(false, &excluded).await.unwrap().is_none());
        }
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.chat_dispatch SET due_ms=50000 WHERE task_id='task-one'",
        )
        .await;
        let due = store
            .read(&ctx)
            .await
            .unwrap()
            .due_run(false, &[])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(due.conversation(), "one");
        let next = store.read(&ctx).await.unwrap().due_run(false, &["one".into()]).await.unwrap().unwrap();
        assert_eq!(next.conversation(), "two");
    })
    .await;
}

#[tokio::test]
async fn chat_observation_cannot_claim_or_postpone_a_replaced_task() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,SEED).await;
        for change in [
            "UPDATE app.tasks SET version=version+1 WHERE id='task-one'",
            "UPDATE app.runtime_sessions SET version=version+1 WHERE conversation_id='one'",
            "UPDATE app.chat_dispatch SET due_ms=30001 WHERE task_id='task-one'",
            "INSERT INTO app.memory_pending_targets(wid,kind,target_id,rule_id) VALUES(app.current_wid(),'tasks','task-one','pending')",
        ] {
            let due = store.read(&ctx).await.unwrap().due_run(false,&[]).await.unwrap().unwrap();
            assert_eq!(due.conversation(),"one");
            db.seed(&store,&ctx,&fence,change).await;
            let mut tx = store.write(&ctx,&fence).await.unwrap();
            assert!(!due.current(&mut tx).await.unwrap());
            assert_eq!(due.advance(&mut tx, now()).await.unwrap(), None);
            if change.starts_with("UPDATE app.tasks ") {
                due.defer(&mut tx,i64::MAX).await.unwrap();
                assert_eq!(tx.next_due(false,&[]).await.unwrap().unwrap().conversation(),"one");
            }
        }
        let due = store.read(&ctx).await.unwrap().due_run(false,&[]).await.unwrap().unwrap();
        assert_eq!(due.conversation(),"two");
    }).await;
}

#[tokio::test]
async fn maintenance_must_still_match_the_original_generation_and_schedule() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        db.seed(
            &store,
            &ctx,
            &fence,
            "
            UPDATE app.tasks SET status='succeeded',ended_at=101 WHERE id='task-one';
            INSERT INTO app.runtime_maintenance_due(wid,conversation_id,due_ms,reason,estimate)
            VALUES(app.current_wid(),'one',0,'budget',100)",
        )
        .await;
        // A model outage postpones exactly this generation. The entry remains
        // eligible when it becomes due again and has not consumed an attempt.
        {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let due = tx.next_due(true, &[]).await.unwrap().unwrap();
            let retry_at = now() + 15 * 60_000;
            due.defer(&mut tx, retry_at).await.unwrap();
            assert!(tx.next_due(true, &[]).await.unwrap().is_none());
            let state: (i64,i64) = sqlx::query_as(
                "SELECT generation,due_ms FROM app.runtime_maintenance_due WHERE conversation_id='one'")
                .fetch_one(tx.connection()).await.unwrap();
            assert_eq!(state, (due.generation, retry_at));
        }
        for change in [
            "UPDATE app.runtime_maintenance_due SET generation=generation+1",
            "UPDATE app.runtime_maintenance_due SET estimate=101",
            "UPDATE app.runtime_maintenance_due SET due_ms=1",
        ] {
            let due = store
                .read(&ctx)
                .await
                .unwrap()
                .due_run(true, &[])
                .await
                .unwrap()
                .unwrap();
            db.seed(&store, &ctx, &fence, change).await;
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            assert!(!due.current(&mut tx).await.unwrap());
            assert_eq!(due.advance(&mut tx, now()).await.unwrap(), None);
            due.defer(&mut tx, i64::MAX).await.unwrap();
            assert!(tx.next_due(true, &[]).await.unwrap().is_some());
        }
    })
    .await;
}

#[tokio::test]
async fn a_snapshot_can_only_win_one_generation() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        for maintenance in [false, true] {
            if maintenance {
                db.seed(&store,&ctx,&fence,"
                    UPDATE app.tasks SET status='succeeded',ended_at=101 WHERE id='task-one';
                    INSERT INTO app.runtime_maintenance_due(wid,conversation_id,due_ms,reason,estimate)
                    VALUES(app.current_wid(),'one',0,'budget',100)").await;
            }
            let due = store.read(&ctx).await.unwrap().due_run(maintenance,&[]).await.unwrap().unwrap();
            let mut tx = store.write(&ctx,&fence).await.unwrap();
            assert!(due.current(&mut tx).await.unwrap());
            assert_eq!(due.advance(&mut tx, now()).await.unwrap(), Some(1));
            assert_eq!(due.advance(&mut tx, now()).await.unwrap(), None);
            // Roll back the partial transition before preparing the next case.
            drop(tx);
        }
    }).await;
}

#[tokio::test]
async fn withdrawal_during_denial_rolls_back_only_that_conversation() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;

        let mut sibling = store.write(&ctx, &fence).await.unwrap();
        let other = sibling.next_due(false, &["one".into()]).await.unwrap().unwrap();
        assert_eq!(other.conversation(), "two");
        assert_eq!(other.advance(&mut sibling, now()).await.unwrap(), Some(1));
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let due = tx.next_due(false, &[]).await.unwrap().unwrap();
        assert!(due.current(&mut tx).await.unwrap());
        // The denial already won the task CAS, but erasure can still add
        // its barrier before the publication checks pending targets.
        sqlx::query("UPDATE app.tasks SET status='failed',ended_at=101,version=version+1 WHERE id='task-one'")
            .execute(tx.connection()).await.unwrap();
        db.seed(&store, &ctx, &fence,
            "INSERT INTO app.memory_pending_targets(wid,kind,target_id,rule_id)
             VALUES(app.current_wid(),'tasks','task-one','pending')").await;
        assert_eq!(due.publish_denial(&mut tx, "denied").await, Err(CoreError::Conflict));
        assert!(matches!(tx.commit().await, Err(CoreError::Conflict)));

        sibling.commit().await.unwrap();
        let intact: bool = sqlx::query_scalar(
            "SELECT (SELECT status='queued' AND ended_at IS NULL FROM app.tasks WHERE id='task-one')
                AND (SELECT status='running' FROM app.tasks WHERE id='task-two')
                AND NOT EXISTS(SELECT FROM app.message)",
        ).fetch_one(&db.admin).await.unwrap();
        assert!(intact);

        // Workspace revocation still fences both independent writers.
        let mut first = store.write(&ctx, &fence).await.unwrap();
        let mut second = store.write(&ctx, &fence).await.unwrap();
        sqlx::query("UPDATE app.tasks SET version=version+1 WHERE id='task-two'")
            .execute(first.connection()).await.unwrap();
        sqlx::query("UPDATE app.tasks SET version=version+1 WHERE id='task-three'")
            .execute(second.connection()).await.unwrap();
        store.revoke();
        assert!(matches!(first.commit().await, Err(CoreError::StaleFence)));
        assert!(matches!(second.commit().await, Err(CoreError::StaleFence)));
    }).await;
}

#[tokio::test]
async fn database_fence_failure_wins_even_if_the_task_is_also_withdrawn() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        let due = store
            .read(&ctx)
            .await
            .unwrap()
            .due_run(false, &[])
            .await
            .unwrap()
            .unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.memory_pending_targets(wid,kind,target_id,rule_id)
             VALUES(app.current_wid(),'tasks','task-one','pending')",
        )
        .await;
        sqlx::raw_sql(
            "CREATE FUNCTION app.fence_publication() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN RAISE SQLSTATE 'P7001'; END $$;
             CREATE TRIGGER fence_publication BEFORE UPDATE ON app.tasks
             FOR EACH ROW EXECUTE FUNCTION app.fence_publication()",
        )
        .execute(&db.admin)
        .await
        .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(
            due.publish_denial(&mut tx, "denied").await,
            Err(CoreError::StaleFence)
        );
    })
    .await;
}

#[tokio::test]
async fn expired_and_failed_idle_digests_are_removed_without_disturbing_budget_work() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        for (status, age, reason, discard) in [
            ("failed", 1, "digest", true),
            ("cancelled", 1, "digest", true),
            ("succeeded", 4 * DAY, "digest", true),
            ("succeeded", DAY, "digest", false),
            ("succeeded", 4 * DAY, "budget", false),
        ] {
            let at = now();
            db.seed(
                &store, &ctx, &fence,
                &format!("UPDATE app.tasks SET status='{status}',ended_at={} WHERE id='task-one';
                    INSERT INTO app.runtime_maintenance_due(wid,conversation_id,due_ms,reason,estimate)
                    VALUES(app.current_wid(),'one',0,'{reason}',0)
                    ON CONFLICT(wid,conversation_id) DO UPDATE SET reason=excluded.reason", at - age),
            ).await;
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let due = tx.next_due(true, &[]).await.unwrap().unwrap();
            assert_eq!(due.discard_stale_digest(&mut tx, at).await.unwrap(), discard);
            assert_eq!(tx.next_due(true, &[]).await.unwrap().is_none(), discard);
            tx.commit().await.unwrap();
        }
    })
    .await;
}

#[tokio::test]
async fn paused_model_only_rechecks_the_affected_selection_and_fences_old_claims() {
    isolated(|db| async move {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store, &ctx, &fence, SEED).await;
        db.seed(
            &store, &ctx, &fence,
            "UPDATE app.tasks SET status='succeeded', ended_at=101 WHERE id='task-one';
             INSERT INTO app.runtime_maintenance_due(wid,conversation_id,due_ms,reason,estimate)
             VALUES(app.current_wid(),'one',0,'budget',100)",
        ).await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let due = tx.next_due(true, &[]).await.unwrap().unwrap();
        due.pause_model(&mut tx, Some("original")).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert!(tx.next_due(true, &[]).await.unwrap().is_none());
        tx.wake_model_maintenance(Some("other")).await.unwrap();
        assert!(tx.next_due(true, &[]).await.unwrap().is_none());
        tx.wake_model_maintenance(Some("original")).await.unwrap();
        let next = tx.next_due(true, &[]).await.unwrap().unwrap();
        assert_eq!(next.task, due.task);
        assert_eq!(next.selection, due.selection);
        assert_eq!(next.reason, due.reason);
        assert!(next.generation > due.generation);
        due.pause_model(&mut tx, Some("original")).await.unwrap();
        assert!(next.current(&mut tx).await.unwrap());
        next.defer(&mut tx, i64::MAX).await.unwrap();
        tx.wake_model_maintenance(None).await.unwrap();
        assert!(tx.next_due(true, &[]).await.unwrap().is_none());
    })
    .await;
}

use super::*;
use crate::postgres::PgStore;
use core_domain::access::WriteFence;

// Two failed, fully reported parts are both mergeable and due for auto-archive.
async fn setup(db: &Database) -> (PgStore, WorkspaceContext, WriteFence) {
    let ctx = context(db.wid).await;
    let store = db.store().await;
    let f = ctx.claim(&store, &call()).await.unwrap();
    db.seed(&store, &ctx, &f, SEED).await;
    db.seed(&store, &ctx, &f, "
        INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status)
          SELECT app.current_wid(),c,'b','local-owner','open' FROM unnest(ARRAY['main','c1','c2']) c;
        INSERT INTO app.job_splits(wid,id,bot_id,conversation_id,title,source_key,created_at)
          VALUES(app.current_wid(),'s','b','main','split','split',1);
        INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at,ended_at)
          SELECT app.current_wid(),'t:'||i,'b','local-owner','c'||i,'failed',1,50,2 FROM generate_series(1,2)i;
        INSERT INTO app.agent_jobs(wid,id,bot_id,conversation_id,title,brief_json,source_key,created_at,split_id,split_position)
          SELECT app.current_wid(),'j'||i,'b','c'||i,'test','{}','s'||i,1,'s',i-1 FROM generate_series(1,2)i ORDER BY i;
        INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,source_key,content,created_ms,conversation_id,task_id)
          SELECT app.current_wid(),'m'||i,'b','local-owner',i,'assistant','result','job-report:r'||i,'test',2,'c'||i,'t:'||i FROM generate_series(1,2)i;
        INSERT INTO app.agent_job_reports(wid,id,job_id,task_id,state,summary,automatic,message_id,created_at)
          SELECT app.current_wid(),'r'||i,'j'||i,'t:'||i,'failed','test',1,'m'||i,2 FROM generate_series(1,2)i;
    ").await;
    (store, ctx, f)
}

// Pause after the SQL snapshot, then commit a competitor before the CAS.
// Avoid scheduling assumptions and sleeps.
async fn interleave<A: Future, B: Future>(
    p: &Adapter,
    first: A,
    competitor: B,
) -> (A::Output, B::Output) {
    tokio::pin!(first);
    tokio::select! {
        _ = &mut first => panic!("did not reach the expected job snapshot"),
        _ = p.paused.notified() => {}
    }
    let winner = competitor.await;
    p.resume.notify_one();
    (first.await, winner)
}

#[tokio::test]
async fn stale_merge_cannot_dispatch_after_stop_and_declined_merge_leaves_split_open() {
    isolated(|db| async move {
        let (store, ctx, f) = setup(&db).await;
        let mut recovery = store.write(&ctx, &f).await.unwrap();
        let unavailable = Adapter {
            decline_merge: true,
            ..Default::default()
        };
        recovery.merge_jobs(&unavailable, 5).await.unwrap();
        recovery.commit().await.unwrap();

        let slow = Adapter {
            pause_on_fact: 1,
            ..Default::default()
        };
        let mut recovery = store.write(&ctx, &f).await.unwrap();
        let (result, ()) = interleave(&slow, recovery.merge_jobs(&slow, 6), async {
            let mut stop = store.write(&ctx, &f).await.unwrap();
            stop.stop_split(&Adapter::default(), "s").await.unwrap();
            stop.commit().await.unwrap();
        })
        .await;
        result.unwrap();
        assert_eq!(slow.merges.load(Ordering::Relaxed), 0);
        let part = recovery.job(&slow, "j1").await.unwrap();
        assert!(part.raw["split_stopped"].is_number());
        assert!(part.raw["split_merged"].is_null());
        assert_eq!(part.view["stage"], "failed");
        recovery.commit().await.unwrap();
    })
    .await;
}

fn input(client: &str) -> Value {
    json!({"jobId":"j1","clientId":client,"text":"continue"})
}

#[tokio::test]
async fn split_stop_refreshes_a_finished_part_that_admitted_input_during_projection() {
    isolated(|db| async move {
        let (store, ctx, f) = setup(&db).await;
        let slow = Adapter {
            pause_on_fact: 1,
            ..Default::default()
        };
        let p = Adapter::default();
        let mut stop = store.write(&ctx, &f).await.unwrap();
        let (result, ()) = interleave(&slow, stop.stop_split(&slow, "s"), async {
            let mut next = store.write(&ctx, &f).await.unwrap();
            next.job_input(&p, &input("next"), "system", None, false)
                .await
                .unwrap();
            next.commit().await.unwrap();
        })
        .await;
        result.unwrap();
        stop.commit().await.unwrap();
        let mut check = store.write(&ctx, &f).await.unwrap();
        let part = check.job(&p, "j1").await.unwrap();
        assert_eq!(part.raw["task_id"], "t:next");
        assert_eq!(part.raw["task_status"], "cancelled");
        assert_eq!(part.view["stage"], "stopped");
        assert_eq!(check.job(&p, "j2").await.unwrap().view["stage"], "failed");
        check.stop_split(&p, "s").await.unwrap();
        check.merge_jobs(&p, 100).await.unwrap();
        assert_eq!(p.merges.load(Ordering::Relaxed), 0);
    })
    .await;
}

fn archive(client: &str, i: i32) -> Value {
    json!({"botId":"b","clientId":client,"targets":[{"id":format!("j{i}"),"taskId":format!("t:{i}"),"version":0}]})
}

#[tokio::test]
async fn stale_sweep_preserves_manual_undo_and_archives_the_other_job() {
    isolated(|db| async move {
        let (store, ctx, f) = setup(&db).await;
        // The first projection chooses a candidate, the second checks eligibility.
        let slow = Adapter {
            pause_on_fact: 2,
            ..Default::default()
        };
        let mut sweep = store.write(&ctx, &f).await.unwrap();
        let (result, ()) = interleave(&slow, sweep.sweep_jobs(&slow), async {
            let p = Adapter::default();
            let mut manual = store.write(&ctx, &f).await.unwrap();
            let saved = manual
                .change_archive(&p, "archive", &archive("save", 1), "manual", None)
                .await
                .unwrap();
            let undo = json!({"botId":"b","clientId":"undo","batchId":saved["batchId"]});
            let restored = manual
                .change_archive(&p, "restore", &undo, "manual", None)
                .await
                .unwrap();
            assert_eq!(restored["changed"][0]["version"], 2);
            manual.commit().await.unwrap();
        })
        .await;
        result.unwrap();
        let restored = sweep.job(&slow, "j1").await.unwrap();
        assert_eq!(restored.view["version"], 2);
        assert!(restored.view["archivedAt"].is_null());
        assert!(restored.raw["restored_at"].is_number());
        assert_eq!(
            sweep.job(&slow, "j2").await.unwrap().view["archiveSource"],
            "auto"
        );
        sweep.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn archive_replays_concurrent_receipt_and_rolls_back_mismatched_attempt() {
    isolated(|db| async move {
        let (store, ctx, f) = setup(&db).await;
        let p = Adapter::default();
        for (key, winner_target) in [("different", 1), ("same", 2)] {
            let slow = Adapter {
                pause_on_fact: 1,
                ..Default::default()
            };
            let mut second = store.write(&ctx, &f).await.unwrap();
            let request = archive(key, 2);
            let (duplicate, winner) = interleave(
                &slow,
                second.change_archive(&slow, "archive", &request, "manual", None),
                async {
                    let mut first = store.write(&ctx, &f).await.unwrap();
                    let result = first
                        .change_archive(&p, "archive", &archive(key, winner_target), "manual", None)
                        .await
                        .unwrap();
                    first.commit().await.unwrap();
                    result
                },
            )
            .await;
            assert_eq!(winner["changed"][0]["version"], 1);
            if winner_target == 1 {
                assert!(duplicate.is_err());
                assert_eq!(
                    second.job(&p, "j2").await.unwrap().raw["admission_revision"],
                    0
                );
                assert_eq!(second.job(&p, "j2").await.unwrap().view["version"], 0);
            } else {
                assert_eq!(duplicate.unwrap(), winner);
            }
            second.commit().await.unwrap();
        }
    })
    .await;
}

#[tokio::test]
async fn new_input_invalidates_first_archive_even_with_no_prior_archive_row() {
    isolated(|db| async move {
        let (store, ctx, f) = setup(&db).await;
        let slow = Adapter {
            pause_on_fact: 1,
            ..Default::default()
        };
        let mut stale = store.write(&ctx, &f).await.unwrap();
        let (result, ()) = interleave(
            &slow,
            stale.change_archive(&slow, "archive", &archive("save", 1), "manual", None),
            async {
                let mut next = store.write(&ctx, &f).await.unwrap();
                next.job_input(&Adapter::default(), &input("next"), "system", None, false)
                    .await
                    .unwrap();
                next.commit().await.unwrap();
            },
        )
        .await;
        let result = result.unwrap();
        assert_eq!(result["changed"], json!([]));
        assert_eq!(result["skipped"][0]["reason"], "任务已变化");
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.job_archive_state WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(stale.connection())
                .await
                .unwrap();
        assert_eq!(count, 0);
        stale.commit().await.unwrap();
    })
    .await;
}

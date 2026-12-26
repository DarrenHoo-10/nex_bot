use super::*;
use std::time::Duration;

#[tokio::test]
async fn lost_ack_waits_for_the_original_admission() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let mut first = store.write(&c, &f).await.unwrap();
        let expected = first
            .send_chat(submission("lost", "once", None), &Local)
            .await
            .unwrap();
        // Start the second transaction before measuring. The normal row-lock
        // timeout is 200 ms, far below the time the first writer holds its inbox.
        let mut second = store.write(&c, &f).await.unwrap();
        let wait = Instant::now();
        let (committed, replay) = tokio::join!(
            async {
                tokio::time::sleep(Duration::from_millis(500)).await;
                first.commit().await
            },
            second.send_chat(submission("lost", "once", None), &Local)
        );
        committed.unwrap();
        assert_eq!(replay.unwrap(), expected);
        assert!(wait.elapsed() >= Duration::from_millis(500));
        second.commit().await.unwrap();
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM app.tasks),(SELECT count(*) FROM app.message)",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(counts, (1, 1));
    })
    .await;
}

// Run the two pre-fix lock orders with real triggers and the runtime role.
// Only these negative controls extend the normal 200 ms timeout so PostgreSQL
// can detect the cycle instead of timing out one statement first.
#[tokio::test]
async fn old_inbox_orders_deadlock_but_workflow_first_serializes() {
    isolated(|db|async move{
        let (store,c,f)=setup(&db).await;
        let mut init=store.write(&c,&f).await.unwrap();
        init.open_conversation("b","one").await.unwrap();
        init.commit().await.unwrap();
        for cross_domain in [false,true] {
            let mut a=store.write(&c,&f).await.unwrap();
            let mut b=store.write(&c,&f).await.unwrap();
            for tx in [&mut a,&mut b] {
                sqlx::query("SELECT set_config('lock_timeout','4s',true),set_config('statement_timeout','5s',true),set_config('transaction_timeout','6s',true)")
                    .execute(tx.connection()).await.unwrap();
            }
            let bot="SELECT id FROM app.bots WHERE id='b' FOR SHARE";
            let inbox="SELECT owner_id FROM app.inbox WHERE bot_id='b' FOR UPDATE";
            let workflow="SELECT pg_advisory_xact_lock(hashtextextended('workflow:'||app.current_wid()::text,0))";
            for sql in [bot,inbox] {
                sqlx::query(sql).execute(a.connection()).await.unwrap();
            }
            let (left,right)=if cross_domain {
                sqlx::query(workflow).execute(b.connection()).await.unwrap();
                (workflow,"SELECT id FROM app.bots WHERE id='b' FOR UPDATE")
            } else {
                sqlx::query(bot).execute(b.connection()).await.unwrap();
                // D06 now takes KEY SHARE in the real trigger. The update must
                // succeed while b holds SHARE. Reproduce the old trigger's
                // stronger lock explicitly for the negative control below.
                let updated=sqlx::query("UPDATE app.conversations SET version=version+1 WHERE bot_id='b'")
                    .execute(a.connection()).await.unwrap();
                assert_eq!(updated.rows_affected(),1);
                ("SELECT id FROM app.bots WHERE id='b' FOR NO KEY UPDATE",inbox)
            };
            let (l,r)=tokio::join!(sqlx::query(left).execute(a.connection()),sqlx::query(right).execute(b.connection()));
            assert_ne!(l.is_ok(),r.is_ok());
            let error=l.err().or_else(||r.err()).unwrap();
            assert_eq!(error.as_database_error().unwrap().code().as_deref(),Some("40P01"));
            eprintln!("D07 old order cross_domain={cross_domain}: 40P01");
        }
        let mut a=store.write(&c,&f).await.unwrap();
        let mut b=store.write(&c,&f).await.unwrap();
        a.lock_inbox("b").await.unwrap();
        let (x,y)=tokio::join!(async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            a.open_conversation("b","two").await.unwrap();
            a.commit().await
        },async {
            b.mark_read("b",None,0).await.unwrap();
            b.commit().await
        });
        x.unwrap();
        y.unwrap();
    }).await;
}

#[tokio::test]
async fn concurrent_withdrawals_use_successive_committed_epochs() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let one = send(&store, &c, &f, submission("one", "one", Some("new")))
            .await
            .unwrap();
        let two = send(&store, &c, &f, submission("two", "two", Some("new")))
            .await
            .unwrap();
        let mut a = store.write(&c, &f).await.unwrap();
        let mut b = store.write(&c, &f).await.unwrap();
        a.delete_topic("b", &one.conversation_id, &Local)
            .await
            .unwrap();
        let (x, y) = tokio::join!(a.commit(), async {
            b.delete_topic("b", &two.conversation_id, &Local)
                .await
                .unwrap();
            b.commit().await
        });
        x.unwrap();
        y.unwrap();
        let epochs: Vec<i64> = sqlx::query_scalar(
            "SELECT privacy_epoch FROM app.session_checkpoint ORDER BY privacy_epoch",
        )
        .fetch_all(&db.admin)
        .await
        .unwrap();
        let head: i64 = sqlx::query_scalar("SELECT privacy_epoch FROM app.sync_head")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        assert_eq!(epochs, [head - 1, head]);
    })
    .await;
}

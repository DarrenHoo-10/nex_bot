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

// Only the negative controls wait longer than PostgreSQL's deadlock detector.
// Changing a running transaction_timeout does not re-arm it on PostgreSQL 17.
async fn old_order(
    tx: &mut PgWrite,
    first: &[&str],
    both_locked: &tokio::sync::Barrier,
    last: &str,
) -> std::result::Result<(), sqlx::Error> {
    for sql in [
        "SET LOCAL transaction_timeout = 0",
        "SET LOCAL transaction_timeout = '6s'",
        "SET LOCAL idle_in_transaction_session_timeout = '6s'",
        "SET LOCAL statement_timeout = '5s'",
        "SET LOCAL lock_timeout = '4s'",
    ] {
        sqlx::query(sql).execute(tx.connection()).await.unwrap();
    }
    // A missing fixture row must fail before the barrier, not look like a lock.
    for sql in first {
        sqlx::query(sql).fetch_one(tx.connection()).await.unwrap();
    }
    both_locked.wait().await;
    sqlx::query(last)
        .fetch_one(tx.connection())
        .await
        .map(|_| ())
}

#[tokio::test]
async fn old_inbox_orders_deadlock_but_workflow_first_serializes() {
    const BOT: &str = "SELECT id FROM app.bots WHERE id='b' FOR SHARE";
    const INBOX: &str = "SELECT owner_id FROM app.inbox WHERE bot_id='b' FOR UPDATE";
    const WORKFLOW: &str =
        "SELECT pg_advisory_xact_lock(hashtextextended('workflow:'||app.current_wid()::text,0))";
    // Reproduce the old bump_bot_scope lock upgrade explicitly. The new
    // trigger takes KEY SHARE, which is compatible with the other reader.
    const UPGRADE: &str = "SELECT id FROM app.bots WHERE id='b' FOR NO KEY UPDATE";
    const RETIRE: &str = "SELECT id FROM app.bots WHERE id='b' FOR UPDATE";

    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let mut init = store.write(&c, &f).await.unwrap();
        init.open_conversation("b", "one").await.unwrap();
        init.commit().await.unwrap();

        // The live KEY SHARE trigger must remain compatible with a second reader.
        {
            let mut reader = store.write(&c, &f).await.unwrap();
            sqlx::query(BOT).fetch_one(reader.connection()).await.unwrap();
            let mut writer = store.write(&c, &f).await.unwrap();
            let updated = sqlx::query("UPDATE app.conversations SET version=version+1 WHERE bot_id='b'")
                .execute(writer.connection()).await.unwrap();
            assert_eq!(updated.rows_affected(), 1);
            writer.commit().await.unwrap();
            reader.commit().await.unwrap();
        }

        for (name, other, left, right) in [
            ("inbox", BOT, UPGRADE, INBOX),
            ("cross-domain", WORKFLOW, WORKFLOW, RETIRE),
        ] {
            let mut a = store.write(&c, &f).await.unwrap();
            let mut b = store.write(&c, &f).await.unwrap();
            let both_locked = tokio::sync::Barrier::new(2);
            let second = [other];
            let (l, r) = tokio::join!(
                old_order(&mut a, &[BOT, INBOX], &both_locked, left),
                old_order(&mut b, &second, &both_locked, right),
            );
            let error = match (l, r) {
                (Ok(()), Err(e)) | (Err(e), Ok(())) => e,
                pair => panic!("expected one deadlock victim for {name}, got {pair:?}"),
            };
            assert_eq!(error.as_database_error().unwrap().code().as_deref(), Some("40P01"));
            eprintln!("D07 old order {name}: 40P01");
        }

        // Keep the real write timeouts. Release A only once B is visibly
        // waiting for A's workflow lock, without relying on a scheduling delay.
        let mut a = store.write(&c, &f).await.unwrap();
        let mut b = store.write(&c, &f).await.unwrap();
        a.lock_inbox("b").await.unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(a.connection()).await.unwrap();
        let waiter: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(b.connection()).await.unwrap();
        let (x, y) = tokio::join!(
            async {
                tokio::time::timeout(Duration::from_secs(1), async {
                    loop {
                        let waiting: bool = sqlx::query_scalar(
                            "SELECT $1=ANY(pg_blocking_pids($2)) AND EXISTS (
                                SELECT FROM pg_locks WHERE pid=$2 AND locktype='advisory' AND NOT granted)",
                        ).bind(holder).bind(waiter).fetch_one(&db.admin).await.unwrap();
                        if waiting {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                }).await.expect("mark_read must wait for the workflow lock");
                a.open_conversation("b", "two").await.unwrap();
                a.commit().await
            },
            async {
                b.mark_read("b", None, 0).await.unwrap();
                b.commit().await
            }
        );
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

#[tokio::test]
async fn no_event_hit_still_interrupts_only_the_affected_maintenance() {
    isolated(|db|async move {
        let (store,c,f)=setup(&db).await;
        let mut tx=store.write(&c,&f).await.unwrap();
        let main=tx.open_conversation("b","main").await.unwrap();
        let other=tx.open_conversation("b","other").await.unwrap();
        tx.commit().await.unwrap();
        db.seed(&store,&c,&f,&format!("INSERT INTO app.message(wid,id,workspace_id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms,conversation_id)
            VALUES(app.current_wid(),'nohit','personal','b','fixture',1,'user','message','withdraw','legacy:1',10,'{main}');
            INSERT INTO app.maintenance_runs(wid,id,conversation_id,bot_id,runtime_session_id,model_id,reason,status,estimate,started_at)
              SELECT wid,id,conversation_id,bot_id,id,'mock','digest','active',0,10 FROM app.runtime_sessions WHERE conversation_id IN ('{main}','{other}');
            INSERT INTO app.run_lease(wid,conversation_id,run_id,generation,runtime_id,owner_epoch,checkpoint_id,through,deadline_ms,created_ms)
              SELECT wid,conversation_id,id,1,id,1,'root',0,200,1 FROM app.maintenance_runs")).await;
        let mut tx=store.write(&c,&f).await.unwrap();
        tx.revoke_chat("b",&["nohit".into()],true,&Local).await.unwrap();
        tx.commit().await.unwrap();
        let ok:bool=sqlx::query_scalar("SELECT
             EXISTS(SELECT FROM app.maintenance_runs WHERE conversation_id=$1 AND status='interrupted')
             AND NOT EXISTS(SELECT FROM app.run_lease WHERE conversation_id=$1)
             AND EXISTS(SELECT FROM app.maintenance_runs WHERE conversation_id=$2 AND status='active')
             AND EXISTS(SELECT FROM app.run_lease WHERE conversation_id=$2)
             AND NOT EXISTS(SELECT FROM app.session_event WHERE kind='redaction')")
            .bind(main).bind(other).fetch_one(&db.admin).await.unwrap();
        assert!(ok);
    }).await;
}

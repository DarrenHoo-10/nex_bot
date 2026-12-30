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
        // Start the second transaction before measuring. Release the first
        // writer within the ordinary 200 ms row lock timeout.
        let mut second = store.write(&c, &f).await.unwrap();
        let wait = Instant::now();
        let (committed, replay) = tokio::join!(
            async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                first.commit().await
            },
            second.send_chat(submission("lost", "once", None), &Local)
        );
        committed.unwrap();
        assert_eq!(replay.unwrap(), expected);
        assert!(wait.elapsed() >= Duration::from_millis(50));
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
async fn opposite_row_orders_deadlock_but_admission_skips_the_inbox() {
    const BOT: &str = "SELECT id FROM app.bots WHERE id='b' FOR SHARE";
    const INBOX: &str = "SELECT owner_id FROM app.inbox WHERE bot_id='b' FOR UPDATE";
    const CONVERSATION: &str = "SELECT id FROM app.conversations WHERE bot_id='b' FOR UPDATE";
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
            sqlx::query(BOT)
                .fetch_one(reader.connection())
                .await
                .unwrap();
            let mut writer = store.write(&c, &f).await.unwrap();
            let updated =
                sqlx::query("UPDATE app.conversations SET version=version+1 WHERE bot_id='b'")
                    .execute(writer.connection())
                    .await
                    .unwrap();
            assert_eq!(updated.rows_affected(), 1);
            writer.commit().await.unwrap();
            reader.commit().await.unwrap();
        }

        for (name, other, left, right) in [
            ("inbox", BOT, UPGRADE, INBOX),
            ("cross-domain", CONVERSATION, CONVERSATION, RETIRE),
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
            assert_eq!(
                error.as_database_error().unwrap().code().as_deref(),
                Some("40P01")
            );
            eprintln!("D07 old order {name}: 40P01");
        }

        // A published message owns the shared sequence until commit.
        // Plain admission, opening another session and a no-op read must
        // still make progress under the normal short transaction limit.
        let mut a = store.write(&c, &f).await.unwrap();
        let mut b = store.write(&c, &f).await.unwrap();
        a.send_chat(submission("held", "held", Some("new")), &Local)
            .await
            .unwrap();
        let conv = b.open_conversation("b", "two").await.unwrap();
        b.accept_chat(&conv, "other", "key", "fixture", None, &Local)
            .await
            .unwrap();
        b.mark_read("b", None, 0).await.unwrap();
        b.commit().await.unwrap();
        a.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn topic_read_claim_and_stop_ignore_another_topics_uncommitted_seq() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let one = send(&store,&c,&f,submission("a","a",Some("new"))).await.unwrap();
        let two = send(&store,&c,&f,submission("b","b",Some("new"))).await.unwrap();
        let conv = &two.conversation_id;
        let next = send(&store,&c,&f,submission("waiting","waiting",Some(conv))).await.unwrap();
        assert_eq!(next.queued, Some(true));
        db.seed(&store,&c,&f,&format!("UPDATE app.tasks SET status='succeeded',ended_at=created_at+1 WHERE conversation_id='{conv}'")).await;

        let mut writer = store.write(&c,&f).await.unwrap();
        writer.send_chat(submission("held","held",Some(&one.conversation_id)),&Local).await.unwrap();
        let mut other = store.write(&c,&f).await.unwrap();
        other.mark_read("b",Some(conv),MAX_SEQ).await.unwrap();
        other.mark_read("b",Some(conv),1).await.unwrap();
        assert!(other.drain_chat(&Local).await.unwrap());
        other.stop_chat("b",Some(conv),Some(&next.message_id),&Local).await.unwrap();
        other.commit().await.unwrap();
        let before: (i64,i64,String) = sqlx::query_as(
            "SELECT p.read_seq,i.next_seq,t.status FROM app.agent_topics p
             JOIN app.inbox i ON i.bot_id=p.bot_id
             JOIN app.agent_topic_inputs q ON p.conversation_id=q.conversation_id
             JOIN app.tasks t ON t.id=q.task_id WHERE q.message_id=$1")
            .bind(&next.message_id).fetch_one(&db.admin).await.unwrap();
        assert_eq!(before,(3,4,"cancelling".into()));
        writer.commit().await.unwrap();
        let seq: Vec<i64> = sqlx::query_scalar("SELECT seq FROM app.message ORDER BY seq")
            .fetch_all(&db.admin).await.unwrap();
        assert_eq!(seq, [1,2,3,4]);
    }).await;
}

#[tokio::test]
async fn simultaneous_first_turns_share_one_binding_and_preserve_input_order() {
    isolated(|db| async move {
        let (store,c,f)=setup(&db).await;
        let mut init=store.write(&c,&f).await.unwrap();
        init.authorize_inbox("b").await.unwrap();
        init.commit().await.unwrap();
        let mut a=store.write(&c,&f).await.unwrap();
        let mut b=store.write(&c,&f).await.unwrap();
        let first=a.send_chat(submission("a","first",None),&Local).await.unwrap();
        let (committed,second)=tokio::join!(async {
            tokio::time::sleep(Duration::from_millis(40)).await;
            a.commit().await
        },b.send_chat(submission("b","second",None),&Local));
        committed.unwrap();
        let second=second.unwrap();
        assert_eq!(second.conversation_id,first.conversation_id);
        assert_eq!(second.task_id,first.task_id);
        b.commit().await.unwrap();
        let counts:(i64,i64,i64,Vec<String>)=sqlx::query_as(
            "SELECT (SELECT count(*) FROM app.conversations),(SELECT count(*) FROM app.runtime_sessions),
                    (SELECT count(*) FROM app.tasks),
                    ARRAY(SELECT client_message_id FROM app.conversation_inputs ORDER BY input_seq)")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!(counts,(1,1,1,vec!["a".into(),"b".into()]));
    }).await;
}

#[tokio::test]
async fn existing_queue_head_precedes_new_arrival_and_stop_cancels_the_tail() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let first = send(&store, &c, &f, submission("first", "first", Some("new")))
            .await
            .unwrap();
        let conv = &first.conversation_id;
        send(&store, &c, &f, submission("second", "second", Some(conv)))
            .await
            .unwrap();
        db.seed(
            &store,
            &c,
            &f,
            "UPDATE app.tasks SET status='succeeded',ended_at=created_at+1",
        )
        .await;
        let mut admission = store.write(&c, &f).await.unwrap();
        let mut stop = store.write(&c, &f).await.unwrap();
        let third = admission
            .send_chat(submission("third", "third", Some(conv)), &Local)
            .await
            .unwrap();
        assert_eq!(third.queued, Some(true));
        let (committed, stopped) = tokio::join!(
            async {
                tokio::time::sleep(Duration::from_millis(40)).await;
                admission.commit().await
            },
            stop.stop_chat("b", Some(conv), None, &Local)
        );
        committed.unwrap();
        stopped.unwrap();
        stop.commit().await.unwrap();
        let mut late = store.write(&c, &f).await.unwrap();
        assert!(
            late.accept_chat(conv, "too late", "late", "fixture", None, &Local)
                .await
                .is_err()
        );
        drop(late);
        let state: (Vec<String>, Vec<String>, i64) = sqlx::query_as(
            "SELECT ARRAY(SELECT status FROM app.agent_topic_inputs ORDER BY legacy_seq),
                    ARRAY(SELECT status FROM app.tasks ORDER BY legacy_seq),
                    (SELECT next_input_seq FROM app.conversations)",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            state,
            (
                vec!["accepted".into(), "accepted".into(), "cancelled".into()],
                vec!["succeeded".into(), "cancelling".into()],
                3
            )
        );
        let replay = send(&store, &c, &f, submission("third", "third", Some(conv)))
            .await
            .unwrap();
        assert_eq!(replay.queued, Some(false));
        assert_eq!(replay.task_id, None);
    })
    .await;
}

#[tokio::test]
async fn stop_all_catches_an_input_promoted_during_cancellation() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let first = send(&store, &c, &f, submission("a", "one", Some("new")))
            .await
            .unwrap();
        let conv = &first.conversation_id;
        let pending = send(&store, &c, &f, submission("b", "two", Some(conv)))
            .await
            .unwrap();
        db.seed(
            &store,
            &c,
            &f,
            "UPDATE app.tasks SET status='succeeded',ended_at=created_at+1",
        )
        .await;
        let mut claim = store.write(&c, &f).await.unwrap();
        let mut stop = store.write(&c, &f).await.unwrap();
        assert!(claim.drain_chat(&Local).await.unwrap());
        let (committed, stopped) = tokio::join!(
            async {
                tokio::time::sleep(Duration::from_millis(40)).await;
                claim.commit().await
            },
            stop.stop_chat("b", None, None, &Local)
        );
        committed.unwrap();
        stopped.unwrap();
        stop.commit().await.unwrap();
        let state: (String, String, i64) = sqlx::query_as(
            "SELECT t.status,d.status,t.run_generation FROM app.tasks t
             JOIN app.agent_topic_inputs p ON p.task_id=t.id
             JOIN app.conversation_inputs i ON i.task_id=t.id
             JOIN app.runtime_input_deliveries d ON d.input_id=i.id WHERE p.message_id=$1",
        )
        .bind(&pending.message_id)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(state, ("cancelling".into(), "discarded".into(), 1));
    })
    .await;
}

#[tokio::test]
async fn withdrawing_a_topic_includes_a_concurrent_copy_of_a_copy() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let first = send(&store, &c, &f, submission("a", "withdraw me", Some("new")))
            .await
            .unwrap();
        let forward = |message, client: &str| Selection {
            bot_id: Some("b".into()),
            target_bot_id: Some("b".into()),
            mode: "individual".into(),
            client_id: client.into(),
            message_ids: vec![message],
            ..Default::default()
        };
        let mut tx = store.write(&c, &f).await.unwrap();
        tx.message_action("forward", forward(first.message_id, "copy"), &Local)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let copy: String = sqlx::query_scalar("SELECT copy FROM app.chat_copies")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        let mut writing = store.write(&c, &f).await.unwrap();
        let mut deleting = store.write(&c, &f).await.unwrap();
        writing
            .message_action("forward", forward(copy, "second-copy"), &Local)
            .await
            .unwrap();
        let (committed, deleted) = tokio::join!(
            async {
                tokio::time::sleep(Duration::from_millis(40)).await;
                writing.commit().await
            },
            deleting.delete_topic("b", &first.conversation_id, &Local)
        );
        committed.unwrap();
        deleted.unwrap();
        deleting.commit().await.unwrap();
        let mut read = store.read(&c).await.unwrap();
        assert_eq!(
            read.search_chat("withdraw me", None, &Local).await.unwrap()["results"],
            json!([])
        );
    })
    .await;
}

#[tokio::test]
async fn concurrent_duplicate_publication_rolls_back_only_the_losing_seq() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let mut init = store.write(&c, &f).await.unwrap();
        init.authorize_inbox("b").await.unwrap();
        init.commit().await.unwrap();
        let msg = || Publication {
            bot: "b",
            role: "system",
            kind: "activity",
            content: "hello",
            source: "once",
            task: None,
            conversation: None,
            sender: None,
        };
        let mut a = store.write(&c, &f).await.unwrap();
        let mut b = store.write(&c, &f).await.unwrap();
        let first = a.publish_chat(msg()).await.unwrap();
        let (committed, again) = tokio::join!(
            async {
                tokio::time::sleep(Duration::from_millis(40)).await;
                a.commit().await
            },
            b.publish_chat(msg())
        );
        committed.unwrap();
        assert_eq!(again.unwrap(), first);
        b.commit().await.unwrap();
        let state: (i64, i64) =
            sqlx::query_as("SELECT next_seq,(SELECT count(*) FROM app.message) FROM app.inbox")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(state, (2, 1));
    })
    .await;
}

#[tokio::test]
async fn runtime_invalidations_follow_committed_steers_and_stops_only() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let mut watch = crate::domains::runtime::RuntimeWatch::new(db.wid);
        send(&store, &c, &f, submission("a", "one", None))
            .await
            .unwrap();
        let stamp = watch.snapshot().await;
        let mut tx = store.write(&c, &f).await.unwrap();
        tx.mark_read("b", None, 1).await.unwrap();
        tx.send_chat(submission("a", "one", None), &Local)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(watch.snapshot().await, stamp);
        send(&store, &c, &f, submission("steer", "two", None))
            .await
            .unwrap();
        assert!(watch.if_current(stamp, || ()).is_none());
        let stamp = watch.snapshot().await;
        let mut tx = store.write(&c, &f).await.unwrap();
        tx.stop_chat("b", None, None, &Local).await.unwrap();
        assert!(watch.if_current(stamp, || ()).is_some());
        tx.commit().await.unwrap();
        assert!(watch.if_current(stamp, || ()).is_none());
    })
    .await;
}

#[tokio::test]
async fn independent_withdrawals_advance_local_epochs_before_workspace_commits() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let one = send(&store, &c, &f, submission("one", "one", Some("new")))
            .await
            .unwrap();
        let two = send(&store, &c, &f, submission("two", "two", Some("new")))
            .await
            .unwrap();
        let initial: i64 = sqlx::query_scalar("SELECT privacy_epoch FROM app.sync_head")
            .fetch_one(&db.admin)
            .await
            .unwrap();
        let mut a = store.write(&c, &f).await.unwrap();
        let mut b = store.write(&c, &f).await.unwrap();
        a.delete_topic("b", &one.conversation_id, &Local)
            .await
            .unwrap();
        // Neither transaction can release its changes yet. An inbox or
        // premature sync_head dependency would hit the ordinary timeout.
        b.delete_topic("b", &two.conversation_id, &Local)
            .await
            .unwrap();
        for (tx, conv) in [
            (&mut a, &one.conversation_id),
            (&mut b, &two.conversation_id),
        ] {
            let epoch: i64 = sqlx::query_scalar(
                "SELECT privacy_epoch FROM app.session_checkpoint
                 WHERE conversation_id=$1 ORDER BY through DESC LIMIT 1",
            )
            .bind(conv)
            .fetch_one(tx.connection())
            .await
            .unwrap();
            assert_eq!(epoch, initial + 1);
        }
        let (x, y) = tokio::join!(a.commit(), b.commit());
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
        assert_eq!(epochs, [initial + 1, initial + 1]);
        assert_eq!(head, initial + 2);
    })
    .await;
}

#[tokio::test]
async fn withdrawal_reloads_a_pending_input_that_won_its_claim() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let first = send(&store, &c, &f, submission("first", "keep", Some("new")))
            .await
            .unwrap();
        let waiting = send(
            &store,
            &c,
            &f,
            submission("pending", "withdraw", Some(&first.conversation_id)),
        )
        .await
        .unwrap();
        db.seed(
            &store,
            &c,
            &f,
            "UPDATE app.tasks SET status='succeeded', ended_at=created_at+1",
        )
        .await;
        let mut claim = store.write(&c, &f).await.unwrap();
        assert!(claim.drain_chat(&Local).await.unwrap());
        let mut withdraw = store.write(&c, &f).await.unwrap();
        let (committed, withdrawn) = tokio::join!(
            async {
                tokio::time::sleep(Duration::from_millis(40)).await;
                claim.commit().await
            },
            withdraw.forget_chat(
                "b",
                &[],
                &[],
                std::slice::from_ref(&waiting.message_id),
                &Local
            )
        );
        committed.unwrap();
        assert!(withdrawn.unwrap().is_some());
        withdraw.commit().await.unwrap();
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.agent_topic_inputs p
               JOIN app.tasks t ON t.id=p.task_id
               JOIN app.memory_forgotten_tasks f ON f.task_id=t.id
               JOIN app.conversation_inputs i ON i.task_id=t.id
               JOIN app.runtime_input_deliveries d ON d.input_id=i.id
               WHERE p.message_id=$1 AND t.status='cancelling' AND d.status='discarded'
                 AND i.content_json='{}' AND t.objective='[已遗忘]')
             AND NOT EXISTS(SELECT FROM app.memory_forgotten_tasks WHERE task_id=$2)",
        )
        .bind(&waiting.message_id)
        .bind(&first.task_id)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(ok);
    })
    .await;
}

#[tokio::test]
async fn legacy_root_without_a_conversation_catches_a_new_copy_generation() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        db.seed(&store, &c, &f,
            "INSERT INTO app.inbox(wid,bot_id,owner_id,next_seq) VALUES(app.current_wid(),'b','fixture',4);
             INSERT INTO app.message(wid,id,bot_id,owner_id,seq,role,kind,content,source_key,created_ms)
               SELECT app.current_wid(), 'm'||n, 'b', 'fixture', n, 'user','message','legacy secret','legacy:'||n,1
               FROM generate_series(1,3) n;
             INSERT INTO app.chat_copies(wid,original,copy)
               VALUES(app.current_wid(),'m1','m2'),(app.current_wid(),'m2','m3')"
        ).await;
        let mut forward = store.write(&c, &f).await.unwrap();
        forward.message_action("forward", Selection {
            bot_id: Some("b".into()),
            target_bot_id: Some("b".into()),
            client_id: "copy-again".into(),
            mode: "individual".into(),
            message_ids: vec!["m3".into()],
            ..Default::default()
        }, &Local).await.unwrap();
        let mut withdraw = store.write(&c, &f).await.unwrap();
        let originals = ["m1".to_owned()];
        let (committed, withdrawn) = tokio::join!(
            async {
                tokio::time::sleep(Duration::from_millis(40)).await;
                forward.commit().await
            },
            withdraw.revoke_chat("b", &originals, true, &Local)
        );
        committed.unwrap();
        assert!(withdrawn.unwrap()["jobId"].is_string());
        withdraw.commit().await.unwrap();
        let state: (i64,i64,i64) = sqlx::query_as(
            "SELECT count(*), count(*) FILTER(WHERE content='[已遗忘]'), (SELECT count(*) FROM app.conversations)
             FROM app.message"
        ).fetch_one(&db.admin).await.unwrap();
        assert_eq!(state,(4,4,0));
    }).await;
}

#[tokio::test]
async fn task_only_publication_cannot_escape_a_concurrent_forget() {
    isolated(|db| async move {
        let (store, c, f) = setup(&db).await;
        let sent = send(&store, &c, &f, submission("first", "private", Some("new")))
            .await
            .unwrap();
        let task = sent.task_id.unwrap();
        db.seed(
            &store,
            &c,
            &f,
            "UPDATE app.tasks SET status='succeeded',ended_at=created_at+1",
        )
        .await;
        let report = |source| Publication {
            bot: "b",
            role: "assistant",
            kind: "result",
            content: "private",
            source,
            task: Some(&task),
            conversation: None,
            sender: None,
        };
        let mut publish = store.write(&c, &f).await.unwrap();
        publish.publish_chat(report("before")).await.unwrap();
        let mut withdraw = store.write(&c, &f).await.unwrap();
        let (committed, withdrawn) = tokio::join!(
            async {
                tokio::time::sleep(Duration::from_millis(40)).await;
                publish.commit().await
            },
            withdraw.forget_chat("b", std::slice::from_ref(&task), &[], &[], &Local)
        );
        committed.unwrap();
        assert!(withdrawn.unwrap().is_some());
        withdraw.commit().await.unwrap();
        let mut tx = store.write(&c, &f).await.unwrap();
        assert_eq!(
            tx.publish_chat(report("after")).await,
            Err(CoreError::StaleFence)
        );
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT count(*),count(*) FILTER(WHERE content='[已遗忘]') FROM app.message",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert_eq!(counts, (2, 2));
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

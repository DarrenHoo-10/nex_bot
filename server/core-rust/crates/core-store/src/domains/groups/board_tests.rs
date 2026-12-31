use super::{review_tests::setup, *};
use core_domain::domains::board::BoardScope;

const TICKETS: &str = "
INSERT INTO app.group_works(wid,group_id,id,source_seq,updated_at)
    SELECT wid,group_id,root_id,seq,created_at FROM app.group_messages WHERE wid=app.current_wid() AND id='old';
INSERT INTO app.group_work_roots(wid,group_id,root_id,work_id,source_seq)
    SELECT wid,group_id,root_id,root_id,seq FROM app.group_messages WHERE wid=app.current_wid() AND id='old';
INSERT INTO app.group_task_origins VALUES(app.current_wid(),'t','root','one',1);
INSERT INTO app.group_deliveries(wid,id,group_id,root_id,message_id,bot_id,stage,status,detail,task_id,external_unread,attempt)
VALUES(app.current_wid(),'native','one','root','old','b','reply','running','','t',0,0),
      (app.current_wid(),'imported','one','root','old','d','reply','running','',
       'ext:'||floor(extract(epoch FROM clock_timestamp())*1000)::bigint||':imported',1,0);";

fn tool(name: &str) -> Value {
    json!({"task_id":"t","id":name,"bot_id":"b","tool_name":name})
}

#[tokio::test]
async fn discussion_boards_are_read_only_and_stopped_work_is_inaccessible() {
    isolated(|db| async move {
        let (store, ctx, fence) = setup(&db).await;
        db.seed(&store, &ctx, &fence, TICKETS).await;
        db.seed(&store, &ctx, &fence,
            "UPDATE app.group_messages SET route='discuss' WHERE wid=app.current_wid() AND id='old'").await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[3; 32], None).expect("key");
        let svc = Services { port: &p, key: &key };
        let work = json!({"groupId":"one","scope":"work","workId":"root"});
        let post = json!({"groupId":"one","action":"post","kind":"finding","summary":"no","clientId":"no"});
        let mut tx = store.write(&ctx, &fence).await.expect("tx");
        tx.group_tool(&svc, &tool("group.board.read"), &work, "owner").await.expect("read");
        assert_eq!(tx.group_tool(&svc, &tool("group.board.write"), &post, "owner").await,
                   Err(invalid(DISCUSSION)));
        tx.commit().await.expect("commit");

        let bot = principal(db.wid, Principal::ExternalBot("d".into()), false).await.expect("bot");
        let mut tx = store.write(&bot, &fence).await.expect("external");
        tx.group_external(&svc, "d", "one", "board/list", &work).await.expect("read");
        assert_eq!(tx.group_external(&svc, "d", "one", "board/write", &post).await,
                   Err(invalid(DISCUSSION)));
        p.boundary.store(i64::MAX, Ordering::Relaxed);
        assert!(tx.group_external(&svc, "d", "one", "board/list", &work).await.is_err());
        p.boundary.store(0, Ordering::Relaxed);
        tx.commit().await.expect("commit");

        db.seed(&store, &ctx, &fence,
            "UPDATE app.group_roots SET stopped=1 WHERE wid=app.current_wid() AND id='root'").await;
        let mut tx = store.write(&bot, &fence).await.expect("external");
        assert!(tx.group_external(&svc, "d", "one", "board/list", &work).await.is_err());
        assert!(tx.group_external(&svc, "d", "one", "board/write", &post).await.is_err());
    }).await;
}

#[tokio::test]
async fn imported_lead_can_decide_and_leaving_releases_claims() {
    isolated(|db| async move {
        let (store, ctx, fence) = setup(&db).await;
        db.seed(&store, &ctx, &fence, TICKETS).await;
        db.seed(&store, &ctx, &fence,
            "UPDATE app.native_groups SET lead_bot_id='d' WHERE wid=app.current_wid() AND id='one'").await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[4; 32], None).expect("key");
        let svc = Services { port: &p, key: &key };
        let post = json!({"clientId":"decision","groupId":"one","action":"post","kind":"decision",
                          "summary":"chosen","leadId":"b"});
        let mut tx = store.write(&ctx, &fence).await.expect("tx");
        assert!(tx.group_tool(&svc, &tool("group.board.write"), &post, "owner").await.is_err());
        let task = tx.group_command(&svc, "board/write",
            &json!({"groupId":"one","action":"post","clientId":"task","kind":"task","summary":"owner task"}))
            .await.expect("task");
        tx.group_command(&svc, "send",
            &json!({"groupId":"one","clientId":"next","mentions":["d"],"content":"another turn"}))
            .await.expect("second turn");
        tx.drain_groups(&svc, false).await.expect("deliver");
        tx.commit().await.expect("commit");

        let bot = principal(db.wid, Principal::ExternalBot("d".into()), false).await.expect("bot");
        let mut tx = store.write(&bot, &fence).await.expect("external");
        // Two live deliveries must not silently attach a post to the wrong source.
        assert!(tx.group_external(&svc, "d", "one", "board/write", &post).await.is_err());
        let mut post = post;
        post["deliveryId"] = json!("imported");
        let decision = tx.group_external(&svc, "d", "one", "board/write", &post).await.expect("lead");
        assert_eq!(decision["entry"]["authorId"], "d");
        let claim = json!({"clientId":"claim","deliveryId":"imported","action":"claim",
                           "entryId":task["entry"]["id"],"expectedVersion":task["entry"]["version"]});
        let claimed = tx.group_external(&svc, "d", "one", "board/write", &claim).await.expect("claim");
        assert_eq!(claimed["entry"]["assigneeId"], "d");
        tx.commit().await.expect("commit");

        let mut tx = store.write(&ctx, &fence).await.expect("tx");
        tx.group_command(&svc, "update", &json!({"groupId":"one","version":1,"clientId":"leave","memberIds":["b","c"]}))
            .await.expect("leave");
        tx.commit().await.expect("commit");
        let mut read = store.read(&ctx).await.expect("read");
        let delta = read.group_query(&p, None, "board/list", &json!({"groupId":"one","afterSeq":claimed["boardSeq"]}))
            .await.expect("delta");
        assert_eq!(delta["entries"][0]["id"], task["entry"]["id"]);
        assert_eq!(delta["entries"][0]["status"], "open");
        drop(read);
        let mut tx = store.write(&bot, &fence).await.expect("external");
        assert!(tx.group_external(&svc, "d", "one", "board/list", &json!({})).await.is_err());
    }).await;
}

#[tokio::test]
async fn board_owner_scopes_and_receipts() {
    isolated(|db| async move {
        let (store, ctx, fence) = setup(&db).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[1; 32], None).expect("key");
        let svc = Services {
            port: &p,
            key: &key,
        };
        let mut tx = store.write(&ctx, &fence).await.expect("tx");
        let post = json!({"groupId":"one","clientId":"post","action":"post","kind":"task",
            "authorId":"b","summary":"group","refs":[{"kind":"message","id":"old"}]});
        let first = tx
            .group_command(&svc, "board/write", &post)
            .await
            .expect("group");
        assert_eq!(first["entry"]["authorId"], "owner");
        assert_eq!(
            tx.group_command(&svc, "board/write", &post)
                .await
                .expect("retry"),
            first
        );
        tx.ensure_work("one", "root", 100)
            .await
            .expect("register work");
        let mut work = json!({"groupId":"one","scope":"work","workId":"root","clientId":"post",
            "action":"post","kind":"decision","summary":"work"});
        tx.group_command(&svc, "board/write", &work)
            .await
            .expect("work");
        work["groupId"] = json!("two");
        assert!(tx.group_command(&svc, "board/write", &work).await.is_err());
        for reference in [
            json!({"kind":"message","id":"old"}),
            json!({"kind":"entry","id":first["entry"]["id"]}),
            json!({"kind":"url","id":"file:///private"}),
            json!({"kind":"attachment","id":"old"}),
        ] {
            let bad = json!({"groupId":"two","clientId":"bad","action":"post","kind":"finding",
                "summary":"bad ref","refs":[reference]});
            assert!(tx.group_command(&svc, "board/write", &bad).await.is_err());
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM app.group_receipts WHERE wid=$1")
            .bind(db.wid)
            .fetch_one(tx.connection())
            .await
            .expect("receipts");
        assert_eq!(count, 0);
        tx.commit().await.expect("commit");

        let mut read = store.read(&ctx).await.expect("read");
        let board = read
            .group_query(&p, None, "board/list", &json!({"groupId":"one"}))
            .await
            .expect("group");
        assert_eq!(board["entries"], json!([first["entry"]]));
        assert_eq!(board["works"].as_array().unwrap().len(), 1);
        assert_eq!(board["works"][0]["id"], "root");
        assert_eq!(board["works"][0]["title"], "ask");
        assert!(
            read.group_query(&p, None, "board/list", &work)
                .await
                .is_err()
        );
        work["groupId"] = json!("one");
        let work_board = read
            .group_query(&p, None, "board/list", &work)
            .await
            .expect("work");
        assert_eq!(work_board["entries"][0]["summary"], "work");
        assert!(work_board.get("works").is_none());
        drop(read);

        let mut tx = store.write(&ctx, &fence).await.expect("tx");
        tx.group_command(
            &svc,
            "delete",
            &json!({"groupId":"one","version":1,"clientId":"delete"}),
        )
        .await
        .expect("delete");
        tx.commit().await.expect("commit");
        let mut read = store.read(&ctx).await.expect("read");
        for scope in [
            BoardScope::Group("one".into()),
            BoardScope::Work {
                group_id: "one".into(),
                work_id: "root".into(),
            },
        ] {
            assert_eq!(
                read.board_list(&scope, &json!({})).await.expect("purged")["entries"],
                json!([])
            );
        }
    })
    .await;
}

#[tokio::test]
async fn native_and_imported_board_use_the_live_turn_and_same_material() {
    isolated(|db| async move {
        let (store, ctx, fence) = setup(&db).await;
        db.seed(&store, &ctx, &fence, TICKETS).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[2; 32], None).expect("key");
        let svc = Services {
            port: &p,
            key: &key,
        };
        let mut tx = store.write(&ctx, &fence).await.expect("owner");
        let call = tool("group.board.write");
        let native = json!({"groupId":"one","action":"post","kind":"decision",
            "summary":"native note","sourceMessageId":"forged","actor":"owner"});
        let result = tx
            .group_tool(&svc, &call, &native, "owner")
            .await
            .expect("lead");
        assert_eq!(result["entry"]["authorId"], "b");
        for args in [
            json!({"groupId":"two"}),
            json!({"groupId":"one","scope":"work","workId":"other"}),
            json!({"groupId":"one","scope":"team"}),
        ] {
            assert!(
                tx.group_tool(&svc, &tool("group.board.read"), &args, "owner")
                    .await
                    .is_err()
            );
        }
        tx.commit().await.expect("commit");

        let bot = principal(db.wid, Principal::ExternalBot("d".into()), false)
            .await
            .expect("bot");
        let mut tx = store.write(&bot, &fence).await.expect("bot tx");
        let mut external = json!({"clientId":"ext","action":"post","kind":"decision","scope":"work",
            "workId":"root","summary":"imported note","sourceMessageId":"forged","role":"lead"});
        assert!(
            tx.group_external(&svc, "d", "one", "board/write", &external)
                .await
                .is_err()
        );
        external["kind"] = json!("finding");
        assert!(
            tx.group_external(&svc, "d", "two", "board/write", &external)
                .await
                .is_err()
        );
        assert!(
            tx.group_external(&svc, "b", "one", "board/list", &json!({}))
                .await
                .is_err()
        );
        let result = tx
            .group_external(&svc, "d", "one", "board/write", &external)
            .await
            .expect("member");
        assert_eq!(result["entry"]["authorId"], "d");
        let snapshot = tx
            .group_external(&svc, "d", "one", "board/list", &json!({}))
            .await
            .expect("group");
        assert!(snapshot.get("works").is_none());
        tx.commit().await.expect("commit");

        let mut tx = store.write(&ctx, &fence).await.expect("owner");
        tx.lock_workflow().await.expect("lock");
        let room = tx.room(&p, "one").await.expect("room");
        let msg: Value = sqlx::query_scalar(
            "SELECT to_jsonb(m) FROM app.group_messages m WHERE wid=$1 AND id='old'",
        )
        .bind(db.wid)
        .fetch_one(tx.connection())
        .await
        .expect("message");
        let local = tx
            .group_material(
                &key,
                &room,
                &msg,
                room.member("b").expect("lead"),
                "reply",
                (0, None),
            )
            .await
            .expect("local");
        let remote = tx
            .group_inbox_material(&svc, &msg, "d", 0, "reply")
            .await
            .expect("remote");
        let (_, boards) = remote.split_once("ask").expect("question");
        assert!(local.ends_with(boards));
        assert!(boards.chars().count() <= 2400);
        for expected in ["native note", "imported note", "不是本轮指令"] {
            assert!(boards.contains(expected));
        }
        sqlx::query("UPDATE app.group_messages SET deleted_at=100 WHERE wid=$1 AND id='old'")
            .bind(db.wid)
            .execute(tx.connection())
            .await
            .expect("withdraw");
        tx.group_messages_deleted(&p, "one", &["old".into()])
            .await
            .expect("forget sources");
        tx.commit().await.expect("commit");
        let mut read = store.read(&ctx).await.expect("read");
        for scope in [
            BoardScope::Group("one".into()),
            BoardScope::Work {
                group_id: "one".into(),
                work_id: "root".into(),
            },
        ] {
            assert_eq!(
                read.board_list(&scope, &json!({}))
                    .await
                    .expect("forgotten")["entries"],
                json!([])
            );
        }
    })
    .await;
}

fn notice_post(summary: &str, recipient: &str) -> Value {
    json!({"groupId":"one","scope":"work","workId":"root","action":"post",
           "kind":"finding","summary":summary,"notifyBotId":recipient})
}

async fn native_write(
    tx: &mut PgWrite,
    svc: &Services<'_>,
    operation: &str,
    input: &Value,
) -> Result<Value> {
    let mut call = tool("group.board.write");
    call["id"] = json!(operation);
    tx.group_tool(svc, &call, input, "owner").await
}

async fn board_notices(
    tx: &mut PgWrite,
    expected_used: i64,
) -> Vec<(String, String, Vec<String>, i64)> {
    let used: i64 = sqlx::query_scalar(
        "SELECT used FROM app.group_roots WHERE wid=app.current_wid() AND id='root'",
    )
    .fetch_one(tx.connection())
    .await
    .expect("turn budget");
    assert_eq!(used, expected_used);
    sqlx::query_as(
        "SELECT bot_id,status,board_entry_ids,board_ready_at FROM app.group_deliveries
         WHERE wid=app.current_wid() AND group_id='one' AND root_id='root'
           AND message_id='old' AND stage='board' ORDER BY bot_id",
    )
    .fetch_all(tx.connection())
    .await
    .expect("board queue")
}

#[tokio::test]
async fn work_notices_merge_distinct_entries_without_recharging_or_extending_the_window() {
    async fn scenario(db: Database) {
        let (store, ctx, fence) = setup(&db).await;
        db.seed(&store, &ctx, &fence, TICKETS).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[5; 32], None).unwrap();
        let svc = Services {
            port: &p,
            key: &key,
        };
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let plain = json!({"groupId":"one","scope":"work","workId":"root",
                           "action":"post","kind":"finding","summary":"draft"});
        let first = native_write(&mut tx, &svc, "plain", &plain).await.unwrap();
        assert!(board_notices(&mut tx, 0).await.is_empty());

        let id = first["entry"]["id"].as_str().unwrap().to_owned();
        let update = json!({"groupId":"one","scope":"work","workId":"root","action":"update",
            "entryId":id,"expectedVersion":first["entry"]["version"],"summary":"checked","notifyBotId":"c"});
        let before = tx.group_lock().await.unwrap();
        let edit = native_write(&mut tx, &svc, "edit", &update).await.unwrap();
        let queued = board_notices(&mut tx, 1).await;
        assert_eq!(queued.len(), 1);
        let ready = queued[0].3;
        assert!(ready > before);
        assert_eq!(
            queued[0],
            ("c".into(), "queued".into(), vec![id.clone()], ready)
        );
        tx.commit().await.unwrap();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        native_write(&mut tx, &svc, "edit", &update)
            .await
            .expect("retry");
        let mut redirected = update.clone();
        redirected["notifyBotId"] = json!("d");
        assert!(
            native_write(&mut tx, &svc, "edit", &redirected)
                .await
                .is_err()
        );
        assert_eq!(board_notices(&mut tx, 1).await, queued);

        let mut last = Vec::new();
        for op in ["second", "third", "fourth"] {
            let result = native_write(&mut tx, &svc, op, &notice_post(op, "c"))
                .await
                .unwrap();
            last.push(result["entry"]["id"].as_str().unwrap().to_owned());
        }
        // Closing the first entry moves its ID to the end without duplicating it.
        let resolve = json!({"groupId":"one","scope":"work","workId":"root","action":"resolve",
            "entryId":id,"expectedVersion":edit["entry"]["version"],"notifyBotId":"c"});
        native_write(&mut tx, &svc, "resolve", &resolve)
            .await
            .unwrap();
        last.push(id);
        assert_eq!(board_notices(&mut tx, 1).await[0].2, last);
        let fifth = native_write(&mut tx, &svc, "fifth", &notice_post("fifth", "c"))
            .await
            .unwrap();
        last.push(fifth["entry"]["id"].as_str().unwrap().to_owned());
        // The initial "second" entry is outside the newest four. Retrying
        // its receipt must not displace another entry from the notice.
        let sixth = native_write(&mut tx, &svc, "sixth", &notice_post("sixth", "c"))
            .await
            .unwrap();
        last.push(sixth["entry"]["id"].as_str().unwrap().to_owned());
        native_write(&mut tx, &svc, "second", &notice_post("second", "c"))
            .await
            .unwrap();
        let other = native_write(&mut tx, &svc, "other", &notice_post("other", "d"))
            .await
            .unwrap();
        let rows = board_notices(&mut tx, 2).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0],
            ("c".into(), "queued".into(), last[2..].to_vec(), ready)
        );
        assert_eq!(rows[1].0, "d");
        assert_eq!(rows[1].1, "queued");
        assert_eq!(rows[1].2, [other["entry"]["id"].as_str().unwrap()]);

        sqlx::query(
            "UPDATE app.group_deliveries SET status='done' WHERE wid=app.current_wid()
                     AND group_id='one' AND root_id='root' AND stage='board' AND bot_id='c'",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        native_write(&mut tx, &svc, "later", &notice_post("later", "c"))
            .await
            .unwrap();
        let rows = board_notices(&mut tx, 2).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].1, "done");
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn board_notices_wait_for_busy_native_and_imported_members() {
    async fn scenario(db: Database) {
        let (store, ctx, fence) = setup(&db).await;
        db.seed(&store, &ctx, &fence, TICKETS).await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[6; 32], None).unwrap();
        let svc = Services {
            port: &p,
            key: &key,
        };
        let bot = principal(db.wid, Principal::ExternalBot("d".into()), false)
            .await
            .unwrap();
        let mut tx = store.write(&bot, &fence).await.unwrap();
        let mut post = notice_post("review ready", "b");
        post["clientId"] = json!("imported-post");
        post["deliveryId"] = json!("imported");
        let result = tx
            .group_external(&svc, "d", "one", "board/write", &post)
            .await
            .unwrap();
        tx.group_external(&svc, "d", "one", "board/write", &post)
            .await
            .expect("retry");
        tx.commit().await.unwrap();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let reverse = native_write(&mut tx, &svc, "reverse", &notice_post("reviewed", "d"))
            .await
            .unwrap();
        // Make both notices due without sleeping. Both original replies are still running.
        sqlx::query(
            "UPDATE app.group_deliveries SET board_ready_at=1
                     WHERE wid=app.current_wid() AND stage='board' AND root_id='root'",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        tx.drain_groups(&svc, false).await.unwrap();
        let id = result["entry"]["id"].as_str().unwrap().to_owned();
        let reverse_id = reverse["entry"]["id"].as_str().unwrap().to_owned();
        assert_eq!(
            board_notices(&mut tx, 2).await,
            [
                ("b".to_owned(), "queued".to_owned(), vec![id], 1_i64),
                ("d".to_owned(), "queued".to_owned(), vec![reverse_id], 1_i64),
            ]
        );
        assert_eq!(p.starts.load(Ordering::Relaxed), 0);
        let running: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM app.group_deliveries d JOIN app.tasks t
             ON (t.wid,t.id,t.bot_id)=(d.wid,d.task_id,d.bot_id)
             WHERE d.wid=app.current_wid() AND d.id='native' AND d.status='running'
               AND t.id='t' AND t.status='running' AND t.ended_at IS NULL)
             AND EXISTS(SELECT FROM app.group_deliveries WHERE wid=app.current_wid()
                        AND id='imported' AND status='running' AND task_id LIKE 'ext:%')",
        )
        .fetch_one(tx.connection())
        .await
        .unwrap();
        assert!(running);
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn imported_notice_has_no_durable_preview_and_can_finish_silently() {
    isolated(|db| async move {
        let (store,ctx,fence)=setup(&db).await;
        db.seed(&store,&ctx,&fence,TICKETS).await;
        let p=Adapter::default();
        let key=VaultKey::from_root(&[7;32],None).unwrap();
        let svc=Services{port:&p,key:&key};
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        native_write(&mut tx,&svc,"notice",&notice_post("private board content","d")).await.unwrap();
        sqlx::query("UPDATE app.group_deliveries SET status='done' WHERE wid=app.current_wid() AND id='imported'")
            .execute(tx.connection()).await.unwrap();
        sqlx::query("UPDATE app.group_deliveries SET board_ready_at=1 WHERE wid=app.current_wid() AND stage='board'")
            .execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.drain_groups(&svc,false).await.unwrap();
        let id:String=sqlx::query_scalar("SELECT id FROM app.group_deliveries WHERE wid=app.current_wid() AND stage='board' AND status='running'")
            .fetch_one(tx.connection()).await.unwrap();
        let effect=EffectKey::new("groups.external",&format!("{id}:0"),"d",0).unwrap();
        let preview=tx.external_group_material(&svc,&id,&effect).await.unwrap();
        assert!(!preview.contains("private board content"));
        assert!(tx.notice_material("one","root","d").await.unwrap().contains("private board content"));
        sqlx::query("UPDATE app.group_deliveries SET external_unread=0,board_read_at=1 WHERE wid=app.current_wid() AND stage='board'")
            .execute(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx=store.write(&ctx,&fence).await.unwrap();
        tx.drain_groups(&svc,false).await.unwrap();
        assert_eq!(board_notices(&mut tx,1).await[0].1,"done");
    }).await;
}

#[tokio::test]
async fn board_notices_require_another_member_and_cannot_chain() {
    async fn scenario(db: Database) {
        let (store, ctx, fence) = setup(&db).await;
        db.seed(&store, &ctx, &fence, TICKETS).await;
        db.seed(
            &store,
            &ctx,
            &fence,
            "
            INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status)
            VALUES(app.current_wid(),'outside','personal','local-owner','active');
            INSERT INTO app.group_members(wid,group_id,bot_id,position,manager)
            VALUES(app.current_wid(),'two','outside',4,0);
        ",
        )
        .await;
        let p = Adapter::default();
        let key = VaultKey::from_root(&[7; 32], None).unwrap();
        let svc = Services {
            port: &p,
            key: &key,
        };
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let group = json!({"groupId":"one","scope":"group","action":"post","kind":"finding",
                           "summary":"group only","notifyBotId":"c"});
        for (op, input) in [
            ("self", notice_post("self", "b")),
            ("outside", notice_post("outside", "outside")),
            ("group", group),
        ] {
            assert!(
                native_write(&mut tx, &svc, op, &input).await.is_err(),
                "{op}"
            );
        }
        assert!(board_notices(&mut tx, 0).await.is_empty());
        native_write(&mut tx, &svc, "notify", &notice_post("ready", "c"))
            .await
            .unwrap();
        // Drive the queue on either side of the deadline without a wall-clock race.
        sqlx::query(
            "UPDATE app.group_deliveries SET board_ready_at=9223372036854775807
                     WHERE wid=app.current_wid() AND stage='board' AND bot_id='c'",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.drain_groups(&svc, false).await.unwrap();
        assert_eq!(p.starts.load(Ordering::Relaxed), 0);
        assert_eq!(board_notices(&mut tx, 1).await[0].1, "queued");
        sqlx::query(
            "UPDATE app.group_deliveries SET board_ready_at=1
                     WHERE wid=app.current_wid() AND stage='board' AND bot_id='c'",
        )
        .execute(tx.connection())
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.drain_groups(&svc, false).await.unwrap();
        assert_eq!(p.starts.load(Ordering::Relaxed), 1);
        let task: String = sqlx::query_scalar(
            "SELECT task_id FROM app.group_deliveries WHERE wid=app.current_wid() AND group_id='one'
               AND root_id='root' AND stage='board' AND bot_id='c' AND status='running'",
        ).fetch_one(tx.connection()).await.unwrap();
        tx.commit().await.unwrap();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let mut call =
            json!({"task_id":task,"bot_id":"c","tool_name":"group.board.write","id":"forward"});
        let forward = notice_post("forward", "b");
        assert!(tx.group_tool(&svc, &call, &forward, "owner").await.is_err());
        call["id"] = json!("ordinary");
        let ordinary = json!({"groupId":"one","scope":"work","workId":"root","action":"post",
                              "kind":"finding","summary":"acknowledged"});
        tx.group_tool(&svc, &call, &ordinary, "owner")
            .await
            .expect("write without forwarding");
        assert_eq!(board_notices(&mut tx, 1).await.len(), 1);
        tx.commit().await.unwrap();
    }
    isolated(scenario).await;
}

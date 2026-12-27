use super::*;

fn reset(epoch: i64, compact: bool) -> Value {
    let mut frame = json!({"type":"cli.items","epoch":epoch,"reset":true,
        "items":[{"id":"seed","turnId":"first","seq":1,"ts":1,"kind":"assistant","text":"previous"}]});
    if compact {
        frame["view"] = json!("conversation");
    }
    frame
}

fn batch(part: usize, epoch: i64) -> Value {
    let items=(0..200).map(|i| {
        let n=part*200+i;
        json!({"id":n.to_string(),"turnId":part.to_string(),"seq":n+1,"ts":n,"kind":"assistant","text":"synthetic"})
    }).collect::<Vec<_>>();
    json!({"type":"cli.items","view":"conversation","epoch":epoch,"reset":part==0,"continues":part<99,"items":items})
}

#[tokio::test]
async fn restart_uses_the_highest_visible_epoch_in_both_directions() {
    async fn run(db: Database, raw_ahead: bool) {
        let (h, old) = linked(&db).await;
        let ctx = &h.0.job;
        let store = &h.0.store;
        assert_eq!(
            store
                .read(ctx)
                .await
                .unwrap()
                .cli_history_epoch(KEY)
                .await
                .unwrap(),
            None
        );
        history(&h, old, reset(1, false)).await;
        history(&h, old, reset(1, true)).await;
        history(&h, old, reset(2, !raw_ahead)).await;
        let fence = ctx.claim(store, &call()).await.unwrap();
        if !raw_ahead {
            // Reproduce an older raw cache alongside an imported conversation.
            let body =
                h.0.cipher
                    .encrypt_json(&reset(1, false)["items"][0])
                    .unwrap();
            db.seed(
                store,
                ctx,
                &fence,
                &format!(
                    "INSERT INTO app.cli_agent_items(wid,session_key,item_id,seq,ts,epoch,body)
                VALUES(app.current_wid(),'{KEY}','seed',1,1,1,'{body}')"
                ),
            )
            .await;
        }
        let mut parts = Fragments::default();
        let staging = if raw_ahead { 2 } else { 3 };
        for part in 0..99 {
            assert!(parts.push(batch(part, staging)).unwrap().is_none());
        }
        let frame = parts.push(batch(99, staging)).unwrap().unwrap();
        let prepared = PreparedHistory::prepare(frame, &h.0.cipher).unwrap();
        assert_eq!(prepared.batch_count(), 100);
        let mut tx = h.write(ctx, &call()).await.unwrap();
        tx.cli_connected("d", old).await.unwrap();
        assert_eq!(
            tx.cli_history_batch(KEY, &prepared, 0, None).await.unwrap(),
            Some(staging)
        );
        tx.commit().await.unwrap();
        drop(prepared);
        let mut read = store.read(ctx).await.unwrap();
        for compact in [false, true] {
            let page = read
                .cli_page(KEY, None, compact, &h.0.cipher)
                .await
                .unwrap();
            assert_eq!(page["epoch"], if compact == raw_ahead { 1 } else { 2 });
        }
        assert_eq!(read.cli_history_epoch(KEY).await.unwrap(), Some(2));
        drop(read);

        // A new device process forgets its local epoch. Restore an existing
        // watcher, then reopen the lagging view through the browser path.
        let mut link = h.links().unwrap()["d"].clone();
        h.offline("d", old);
        let socket = Uuid::new_v4();
        link.socket = socket;
        link.cap.features = Some(vec!["conversation".into()]);
        h.links().unwrap().insert("d".into(), link);
        db.seed(store,ctx,&fence,&format!("UPDATE app.devices SET connection='{socket}' WHERE wid=app.current_wid() AND id='d'")).await;
        let (out, mut ops) = mpsc::channel(8);
        h.0.test_frames.set(out).unwrap();
        h.0.streams.lock().unwrap().watchers.insert(KEY.into(), 1);
        let (incoming, rx) = mpsc::channel(1);
        drop(incoming);
        h.consume("d", socket, Round::default(), rx).await.unwrap();
        let _reconcile = ops.try_recv().unwrap();
        let (_, target, resume) = ops.try_recv().unwrap();
        assert_eq!(target, socket);
        assert_eq!(resume["op"], "watch");
        assert_eq!(resume["args"]["epochFloor"], 2);
        h.0.streams.lock().unwrap().watchers.clear();
        let subscribe = stream::subscribe_once(&h, KEY, raw_ahead);
        let device = async {
            let (_, target, op) = ops.recv().await.unwrap();
            assert_eq!(target, socket);
            assert_eq!(op["op"], "read");
            assert_eq!(op["args"]["epochFloor"], 2);
            let mut reply = json!({"type":"cli.reply","opId":op["opId"],"ok":true,
                "result":{"view":op["args"]["view"],"epoch":1,"items":[],"more":false}});
            h.receive_frame(
                "d",
                socket,
                &mut IncomingFrames::new(Round::default()),
                &mut reply,
            )
            .await
            .unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(subscribe, device)
        })
        .await
        .unwrap();
        result.unwrap();
        let (_, target, watch) = ops.try_recv().unwrap();
        assert_eq!(target, socket);
        assert_eq!(watch["op"], "watch");
        assert_eq!(
            watch["args"],
            json!({"ref":"pi:test","view":"both","epochFloor":2})
        );
        let epoch = 1.max(watch["args"]["epochFloor"].as_i64().unwrap());
        history(&h, socket, reset(epoch, false)).await;
        let (send, rx) = mpsc::channel(100);
        for part in 0..100 {
            send.try_send(batch(part, epoch)).unwrap();
        }
        drop(send);
        h.history(KEY, socket, rx, Arc::new(Semaphore::new(1)))
            .await
            .unwrap();
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.cli_current_conversation WHERE wid=$1 AND session_key=$2 AND epoch=2")
            .bind(db.wid).bind(KEY).fetch_one(&db.admin).await.unwrap();
        assert_eq!(count, 20000);
        let page = store
            .read(ctx)
            .await
            .unwrap()
            .cli_page(KEY, None, true, &h.0.cipher)
            .await
            .unwrap();
        assert_eq!(page["epoch"], 2);
        assert_eq!(
            page["items"].as_array().unwrap().last().unwrap()["id"],
            "19999"
        );
    }
    for raw_ahead in [true, false] {
        isolated(move |db| run(db, raw_ahead)).await;
    }
}

fn card() -> Value {
    json!({"type":"cli.request","ref":"pi:test","id":"card","tool":"Write","kind":"permission","summary":"test"})
}

#[tokio::test]
async fn terminal_answer_cancels_a_blocked_creation_without_stalling_device_replies() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let hooks = Arc::new(TeamFixture::default());
        h.bind_teams(hooks.clone()).unwrap();
        let mut events = h.0.events.subscribe();
        let mut frames = IncomingFrames::new(Round::default());
        let mut hold = db.admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE app.cli_agent_requests IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *hold)
            .await
            .unwrap();
        h.receive_frame("d", socket, &mut frames, &mut card())
            .await
            .unwrap();
        timeout(Duration::from_secs(3),async {
            while !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM pg_locks WHERE relation='app.cli_agent_requests'::regclass AND NOT granted AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))").fetch_one(&mut *hold).await.unwrap(){
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let mut answer = json!({"type":"cli.request.resolved","id":"card","by":"terminal"});
        timeout(
            Duration::from_millis(250),
            h.receive_frame("d", socket, &mut frames, &mut answer),
        )
        .await
        .expect("terminal answer cannot block the device reader")
        .unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        h.0.queries
            .lock()
            .unwrap()
            .insert((socket, "unrelated".into()), tx);
        let mut reply = json!({"type":"cli.reply","opId":"unrelated","ok":true,"result":{}});
        h.receive_frame("d", socket, &mut frames, &mut reply)
            .await
            .unwrap();
        assert_eq!(rx.await.unwrap()["ok"], true);
        h.receive_frame("d", socket, &mut frames, &mut card())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        hold.commit().await.unwrap();
        timeout(
            Duration::from_secs(3),
            frames.approvals.take().unwrap().finish(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(hooks.0.lock().unwrap().is_empty());
        assert!(events.try_recv().is_err());
        assert!(h.current("d", socket));
        assert!(
            !h.0.store
                .read(&h.0.job)
                .await
                .unwrap()
                .cli_has_device_request("d", "card")
                .await
                .unwrap()
        );
    }
    isolated(run).await;
}

#[tokio::test]
async fn lost_approval_commit_ack_still_broadcasts_once() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let mut frames = IncomingFrames::new(Round::default());
        let mut events = h.0.events.subscribe();
        h.0.lose_approval_ack
            .store(true, std::sync::atomic::Ordering::SeqCst);
        for _ in 0..2 {
            h.receive_frame("d", socket, &mut frames, &mut card())
                .await
                .unwrap();
        }
        frames.approvals.take().unwrap().finish().await.unwrap();
        assert!(
            !h.0.lose_approval_ack
                .load(std::sync::atomic::Ordering::SeqCst)
        );
        let event = events.try_recv().unwrap();
        assert_eq!(event["type"], "requests");
        assert_eq!(event["requests"].as_array().unwrap().len(), 1);
        assert_eq!(event["requests"][0]["id"], "card");
        assert!(events.try_recv().is_err());
        assert!(h.current("d", socket));
    }
    isolated(run).await;
}

#[tokio::test]
async fn busy_user_image_and_paste_preparation_retry_in_place_without_refresh() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let (frames, mut ops) = mpsc::channel(2);
        h.0.test_frames.set(frames).unwrap();
        h.0.streams.lock().unwrap().watchers.insert(KEY.into(), 1);
        let mut events = h.0.events.subscribe();
        let ranges = json!([{"start":0,"length":5}]);
        let layout =
            h.0.cipher
                .encrypt_json(&paste_layout("paste", &ranges).unwrap())
                .unwrap();
        let fence = h.0.job.claim(&h.0.store, &call()).await.unwrap();
        db.seed(
            &h.0.store,
            &h.0.job,
            &fence,
            &format!(
                "INSERT INTO app.cli_agent_pastes(wid,session_key,op_id,sent_at,layout)
            VALUES(app.current_wid(),'{KEY}','paste',1,'{layout}')"
            ),
        )
        .await;
        let mut img = db.admin.begin().await.unwrap();
        let mut paste = db.admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE app.cli_history_images IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *img)
            .await
            .unwrap();
        sqlx::query("LOCK TABLE app.cli_agent_pastes IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *paste)
            .await
            .unwrap();
        let locator = format!("history:1:{}", "a".repeat(64));
        let frame = json!({"type":"cli.items","view":"conversation","epoch":2,"reset":true,"items":[
            {"id":"user","turnId":"turn","kind":"user","ts":1,"seq":1,"text":"paste","images":[locator]}
        ]});
        let pressure = async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            img.commit().await.unwrap();
            tokio::time::sleep(Duration::from_secs(3)).await;
            paste.commit().await.unwrap();
        };
        tokio::join!(history(&h, socket, frame), pressure);
        assert!(ops.try_recv().is_err());
        let event = events.try_recv().unwrap();
        assert_eq!(event["items"][0]["pasteRanges"], ranges);
        assert!(
            event["items"][0]["images"][0]
                .as_str()
                .unwrap()
                .starts_with("/api/cli-agents/images/")
        );
        assert!(events.try_recv().is_err());
    }
    isolated(run).await;
}

#[tokio::test]
async fn exhausted_history_after_unsubscribe_does_not_restart_device_watch() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let (tx, mut ops) = mpsc::channel(2);
        h.0.test_frames.set(tx).unwrap();
        h.0.streams.lock().unwrap().watchers.insert(KEY.into(), 1);
        let mut hold = db.admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE app.cli_agent_conversation IN SHARE MODE")
            .execute(&mut *hold)
            .await
            .unwrap();
        let leave = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            h.unwatch(KEY);
        };
        timeout(Duration::from_secs(15), async {
            tokio::join!(history(&h, socket, reset(2, true)), leave);
        })
        .await
        .unwrap();
        hold.commit().await.unwrap();
        assert_eq!(ops.try_recv().unwrap().2["op"], "unwatch");
        assert!(ops.try_recv().is_err());
        assert!(h.current("d", socket));
    }
    isolated(run).await;
}

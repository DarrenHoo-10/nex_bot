use super::*;
use tokio::time::timeout;

const KEY: &str = "d:pi:test";

async fn reserve_change(h: &Hub, socket: Uuid, op: &str, source: &str) -> (String, Uuid, String) {
    let mut tx = h.write(&h.0.job, &call()).await.unwrap();
    let board = tx.cli_board_id(KEY).await.unwrap();
    let owner = Uuid::new_v4();
    tx.cli_own_boards(
        source,
        &[json!({"id":board,"version":1})],
        owner,
        &[source.to_string()],
    )
    .await
    .unwrap();
    let action = Operation {
        source,
        device: "d",
        actor: "owner",
        op,
        args: &json!({"ref":"pi:test","archived":true}),
        socket,
        via: None,
        timeout: 30000,
    };
    let Reservation::New(id) = tx.cli_reserve(&action, &h.0.cipher).await.unwrap() else {
        panic!()
    };
    tx.commit().await.unwrap();
    (board, owner, id)
}

async fn reconnect_missing(
    db: &Database,
    h: &Hub,
    old: Uuid,
    op: &str,
    state: Option<&str>,
    archived: Option<bool>,
    first_directory: bool,
) -> (String, String) {
    let source = if op == "stop_session" {
        "switch:lost"
    } else {
        "lifecycle:lost"
    };
    let (board, owner, id) = reserve_change(h, old, op, source).await;
    let mut tx = h.write(&h.0.job, &call()).await.unwrap();
    tx.cli_reply(
        "d",
        &json!({"opId":id,"ok":false,"error":{"code":"unknown"}}),
        &h.0.cipher,
    )
    .await
    .unwrap();
    tx.cli_end_producer(Some(owner), 0).await.unwrap();
    tx.commit().await.unwrap();
    let new = Uuid::new_v4();
    let f = h.0.job.claim(&h.0.store, &call()).await.unwrap();
    db.seed(
        &h.0.store,
        &h.0.job,
        &f,
        &format!(
            "UPDATE app.devices SET connection='{new}' WHERE wid=app.current_wid() AND id='d'"
        ),
    )
    .await;
    let mut tx = h.write(&h.0.job, &call()).await.unwrap();
    tx.cli_link("d", new).await.unwrap();
    tx.commit().await.unwrap();
    let round_id = Uuid::new_v4();
    let mut round = {
        let mut links = h.links().unwrap();
        let l = links.get_mut("d").unwrap();
        l.socket = new;
        l.round = Some(round_id);
        l.ready = false;
        Round::new(Some(round_id), &l.cap)
    };
    let page = round.page(vec![(1, id.clone())]);
    let mut frames = IncomingFrames::new(round);
    let mut missing = json!({"type":"cli.reconcile.page.done","syncRoundId":round_id,"batchId":page["batchId"],"missingOps":[{"opId":id,"reason":"missing_local_record","status":"unknown"}]});
    let mut items=state.map(|s|json!({"engine":"pi","nativeId":"test","cwd":"/tmp","configDir":"","state":s,"title":"test","lastActivityAt":2})).into_iter().collect::<Vec<_>>();
    if let Some(flag) = archived {
        items[0]["archived"] = json!(flag);
    }
    let mut full = json!({"type":"cli.sessions","seq":2,"full":true,"removes":[],"upserts":items});
    let (first, last) = if first_directory {
        (&mut full, &mut missing)
    } else {
        (&mut missing, &mut full)
    };
    h.receive_frame("d", new, &mut frames, first).await.unwrap();
    assert_eq!(rename_after_change(h).await, Err(err(CliErrorCode::Busy)));
    h.receive_frame("d", new, &mut frames, last).await.unwrap();
    (board, id)
}

#[tokio::test]
async fn missing_change_and_complete_directory_settle_only_proven_effects() {
    async fn run(
        db: Database,
        op: &str,
        state: Option<&str>,
        archived: Option<bool>,
        first_directory: bool,
        failed: bool,
    ) {
        let (h, socket) = linked(&db).await;
        let (_, id) =
            reconnect_missing(&db, &h, socket, op, state, archived, first_directory).await;
        let mut read = h.0.store.read(&h.0.job).await.unwrap();
        let status = read.cli_op_status(&id).await.unwrap();
        assert_eq!(
            status.as_deref(),
            Some(if failed { "failed" } else { "succeeded" }),
            "{op} {state:?}"
        );
        if failed {
            assert!(matches!(
                read.cli_receipt_by_op(&id, &h.0.cipher).await,
                Err(CoreError::Cli {
                    code: CliErrorCode::Busy,
                    ..
                })
            ));
        } else {
            assert!(
                read.cli_receipt_by_op(&id, &h.0.cipher)
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        drop(read);
        if failed && op == "archive" {
            let new = h.links().unwrap()["d"].socket;
            let (_, _, retry) = reserve_change(&h, new, op, "lifecycle:lost").await;
            assert_ne!(retry, id);
        } else {
            rename_after_change(&h).await.unwrap();
        }
    }
    for (op, state, archived, first, failed) in [
        ("stop_session", Some("stopped"), None, false, false),
        ("archive", Some("stopped"), Some(true), true, false),
        ("archive", None, None, false, false),
        ("archive", Some("stopped"), None, true, true),
        ("archive", Some("stopped"), Some(false), false, true),
        ("delete", None, None, false, false),
        ("stop_session", Some("running"), None, true, true),
    ] {
        isolated(move |db| run(db, op, state, archived, first, failed)).await;
    }
}

#[tokio::test]
async fn abandoned_pre_owner_guard_reaps_after_restart() {
    isolated(|db| async move {
        let (h, _) = linked(&db).await;
        let mut tx = h.write(&h.0.job, &call()).await.unwrap();
        let id = tx.cli_board_id(KEY).await.unwrap();
        tx.cli_hold_boards("switch:legacy", &[json!({"id":id,"version":1})])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = h.write(&h.0.job, &call()).await.unwrap();
        tx.cli_end_producer(None, now_ms() + 1).await.unwrap();
        tx.cli_recover(true, &h.0.cipher).await.unwrap();
        tx.commit().await.unwrap();
        rename_after_change(&h).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn ambiguous_directory_exposes_only_the_blocking_change_to_the_owner() {
    isolated(|db| async move {
        let (h, socket) = linked(&db).await;
        let (_, id) = reconnect_missing(&db, &h, socket, "stop_session", Some("idle"), None, false).await;
        let mut read = h.0.store.read(&h.0.job).await.unwrap();
        assert_eq!(
            read.cli_op_status(&id).await.unwrap().as_deref(),
            Some("unknown")
        );
        assert_eq!(
            read.cli_queue(KEY, &h.0.cipher).await.unwrap()["unresolvedChanges"][0]["opId"],
            id
        );
        assert_eq!(rename_after_change(&h).await, Err(err(CliErrorCode::Busy)));
        drop(read);
        let input=json!({"key":KEY,"closeUnknownOpId":id,"confirm":true});
        let mut job=h.write(&h.0.job,&call()).await.unwrap();
        assert_eq!(job.cli_edit("queue/resume",&input,&h.0.cipher).await,Err(CoreError::Forbidden));
        drop(job);
        let (owner,_)=core_store::test_support::workspace(db.wid,1);
        let f=owner.claim(&h.0.store,&call()).await.unwrap();
        let mut tx=h.0.store.write(&owner,&f).await.unwrap();
        let mut wrong=input.clone();
        wrong["closeUnknownOpId"]=json!("other");
        assert_eq!(tx.cli_edit("queue/resume",&wrong,&h.0.cipher).await,Err(CoreError::Conflict));
        wrong["closeUnknownOpId"]=json!(id);
        wrong["confirm"]=json!(false);
        assert_eq!(tx.cli_edit("queue/resume",&wrong,&h.0.cipher).await,Err(CoreError::Invalid));
        assert_eq!(tx.cli_edit("queue/resume",&input,&h.0.cipher).await.unwrap()["closed"],id);
        tx.commit().await.unwrap();
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM app.cli_change_closures WHERE wid=$1 AND op_id=$2 AND actor='fixture'").bind(db.wid).bind(&id).fetch_one(&db.admin).await.unwrap();
        assert_eq!(count,1);
        rename_after_change(&h).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn streaming_history_does_not_wait_for_unrelated_device_edit() {
    isolated(|db| async move {
        let (h,socket)=linked(&db).await;
        let mut blocker=db.admin.begin().await.unwrap();
        sqlx::query("SELECT FROM app.devices LIMIT 1 FOR UPDATE").fetch_one(&mut *blocker).await.unwrap();
        let mut events=h.0.events.subscribe();
        timeout(Duration::from_millis(800),history(&h,socket,json!({"type":"cli.items","epoch":1,"items":[{"id":"assistant","kind":"assistant","ts":1,"text":"partial"}]}))).await.expect("stream must not wait for a device edit");
        assert_eq!(events.try_recv().unwrap()["items"][0]["id"],"assistant");
        assert!(h.current("d",socket));
        blocker.commit().await.unwrap();
    }).await
}

#[tokio::test]
async fn image_locator_and_transcript_do_not_wait_for_unrelated_device_edit() {
    isolated(|db|async move {
        let (h,socket)=linked(&db).await;
        let mut blocker=db.admin.begin().await.unwrap();
        sqlx::query("SELECT FROM app.devices LIMIT 1 FOR UPDATE").fetch_one(&mut *blocker).await.unwrap();
        let mut events=h.0.events.subscribe();
        let locator=format!("history:1:{}","b".repeat(64));
        let item=json!({"type":"cli.items","epoch":1,"items":[{"id":"media","kind":"assistant","ts":1,"text":format!("![x]({locator})")}]});
        timeout(Duration::from_millis(800),history(&h,socket,item)).await.expect("media history must not wait for a device edit");
        let event=events.try_recv().unwrap();
        assert!(event["items"][0]["text"].as_str().unwrap().contains("/api/cli-agents/images/"));
        blocker.commit().await.unwrap();
    }).await;
}

impl crate::domains::cli_environment::Audit for Fixture {
    fn record<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'static str,
        _: &'static str,
        _: &'a str,
        _: Value,
    ) -> Pending<'a, ()> {
        unreachable!("a timed out stop must not launch a new terminal")
    }
}

#[tokio::test]
async fn terminal_stop_receipt_pressure_never_unlocks_a_sent_operation() {
    use core_domain::domains::cli_environment::sessions::{
        Sessions as TerminalSessions, TerminalRequest,
    };
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let ctx = &h.0.job;
        let key = "d:codex:n";
        h.links().unwrap().get_mut("d").unwrap().cap.features = Some(vec!["permissions".into()]);
        let mut tx = h.write(ctx, &call()).await.unwrap();
        tx.cli_directory("d",&json!({"full":false,"removes":[],"upserts":[
            {"engine":"codex","nativeId":"n","cwd":"/tmp","configDir":"","title":"terminal","state":"idle","liveIn":"desktop","lastActivityAt":2}
        ]})).await.unwrap();
        let board = tx.cli_board_id(key).await.unwrap();
        tx.commit().await.unwrap();
        let f = ctx.claim(&h.0.store, &call()).await.unwrap();
        let pending=h.0.cipher.encrypt_json(&json!({"handoffGen":"gen","startedKey":key,"launchDirty":true,"permissions":"full"})).unwrap();
        db.seed(&h.0.store,ctx,&f,&format!("UPDATE app.cli_agent_workbench SET pending_handoff_json='{pending}' WHERE wid=app.current_wid() AND id='{board}'")).await;
        let env = Environment {
            hub: h.clone(),
            audit: Arc::new(Fixture(db.wid, Default::default())),
        };
        let (sender, mut rx) = mpsc::channel(1);
        h.0.test_frames.set(sender).unwrap();
        let mut c = call();
        c.deadline = Instant::now() + Duration::from_millis(1250);
        let input = TerminalRequest {
            key,
            actor: "user",
            socket: Some(socket),
            options: json!({}),
        };
        let launch = TerminalSessions::materialize(&env, ctx, input, &c);
        let block = async {
            let (_, _, frame) = timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(frame["op"], "stop_session");
            let mut hold = db.admin.begin().await.unwrap();
            sqlx::query("LOCK TABLE app.cli_op_receipts IN ACCESS EXCLUSIVE MODE")
                .execute(&mut *hold)
                .await
                .unwrap();
            h.0.receipts.send_modify(|n| *n += 1);
            tokio::time::sleep(Duration::from_millis(500)).await;
            hold.commit().await.unwrap();
            frame["opId"].clone()
        };
        let (result, id) = tokio::join!(launch, block);
        let mut tx = h.write(ctx, &call()).await.unwrap();
        assert_eq!(
            tx.cli_op_status(id.as_str().unwrap())
                .await
                .unwrap()
                .as_deref(),
            Some("sent")
        );
        assert!(
            matches!(
                tx.cli_terminal_view(key, &h.0.cipher).await,
                Err(CoreError::Cli {
                    code: CliErrorCode::Busy,
                    ..
                })
            ),
            "premature release: {result:?}"
        );
        assert_eq!(result, Err(CoreError::UnknownEffect));
        tx.cli_reply(
            "d",
            &json!({"opId":id,"ok":true,"result":{"stopped":true}}),
            &h.0.cipher,
        )
        .await
        .unwrap();
        assert!(
            tx.cli_terminal_view(key, &h.0.cipher)
                .await
                .unwrap()
                .is_some()
        );
        assert!(rx.try_recv().is_err());
    }
    isolated(run).await;
}

#[tokio::test]
async fn full_conversation_history_persists_twenty_thousand_items_without_losing_the_lane() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        history(&h,socket,json!({"type":"cli.items","view":"conversation","epoch":1,"reset":true,"items":[{"id":"previous","turnId":"old","seq":1,"ts":1,"kind":"assistant","text":"previous"}]})).await;
        sqlx::raw_sql("CREATE FUNCTION app.block_second_history_batch() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN PERFORM pg_advisory_xact_lock(53412); RETURN NEW; END $$;
            CREATE TRIGGER block_second_batch BEFORE INSERT ON app.cli_agent_conversation
            FOR EACH ROW WHEN (NEW.item_id='200') EXECUTE FUNCTION app.block_second_history_batch()")
            .execute(&db.admin).await.unwrap();
        let mut hold = db.admin.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(53412)")
            .execute(&mut *hold)
            .await
            .unwrap();
        // The device sends the raw reset before the compact reset.
        history(&h,socket,json!({"type":"cli.items","epoch":2,"reset":true,"items":[{"id":"raw","seq":1,"ts":1,"kind":"assistant"}]})).await;
        let (send, rx) = mpsc::channel(100);
        let mut events = h.0.events.subscribe();
        for part in 0..100 {
            let rows=(0..200).map(|i| {
                let index=part*200+i;
                json!({"id":index.to_string(),"turnId":part.to_string(),"seq":index+1,"ts":index,"kind":if index==0 {"user"} else {"assistant"},"text":"synthetic"})
            }).collect::<Vec<_>>();
            send.try_send(json!({"type":"cli.items","view":"conversation","epoch":2,"reset":part==0,"continues":part!=99,"items":rows})).unwrap();
        }
        drop(send);
        let run = h.history(KEY, socket, rx, Arc::new(Semaphore::new(1)));
        let pressure = async {
            timeout(Duration::from_secs(30),async {
                while !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM pg_locks WHERE locktype='advisory' AND objid=53412 AND NOT granted AND database=(SELECT oid FROM pg_database WHERE datname=current_database()))").fetch_one(&mut *hold).await.unwrap(){
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.expect("second batch must reach PostgreSQL");
            let staged:i64=sqlx::query_scalar("SELECT count(*) FROM app.cli_agent_conversation WHERE wid=$1 AND session_key=$2 AND epoch=2")
                .bind(db.wid).bind(KEY).fetch_one(&mut *hold).await.unwrap();
            assert_eq!(staged, 200);
            tokio::time::sleep(Duration::from_secs(3)).await;
            let old =
                h.0.store
                    .read(&h.0.job)
                    .await
                    .unwrap()
                    .cli_page(KEY, None, true, &h.0.cipher)
                    .await
                    .unwrap();
            assert_eq!(old["epoch"], 1);
            assert_eq!(old["items"][0]["id"], "previous");
            hold.commit().await.unwrap();
        };
        let (result, ()) = tokio::join!(run, pressure);
        result.unwrap();
        assert_eq!(
            events.try_recv().unwrap()["items"]
                .as_array()
                .unwrap()
                .len(),
            20000
        );
        let rows:i64=sqlx::query_scalar("SELECT count(*) FROM app.cli_agent_conversation WHERE wid=$1 AND session_key=$2 AND epoch=2")
            .bind(db.wid).bind(KEY).fetch_one(&db.admin).await.unwrap();
        assert_eq!(rows, 20000);
        let current =
            h.0.store
                .read(&h.0.job)
                .await
                .unwrap()
                .cli_page(KEY, None, true, &h.0.cipher)
                .await
                .unwrap();
        assert_eq!(current["epoch"], 2);
        assert_eq!(
            current["items"].as_array().unwrap().last().unwrap()["id"],
            "19999"
        );
        assert!(events.try_recv().is_err());
        assert!(h.current("d", socket));
    }
    isolated(run).await;
}

#[tokio::test]
async fn a_busy_receipt_read_recovers_without_another_device_notification() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let (_, owner, id) = reserve_change(&h, socket, "stop_session", "switch:receipt").await;
        let mut tx = h.write(&h.0.job, &call()).await.unwrap();
        tx.cli_reply(
            "d",
            &json!({"opId":id,"ok":true,"result":{"stopped":true}}),
            &h.0.cipher,
        )
        .await
        .unwrap();
        tx.cli_end_producer(Some(owner), 0).await.unwrap();
        tx.commit().await.unwrap();
        let mut hold = db.admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE app.cli_op_receipts IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *hold)
            .await
            .unwrap();
        let wake = h.0.receipts.subscribe();
        h.0.receipts.send_modify(|n| *n += 1);
        let c = call();
        let wait = h.wait_op(&h.0.job, ("d", socket), &id, 2000, &c, wake);
        let release = async {
            tokio::time::sleep(Duration::from_millis(350)).await;
            hold.commit().await.unwrap();
        };
        let (result, ()) = tokio::join!(wait, release);
        assert_eq!(result.unwrap()["stopped"], true);
    }
    isolated(run).await;
}

#[tokio::test]
async fn approval_survives_three_seconds_of_database_pressure_exactly_once() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let mut events = h.0.events.subscribe();
        let mut frames = IncomingFrames::new(Round::default());
        let mut hold = db.admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE app.cli_agent_requests IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *hold)
            .await
            .unwrap();
        let card = json!({"type":"cli.request","ref":"pi:test","id":"permission","tool":"Write","kind":"permission","summary":"test"});
        let send = async {
            h.receive_frame("d", socket, &mut frames, &mut card.clone())
                .await
                .unwrap();
        };
        let pressure = async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            hold.commit().await.unwrap();
        };
        timeout(Duration::from_secs(10), async {
            tokio::join!(send, pressure)
        })
        .await
        .unwrap();
        let event = timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event["type"], "requests");
        assert_eq!(event["requests"].as_array().unwrap().len(), 1);
        assert_eq!(event["requests"][0]["id"], "permission");
        h.receive_frame("d", socket, &mut frames, &mut card.clone())
            .await
            .unwrap();
        frames.approvals.take().unwrap().finish().await.unwrap();
        assert!(events.try_recv().is_err());
        let cards =
            h.0.store
                .read(&h.0.job)
                .await
                .unwrap()
                .cli_requests(Some(KEY), &h.0.cipher)
                .await
                .unwrap();
        assert_eq!(cards.len(), 1);
        assert!(h.current("d", socket));
    }
    isolated(run).await;
}

#[tokio::test]
async fn exhausted_batch_retries_request_a_pinned_reset_and_reject_intervening_deltas() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        h.links().unwrap().get_mut("d").unwrap().cap.features = Some(vec!["conversation".into()]);
        h.0.streams.lock().unwrap().watchers.insert(KEY.into(), 1);
        history(&h,socket,json!({"type":"cli.items","epoch":2,"reset":true,"items":[{"id":"raw","kind":"assistant","ts":1,"seq":1}]})).await;
        let (send, rx) = mpsc::channel(4);
        let (frames, mut ops) = mpsc::channel(2);
        h.0.test_frames.set(frames).unwrap();
        let mut events = h.0.events.subscribe();
        let snapshot = |id: &str, reset: bool, epoch: i64| json!({"type":"cli.items","view":"conversation","epoch":epoch,"reset":reset,"items":[{"id":id,"turnId":"turn","seq":1,"ts":1,"kind":"assistant"}]});
        let mut hold = db.admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE app.cli_agent_conversation IN SHARE MODE")
            .execute(&mut *hold)
            .await
            .unwrap();
        send.try_send(snapshot("failed", true, 2)).unwrap();
        let run = h.history(KEY, socket, rx, Arc::new(Semaphore::new(1)));
        let device = async {
            let (d, target, op) = timeout(Duration::from_secs(15), ops.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!((d.as_str(), target), ("d", socket));
            assert_eq!(op["op"], "watch");
            assert_eq!(
                op["args"],
                json!({"ref":"pi:test","view":"both","epochFloor":2})
            );
            hold.commit().await.unwrap();
            send.try_send(snapshot("stale", true, 1)).unwrap();
            send.try_send(snapshot("delta", false, 2)).unwrap();
            send.try_send(snapshot("recovered", true, 2)).unwrap();
            drop(send);
        };
        let (result, ()) = tokio::join!(run, device);
        result.unwrap();
        assert_eq!(events.try_recv().unwrap()["items"][0]["id"], "recovered");
        assert!(events.try_recv().is_err());
        assert!(ops.try_recv().is_err());
        assert!(h.current("d", socket));
    }
    isolated(run).await;
}

#[tokio::test]
async fn paged_reset_replaces_only_covered_turns_and_reclaims_an_abandoned_generation() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let base = json!({"type":"cli.items","view":"conversation","epoch":2,"reset":true,"items":[
            {"id":"retain","turnId":"older","seq":1,"ts":1,"kind":"assistant"},
            {"id":"remove","turnId":"current","seq":2,"ts":2,"kind":"assistant"}
        ]});
        history(&h, socket, base).await;
        let mut items=(0..201).map(|i|json!({"id":format!("new-{i}"),"turnId":"current","ts":3,"seq":i+3,"kind":"assistant"})).collect::<Vec<_>>();
        items[0]["turnInfo"] = json!({});
        let mut page = json!({"type":"cli.items","view":"conversation","epoch":2,"more":true,"reset":true,"items":items});
        let abandoned = PreparedHistory::prepare(page.clone(), &h.0.cipher).unwrap();
        let mut tx = h.write(&h.0.job, &call()).await.unwrap();
        tx.cli_connected("d", socket).await.unwrap();
        assert_eq!(
            tx.cli_history_batch(KEY, &abandoned, 0, None)
                .await
                .unwrap(),
            Some(2)
        );
        tx.commit().await.unwrap();
        let old =
            h.0.store
                .read(&h.0.job)
                .await
                .unwrap()
                .cli_page(KEY, None, true, &h.0.cipher)
                .await
                .unwrap();
        assert_eq!(old["items"].as_array().unwrap().len(), 2);
        page["items"][0]["id"] = json!("replacement");
        h.persist_history("d", socket, KEY, page).await.unwrap();
        let current =
            h.0.store
                .read(&h.0.job)
                .await
                .unwrap()
                .cli_page(KEY, None, true, &h.0.cipher)
                .await
                .unwrap();
        let rows = current["items"].as_array().unwrap();
        assert_eq!(rows.len(), 202);
        assert_eq!(rows[0]["id"], "retain");
        assert_eq!(rows[1]["id"], "replacement");
        let generations:i64=sqlx::query_scalar("SELECT count(DISTINCT generation) FROM app.cli_agent_conversation WHERE wid=$1 AND session_key=$2")
            .bind(db.wid).bind(KEY).fetch_one(&db.admin).await.unwrap();
        assert_eq!(generations, 1);
    }
    isolated(run).await;
}

#[path = "link_restart.rs"]
mod restart;

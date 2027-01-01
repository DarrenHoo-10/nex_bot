use super::*;
use core_domain::access::{Grant, GrantVerifier, SignedEnvelope, Verification};
use core_domain::ports::Authorize;
use core_store::postgres::fixture::{Database, call, isolated};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};

struct Fixture(Uuid, std::sync::atomic::AtomicBool);
impl GrantVerifier for Fixture {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::Job("cli.queue".into()),
            Default::default(),
            1,
            None,
        ))
    }
}
impl Extensions for Fixture {
    fn workers<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a [String],
        _: bool,
    ) -> Pending<'a, Vec<String>> {
        Box::pin(async move {
            Ok(if self.1.load(std::sync::atomic::Ordering::SeqCst) {
                vec!["d:pi:late".into()]
            } else {
                vec![]
            })
        })
    }
    fn wake<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn handle<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ExtensionReply> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
    fn write_result<'a>(&'a self, _: &'a str, _: Uuid, _: Value) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
}
async fn hub(db: &Database) -> Hub {
    let fixture = Arc::new(Fixture(db.wid, Default::default()));
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid: db.wid,
        target: Target::Workspace,
        route: "JOB /cli".into(),
        session_id: None,
        session_version: None,
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "fixture".into(),
    })
    .unwrap();
    let job = fixture
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "JOB",
            RouteId("/cli"),
            &call(),
        )
        .await
        .unwrap();
    Hub::new(
        db.store().await,
        job,
        Arc::new(WorkspaceCipher::from_root(&[7; 32], None).unwrap()),
        fixture,
    )
    .unwrap()
}

#[tokio::test]
async fn retry_only_transient_busy_and_bound_the_attempts() {
    let mut calls = 0;
    let result = retry_busy!(async {
        calls += 1;
        if calls < 3 {
            Err(CoreError::Busy)
        } else {
            Ok(calls)
        }
    });
    assert_eq!(result, Ok(3));
    for (error, expected) in [
        (CoreError::Busy, 4),
        (CoreError::Invalid, 1),
        (CoreError::UnknownEffect, 1),
    ] {
        let mut count = 0;
        let result: Result<()> = retry_busy!(async {
            count += 1;
            Err(error.clone())
        });
        assert_eq!(result, Err(error));
        assert_eq!(count, expected);
    }
}

#[tokio::test]
async fn bad_frames_do_not_kill_lane_and_unsent_dispatch_is_released() {
    async fn scenario(db: Database) {
        let h = hub(&db).await;
        let job = &h.0.job;
        let store = &h.0.store;
        let c = &h.0.cipher;
        let f = job.claim(store, &call()).await.unwrap();
        let socket = Uuid::new_v4();
        db.seed(store,job,&f,&format!("INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
            INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
            VALUES(app.current_wid(),'d','ws','owner','test','linux','1','bound','[]',1,1,'{socket}')")).await;
        let key = "d:pi:test";
        let mut tx = store.write(job, &f).await.unwrap();
        tx.cli_link("d", socket).await.unwrap();
        tx.commit().await.unwrap();
        let cap=CliAgentsCapability::parse(&json!({"version":1,"engines":["pi"],"terminal":{"name":"herdr-core","version":"1","ready":true}})).unwrap();
        let (tx, _rx) = mpsc::channel(4);
        h.links().unwrap().insert(
            "d".into(),
            Link {
                socket,
                round: None,
                generations: HashMap::new(),
                review_generations: HashMap::new(),
                turns: HashMap::new(),
                installed: true,
                ready: true,
                cap,
                meta: DeviceMeta::default(),
                tx,
                sessions: HashMap::new(),
            },
        );
        let mut frames = IncomingFrames::new(Round::default());
        let mut directory = json!({"type":"cli.sessions","full":true,"seq":1,"removes":[],"upserts":[
            {"engine":"pi","nativeId":"test","cwd":"/tmp","configDir":"","state":"broken","title":"test","lastActivityAt":1}
        ]});
        h.frame_result(
            h.receive_frame("d", socket, &mut frames, &mut directory)
                .await,
        )
        .unwrap();
        assert_eq!(frames.round.seq, None);
        directory["upserts"][0]["state"] = json!("idle");
        h.frame_result(
            h.receive_frame("d", socket, &mut frames, &mut directory)
                .await,
        )
        .unwrap();
        assert_eq!(frames.round.seq, Some(1));
        h.message(
            "d",
            socket,
            Some(json!({"type":"cli.term.closed","sid":"bad"})),
            None,
        )
        .unwrap();
        let (lane, rx) = mpsc::channel(4);
        for item in [
            json!({"id":"","ts":1,"kind":"user"}),
            json!({"id":"ok","ts":2,"kind":"assistant"}),
        ] {
            lane.try_send(json!({"type":"cli.items","items":[item],"epoch":1}))
                .unwrap();
        }
        drop(lane);
        h.history(key, socket, rx, Arc::new(Semaphore::new(1)))
            .await
            .unwrap();
        assert_eq!(
            h.0.dropped_frames
                .load(std::sync::atomic::Ordering::Relaxed),
            3
        );
        let mut tx = store.write(job, &f).await.unwrap();
        assert_eq!(
            tx.cli_page(key, None, false, c).await.unwrap()["items"][0]["id"],
            "ok"
        );
        tx.cli_submit(
            key,
            &json!({"delivery":"queue","text":"test","clientMessageId":"a","requestId":"a"}),
            c,
        )
        .await
        .unwrap();
        let op = tx.cli_claim(key, socket, None, c).await.unwrap().unwrap();
        let id = op.id.clone();
        // The fixture deliberately has no D04 gateway, so admission fails.
        assert_eq!(
            h.commit_dispatch(tx, op, socket, &call()).await,
            Err(CoreError::MissingService)
        );
        let mut read = store.read(job).await.unwrap();
        assert_eq!(
            read.cli_op_status(&id).await.unwrap().as_deref(),
            Some("failed")
        );
        assert_eq!(
            read.cli_queue(key, c).await.unwrap()["entries"][0]["status"],
            "pending"
        );
        let (waiter, response) = tokio::sync::oneshot::channel();
        h.0.queries
            .lock()
            .unwrap()
            .insert((socket, "read".into()), waiter);
        h.online("d", Uuid::new_v4(), None, None);
        assert!(!h.current("d", socket));
        assert!(response.await.is_err());
    }
    isolated(scenario).await;
}

async fn linked(db: &Database) -> (Hub, Uuid) {
    let h = hub(db).await;
    let store = &h.0.store;
    let job = &h.0.job;
    let f = job.claim(store, &call()).await.unwrap();
    let socket = Uuid::new_v4();
    db.seed(store,job,&f,&format!("INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
        INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
        VALUES(app.current_wid(),'d','ws','owner','test','linux','1','bound','[]',1,1,'{socket}')")).await;
    let mut tx = store.write(job, &f).await.unwrap();
    tx.cli_link("d", socket).await.unwrap();
    tx.commit().await.unwrap();
    let cap=CliAgentsCapability::parse(&json!({"version":1,"engines":["pi"],"terminal":{"name":"herdr-core","version":"1","ready":true}})).unwrap();
    let mut link = Link {
        socket,
        round: None,
        installed: true,
        ready: true,
        cap,
        meta: DeviceMeta::default(),
        tx: mpsc::channel(2).0,
        sessions: HashMap::new(),
        generations: HashMap::new(),
        review_generations: HashMap::new(),
        turns: HashMap::new(),
    };
    link.cap.features = Some(vec!["search".into()]);
    h.links().unwrap().insert("d".into(), link);
    let mut frames = IncomingFrames::new(Round::default());
    let mut directory = json!({"type":"cli.sessions","full":true,"seq":1,"removes":[],"upserts":[
        {"engine":"pi","nativeId":"test","cwd":"/tmp","configDir":"","state":"idle","title":"test","lastActivityAt":1}
    ]});
    h.receive_frame("d", socket, &mut frames, &mut directory)
        .await
        .unwrap();
    (h, socket)
}

#[tokio::test]
async fn lost_writer_preserves_queue_until_the_original_receipt_arrives() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let key = "d:pi:test";
        let c = &h.0.cipher;
        let job = &h.0.job;
        let mut tx = h.write(job, &call()).await.unwrap();
        tx.cli_submit(key,&json!({"delivery":"queue","text":"synthetic","clientMessageId":"one","requestId":"one"}),c).await.unwrap();
        let op = tx.cli_claim(key, socket, None, c).await.unwrap().unwrap();
        let id = op.id.clone();
        // Replacement after reservation must never make this queue entry claimable again.
        h.links().unwrap().remove("d");
        assert_eq!(
            h.commit_dispatch(tx, op, socket, &call()).await,
            Err(CoreError::UnknownEffect)
        );
        let mut tx = h.write(job, &call()).await.unwrap();
        assert_eq!(
            tx.cli_op_status(&id).await.unwrap().as_deref(),
            Some("unknown")
        );
        // The legacy client sees claimed while the store retains uncertain.
        assert_eq!(
            tx.cli_queue(key, c).await.unwrap()["entries"][0]["status"],
            "claimed"
        );
        assert!(tx.cli_claim(key, socket, None, c).await.unwrap().is_none());
        assert_eq!(
            tx.cli_receipt_by_op(&id, c).await,
            Err(CoreError::UnknownEffect)
        );
        assert!(
            tx.cli_reply(
                "d",
                &json!({"type":"cli.reply","opId":id,"ok":true,
            "result":{"turn":1,"started":true,"delivery":"confirmed"}}),
                c
            )
            .await
            .unwrap()
        );
        tx.cli_write_unknown(&id, socket).await.unwrap();
        assert_eq!(
            tx.cli_op_status(&id).await.unwrap().as_deref(),
            Some("succeeded")
        );
        assert_eq!(
            tx.cli_receipt_by_op(&id, c).await.unwrap().unwrap()["turn"],
            1
        );
        tx.commit().await.unwrap();
    }
    isolated(run).await;
}

async fn history(h: &Hub, socket: Uuid, v: Value) {
    let (tx, rx) = mpsc::channel(2);
    tx.try_send(v).unwrap();
    drop(tx);
    h.history("d:pi:test", socket, rx, Arc::new(Semaphore::new(1)))
        .await
        .unwrap();
}

#[tokio::test]
async fn committed_team_send_survives_queue_notification_failure_without_redispatch() {
    async fn run(db: Database, delivery: &'static str) {
        let (h, socket) = linked(&db).await;
        let job = &h.0.job;
        let key = "d:pi:test";
        let f = job.claim(&h.0.store, &call()).await.unwrap();
        let (frames, mut rx) = mpsc::channel(4);
        h.0.test_frames.set(frames).unwrap();
        let mut events = h.0.events.subscribe();

        // This failed sibling is visible in a snapshot but cannot be claimed.
        // Corrupting only its ciphertext makes the post-commit read fail.
        let mut tx = h.write(job, &call()).await.unwrap();
        tx.cli_submit(
            key,
            &json!({"delivery":"queue","text":"old","requestId":"old","clientMessageId":"old"}),
            &h.0.cipher,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        db.seed(&h.0.store,job,&f,"UPDATE app.cli_agent_outbox SET status='failed',body='invalid' WHERE wid=app.current_wid() AND request_id='old'").await;
        let request = "team-message";
        let action = || Action::Send {
            key: key.into(),
            body: json!({"actor":"team:run:worker","delivery":delivery,"text":"once"}),
        };
        let receipt = h.perform(job, request, action(), &call()).await.unwrap();
        assert_eq!(receipt["queued"], true);
        assert_eq!(receipt["status"], "pending");
        assert!(receipt["messageId"].is_string());
        let (_, generation, frame) = rx.try_recv().unwrap();
        assert_eq!(generation, socket);
        assert_eq!(frame["op"], "send");
        assert_eq!(frame["args"]["clientMessageId"], request);
        assert!(events.try_recv().is_err());
        let again = h.perform(job, request, action(), &call()).await.unwrap();
        assert_eq!(again["messageId"], receipt["messageId"]);
        assert_eq!(again["operationId"], frame["opId"]);
        assert_eq!(h.0.queue_notices.lock().unwrap().len(), 1);
        let stop = tokio_util::sync::CancellationToken::new();
        let now = Instant::now() + Duration::from_secs(2);
        h.retry_queue_notices(now, &stop).await;
        assert!(events.try_recv().is_err());
        db.seed(&h.0.store,job,&f,"UPDATE app.cli_agent_outbox SET status='withdrawn' WHERE wid=app.current_wid() AND request_id='old'").await;
        h.retry_queue_notices(now + Duration::from_secs(1), &stop)
            .await;
        assert!(events.try_recv().is_err());
        h.retry_queue_notices(now + Duration::from_secs(2), &stop)
            .await;
        let event = events.try_recv().unwrap();
        assert_eq!(event["type"], "queue");
        let entries = event["queue"]["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["id"], receipt["messageId"]);
        assert_eq!(entries[0]["status"], "claimed");
        h.retry_queue_notices(now + Duration::from_secs(20), &stop)
            .await;
        assert!(h.0.queue_notices.lock().unwrap().is_empty());
        assert!(events.try_recv().is_err());
        assert!(rx.try_recv().is_err());
    }
    for delivery in ["queue", "send"] {
        isolated(move |db| run(db, delivery)).await;
    }
}

#[tokio::test]
async fn environment_receipts_require_an_active_generation_and_definitive_result() {
    use core_domain::domains::cli_environment::sessions::{Executor, ReceiptStatus};
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let job = &h.0.job;
        let source = Uuid::new_v4();
        let lookup = async |socket| {
            Executor::receipt(&h, job, "d", socket, source, &call())
                .await
                .unwrap()
        };
        assert!(matches!(lookup(socket).await, ReceiptStatus::Unavailable));
        let mut tx = h.write(job, &call()).await.unwrap();
        fn reserve(source: &str, socket: Uuid) -> Operation<'_> {
            Operation {
                source,
                device: "d",
                actor: "user",
                op: "harness_install",
                socket,
                args: &Value::Null,
                via: None,
                timeout: 30000,
            }
        }
        let Reservation::New(op) = tx
            .cli_reserve(
                &reserve(&format!("environment:d:{source}"), socket),
                &h.0.cipher,
            )
            .await
            .unwrap()
        else {
            panic!()
        };
        tx.commit().await.unwrap();
        assert!(matches!(lookup(socket).await, ReceiptStatus::Unavailable));
        let mut frames = IncomingFrames::new(Round::default());
        let mut reply = json!({"type":"cli.reply","opId":op,"ok":false,"error":{"code":"unknown"}});
        h.receive_frame("d", socket, &mut frames, &mut reply)
            .await
            .unwrap();
        assert!(matches!(lookup(socket).await, ReceiptStatus::Unavailable));
        let mut reply = json!({"type":"cli.reply","opId":op,"ok":true,"result":{"installed":true}});
        h.receive_frame("d", socket, &mut frames, &mut reply)
            .await
            .unwrap();
        assert!(
            matches!(lookup(socket).await, ReceiptStatus::Completed(v) if v["installed"] == true)
        );
        assert!(matches!(
            lookup(Uuid::new_v4()).await,
            ReceiptStatus::Unavailable
        ));
        let other = Uuid::new_v4();
        let mut tx = h.write(job, &call()).await.unwrap();
        let Reservation::New(op) = tx
            .cli_reserve(
                &reserve(&format!("environment:d:{other}"), socket),
                &h.0.cipher,
            )
            .await
            .unwrap()
        else {
            panic!()
        };
        tx.commit().await.unwrap();
        let mut reply =
            json!({"type":"cli.reply","opId":op,"ok":false,"error":{"code":"cli_missing"}});
        h.receive_frame("d", socket, &mut frames, &mut reply)
            .await
            .unwrap();
        assert!(matches!(
            Executor::receipt(&h, job, "d", socket, other, &call())
                .await
                .unwrap(),
            ReceiptStatus::Failed(CliErrorCode::CliMissing)
        ));
        h.links().unwrap().get_mut("d").unwrap().ready = false;
        assert!(matches!(lookup(socket).await, ReceiptStatus::Unavailable));
        h.links().unwrap().get_mut("d").unwrap().ready = true;
        let f = job.claim(&h.0.store, &call()).await.unwrap();
        db.seed(&h.0.store,job,&f,"UPDATE app.devices SET connection=gen_random_uuid() WHERE wid=app.current_wid() AND id='d'").await;
        assert!(matches!(lookup(socket).await, ReceiptStatus::Unavailable));
    }
    isolated(run).await;
}

#[tokio::test]
async fn stale_disconnect_preserves_replacement_and_sync_failure_retires_only_current_lane() {
    async fn run(db: Database) {
        let (h, old) = linked(&db).await;
        let mut events = h.0.events.subscribe();
        let socket = Uuid::new_v4();
        let round = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(1);
        tx.try_send(json!({"type":"queued"})).unwrap();
        {
            let mut links = h.links().unwrap();
            let link = links.get_mut("d").unwrap();
            link.socket = socket;
            link.round = Some(round);
            link.tx = tx;
        }
        let (query, mut answer) = tokio::sync::oneshot::channel();
        h.0.queries
            .lock()
            .unwrap()
            .insert((socket, "q".into()), query);
        h.disconnect("d", old);
        h.synced("d", Uuid::new_v4());
        assert!(h.current("d", socket));
        assert!(events.try_recv().is_err());
        assert!(matches!(
            answer.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));

        // There is no room for the sync sentinel. The failed lane must be
        // removed immediately, including pending reads, even without DCP.
        h.synced("d", round);
        assert!(!h.current("d", socket));
        assert!(matches!(
            answer.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ));
        assert_eq!(rx.try_recv().unwrap()["type"], "queued");
        assert!(rx.is_closed());
        let event = events.try_recv().unwrap();
        assert_eq!(event["type"], "offline");
        assert_eq!(event["socket"], json!(socket));
        h.disconnect("d", socket);
        assert!(events.try_recv().is_err());
    }
    isolated(run).await;
}

#[tokio::test]
async fn replaced_device_cannot_write_from_the_old_lane_before_new_cli_hello() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let job = &h.0.job;
        let f = job.claim(&h.0.store, &call()).await.unwrap();
        db.seed(&h.0.store, job, &f, "UPDATE app.devices SET connection=gen_random_uuid() WHERE wid=app.current_wid() AND id='d'").await;
        // The in-memory lane still looks current until the new CLI hello.
        assert!(h.current("d", socket));
        let key = "d:pi:test";
        let card = json!({"type":"cli.request","ref":"pi:test","id":"old","tool":"Write","kind":"permission","summary":"test"});
        assert_eq!(
            h.create_approval("d", socket, key, &card, &Resolutions::default())
                .await,
            Err(CoreError::Busy)
        );
        let mut read = h.0.store.read(job).await.unwrap();
        assert!(
            read.cli_requests(Some(key), &h.0.cipher)
                .await
                .unwrap()
                .is_empty()
        );
    }
    isolated(run).await;
}

#[tokio::test]
async fn image_locators_commit_before_item_push_and_page_reads_are_private() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let key = "d:pi:test";
        let mut events = h.0.events.subscribe();
        let locator = format!("history:1:{}", "a".repeat(64));
        let text = format!(
            "![x]({locator}) https://example.test/api/cli-agents/images/00000000-0000-0000-0000-000000000001?ticket=1700000000000.{}",
            "b".repeat(64)
        );
        let frame = json!({"type":"cli.items","ref":"pi:test","items":[{"id":"x","kind":"user","ts":5,"text":text,"images":[locator]}]});
        history(&h, socket, frame.clone()).await;
        let mut item = None;
        while let Ok(e) = events.try_recv() {
            if e["type"] == "items" {
                item = Some(e["items"][0].clone());
            }
        }
        let item = item.unwrap();
        assert!(
            item["images"][0]
                .as_str()
                .unwrap()
                .starts_with("/api/cli-agents/images/")
        );
        assert!(!item["text"].as_str().unwrap().contains("?ticket="));
        let mut page = frame;
        h.resolve_page_images(&h.0.job, key, &mut page)
            .await
            .unwrap();
        assert_eq!(page["items"][0], item);
        h.links().unwrap().remove("d");
        let cached = h
            .query(&h.0.job, "items", json!({"key":key}), &call())
            .await
            .unwrap();
        assert_eq!(cached["items"][0], item);
    }
    isolated(run).await;
}

#[tokio::test]
async fn turn_events_reject_clock_outliers_and_duplicate_digests_preserve_time() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let key = "d:pi:test";
        let now = now_ms();
        let mut frame = json!({"type":"cli.turns","deviceNow":now,"turns":[{"turnId":"t","outcome":"end","startedAt":now-1000,"endedAt":now-5,"events":[{"ts":now-6}]}]});
        history(&h, socket, frame.clone()).await;
        let ledger = || async {
            h.0.store
                .read(&h.0.job)
                .await
                .unwrap()
                .cli_next_context(key, &h.0.cipher)
                .await
                .unwrap()
                .0["ledger"]
                .clone()
        };
        let first = ledger().await;
        assert_eq!(first["id"], "t");
        frame["deviceNow"] = json!(now - 2000);
        history(&h, socket, frame.clone()).await;
        assert_eq!(ledger().await, first);
        frame["turns"][0]["events"][0]["ts"] = json!(now + 600000);
        history(&h, socket, frame).await;
        assert_eq!(ledger().await, first);
    }
    isolated(run).await;
}

#[tokio::test]
async fn legacy_suggestions_are_ignored_without_persisting_or_forwarding() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let key = "d:pi:test";
        h.0.streams.lock().unwrap().watchers.insert(key.into(), 1);
        history(&h,socket,json!({"type":"cli.items","items":[{"id":"x","kind":"assistant","turnId":"t","ts":8,"text":"answer"}]})).await;
        let mut events = h.0.events.subscribe();
        history(
            &h,
            socket,
            json!({"type":"cli.suggestion","sourceTurnId":"t:ended","text":"next"}),
        )
        .await;
        assert!(events.try_recv().is_err());
        for text in ["next", "conflicting"] {
            history(
                &h,
                socket,
                json!({"type":"cli.suggestion","sourceTurnId":"t:ended","text":text}),
            )
            .await;
        }
        assert!(events.try_recv().is_err());
        assert!(
            !h.0.store
                .read(&h.0.job)
                .await
                .unwrap()
                .cli_native(key, "t")
                .await
                .unwrap()
        );
    }
    isolated(run).await;
}

#[tokio::test]
async fn seen_route_validates_origin_and_publishes_attention() {
    async fn run(db: Database) {
        let (h, _) = linked(&db).await;
        // Attention frames are only broadcast while a session list is being viewed.
        h.listing_subscribed();
        let mut events = h.0.events.subscribe();
        assert_eq!(
            h.change(
                &h.0.job,
                "seen",
                json!({"all":true,"source":"mobile"}),
                &call()
            )
            .await,
            Err(CoreError::Invalid)
        );
        h.change(
            &h.0.job,
            "seen",
            json!({"key":"d:pi:test","source":"desktop-auto"}),
            &call(),
        )
        .await
        .unwrap();
        assert_eq!(events.try_recv().unwrap()["type"], "attention");
    }
    isolated(run).await;
}

#[tokio::test]
async fn segment_translation_short_ids_are_scoped_to_the_owning_board() {
    async fn run(db: Database) {
        let (h, _) = linked(&db).await;
        let job = &h.0.job;
        let f = job.claim(&h.0.store, &call()).await.unwrap();
        db.seed(&h.0.store,job,&f,"INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,created_at,updated_at)
            VALUES(app.current_wid(),'board','d:pi:test','d','pi',1,1);
            INSERT INTO app.cli_agent_workbench_segments(wid,workbench_id,seq,session_key,account_name,transition,created_at)
            VALUES(app.current_wid(),'board',1,'d:pi:old','','initial',1),(app.current_wid(),'board',2,'d:pi:test','','handoff',2);").await;
        let raw = "x".repeat(200);
        let short = h.segment_id("board", "d:pi:old", "s1", &raw).unwrap();
        for (id, expected) in [("s1:item".into(), "item"), (short, &raw[..])] {
            let mut b = json!({"key":"d:pi:test","itemId":id});
            let mut posted = b.clone();
            posted["source"] = json!("[[NEX_PROTECTED]]");
            assert_eq!(
                h.change(job, "translate", posted, &call()).await.unwrap(),
                json!({"translation":null})
            );
            h.resolve_translation(job, &mut b).await.unwrap();
            assert_eq!(b, json!({"key":"d:pi:old","itemId":expected}));
            b["itemId"] = json!("s1:h:0000000000000000");
            assert_eq!(
                h.change(
                    job,
                    "translate",
                    json!({"key":"d:pi:test","itemId":b["itemId"],"source":"example"}),
                    &call()
                )
                .await,
                Err(CoreError::Conflict)
            );
            assert_eq!(
                h.resolve_translation(job, &mut b).await,
                Err(CoreError::Conflict)
            );
        }
    }
    isolated(run).await;
}

#[tokio::test]
async fn search_route_combines_only_returned_device_hits_under_read_transactions() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let mut other = h.links().unwrap().get("d").unwrap().clone();
        other.socket = Uuid::new_v4();
        h.links().unwrap().insert("e".into(), other);
        let job = &h.0.job;
        let f = job.claim(&h.0.store, &call()).await.unwrap();
        db.seed(&h.0.store,job,&f,"INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,first_seen_at,updated_at)
            VALUES(app.current_wid(),'e:pi:test','e','pi','test','','/tmp','test','idle',2,1,1)").await;
        let (tx, mut frames) = mpsc::channel(2);
        h.0.test_frames.set(tx).unwrap();
        let request = async {
            h.query(job, "search", json!({"q":"needle"}), &call())
                .await
                .unwrap()
        };
        let respond = async {
            for _ in 0..2 {
                let (d, g, v) = frames.recv().await.unwrap();
                assert_eq!(v["op"], "search");
                assert_eq!(v["args"], json!({"query":"needle"}));
                if d == "d" {
                    assert_eq!(g, socket);
                }
                let mut frame = json!({"type":"cli.reply","opId":v["opId"],"ok":true,"result":{"hits":[{"ref":"pi:test","snippet":"needle"}]}});
                h.receive_frame(
                    &d,
                    g,
                    &mut IncomingFrames::new(Round::default()),
                    &mut frame,
                )
                .await
                .unwrap();
            }
        };
        let (result, _) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(request, respond)
        })
        .await
        .unwrap();
        assert_eq!(result["hits"][0]["key"], "e:pi:test");
        assert_eq!(result["hits"][1]["key"], "d:pi:test");
    }
    isolated(run).await;
}

#[tokio::test]
async fn answered_triage_is_reserved_once_and_pushes_resolution_before_reply() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let job = &h.0.job;
        let f = job.claim(&h.0.store, &call()).await.unwrap();
        let c = &h.0.cipher;
        let summary = c.encrypt_json(&json!({"summary":"test"})).unwrap();
        let extra = c
            .encrypt_json(&json!({"questions":[{"question":"Continue?"}]}))
            .unwrap();
        db.seed(&h.0.store,job,&f,&format!("INSERT INTO app.cli_agent_supervision_actions(wid,id,session_key,turn,ended_at,kind,attempt,due_at,status,reason,created_at)
           VALUES(app.current_wid(),'q','d:pi:test',1,1,'wakeup',1,1,'skipped','triage:card',1);
           INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,options_json,status,created_at,expires_at)
           VALUES(app.current_wid(),'q','d:pi:test','question','nexbot:triage','{summary}','{extra}','pending',1,{})",now_ms()+60000)).await;
        let (tx, mut frames) = mpsc::channel(2);
        h.0.test_frames.set(tx).unwrap();
        let mut events = h.0.events.subscribe();
        let b = json!({"id":"q","decision":"allow","answers":{"Continue?":"yes"}});
        // Force the synchronous try_send rejection after reservation.
        for _ in 0..2 {
            h.frame("d", socket, json!({"type":"fill"})).unwrap();
        }
        let rejected = json!({"id":"q","decision":"allow","answers":{"Continue?":"no"}});
        assert_eq!(
            h.change(job, "answer", rejected, &call()).await,
            Err(CoreError::Busy)
        );
        for _ in 0..2 {
            assert_eq!(frames.try_recv().unwrap().2["type"], "fill");
        }
        assert!(events.try_recv().is_err());
        assert_eq!(
            h.0.store
                .read(job)
                .await
                .unwrap()
                .cli_requests(None, c)
                .await
                .unwrap()
                .len(),
            1
        );
        let request = async { h.change(job, "answer", b.clone(), &call()).await.unwrap() };
        let respond = async {
            let (_, g, v) = frames.recv().await.unwrap();
            assert_eq!(g, socket);
            assert_eq!(v["op"], "send");
            assert!(v["args"].get("_triageDecision").is_none());
            assert!(
                v["args"]["text"]
                    .as_str()
                    .unwrap()
                    .contains("Continue? → yes")
            );
            assert_eq!(events.recv().await.unwrap()["type"], "request.resolved");
            let mut reply = json!({"type":"cli.reply","opId":v["opId"],"ok":true,"result":{"started":false,"turn":1}});
            h.receive_frame(
                "d",
                g,
                &mut IncomingFrames::new(Round::default()),
                &mut reply,
            )
            .await
            .unwrap();
        };
        let (result, _) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(request, respond)
        })
        .await
        .unwrap();
        assert_eq!(result["outcome"], "sent");
        assert!(h.change(job, "answer", b, &call()).await.is_err());
        assert!(frames.try_recv().is_err());
        assert!(
            h.0.store
                .read(job)
                .await
                .unwrap()
                .cli_requests(None, c)
                .await
                .unwrap()
                .is_empty()
        );
    }
    isolated(run).await;
}

#[derive(Default)]
struct TeamFixture(Mutex<Vec<Value>>);
impl TeamReceipts for TeamFixture {
    fn team_receipt_ready<'a>(
        &'a self,
        _: &'a mut PgWrite,
        op: &'a str,
        id: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            self.0.lock().unwrap().push(json!([op, id]));
            Ok(true)
        })
    }
    fn team_request_closed<'a>(
        &'a self,
        _: &'a mut PgWrite,
        key: &'a str,
        id: &'a str,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            self.0.lock().unwrap().push(json!([key, id]));
            Ok(())
        })
    }
}
impl TeamHooks for TeamFixture {
    fn team_device_config<'a>(
        &'a self,
        _: &'a mut core_store::postgres::PgRead,
        device: &'a str,
    ) -> Pending<'a, Value> {
        Box::pin(async move { Ok(json!({"type":"cli.team.config","config":{"device":device}})) })
    }
    fn authorize<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a Value,
        _: &'a Value,
        _: &'a Value,
    ) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn team_approval_held<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
    ) -> Pending<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn team_request_created<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        v: &'a Value,
    ) -> Pending<'a, bool> {
        Box::pin(async move {
            self.0.lock().unwrap().push(v.clone());
            Ok(true)
        })
    }
    fn team_user_input<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}
#[tokio::test]
async fn team_hold_uses_core_deadline_and_late_reply_only_wakes_matching_intent() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let job = &h.0.job;
        let hooks = Arc::new(TeamFixture::default());
        h.bind_teams(hooks.clone()).unwrap();
        h.links().unwrap().get_mut("d").unwrap().cap.features = Some(vec!["team".to_owned()]);
        let (frames, mut rx) = mpsc::channel(2);
        h.0.test_frames.set(frames).unwrap();
        h.send_team_config("d", Uuid::new_v4()).await.unwrap();
        assert!(rx.try_recv().is_err());
        h.send_team_config("d", socket).await.unwrap();
        let (d, g, v) = rx.try_recv().unwrap();
        assert_eq!((d, g), ("d".into(), socket));
        assert_eq!(v["config"]["device"], "d");
        let key = "d:pi:test";
        let now = now_ms();
        let mut events = h.0.events.subscribe();
        let request = json!({"type":"cli.request","ref":"pi:test","id":"card","tool":"Write","kind":"permission","summary":"test","expiresAt":1});
        let mut approvals = IncomingFrames::new(Round::default());
        for _ in 0..2 {
            h.receive_frame("d", socket, &mut approvals, &mut request.clone())
                .await
                .unwrap();
        }
        approvals.approvals.take().unwrap().finish().await.unwrap();
        assert!(events.try_recv().is_err());
        let held = hooks.0.lock().unwrap().clone();
        assert_eq!(held.len(), 1);
        assert!(held[0]["expiresAt"].as_i64().unwrap() >= now + 7200000);
        assert!(
            h.query(job, "requests", json!({"key":key}), &call())
                .await
                .unwrap()["requests"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let mut incoming = IncomingFrames::new(Round::default());
        for _ in 0..2 {
            h.receive_frame(
                "d",
                socket,
                &mut incoming,
                &mut json!({"type":"cli.request.resolved","id":"card","by":"terminal"}),
            )
            .await
            .unwrap();
        }
        incoming.approvals.take().unwrap().finish().await.unwrap();
        assert_eq!(events.try_recv().unwrap()["type"], "request.resolved");
        assert!(events.try_recv().is_err());
        assert_eq!(
            h.resolve_approval(
                "d",
                socket,
                &json!({"type":"cli.request.resolved","id":"card","by":"timeout"})
            )
            .await,
            Err(CoreError::InputMismatch)
        );
        assert_eq!(hooks.0.lock().unwrap().len(), 2);
        assert_eq!(hooks.0.lock().unwrap()[1], json!([key, "card"]));
        let mut tx = h.write(job, &call()).await.unwrap();
        let wake = json!({"op":"wake","id":"wake:original","deviceId":"d"});
        tx.cli_bind_team_effect(&wake, None, None, false)
            .await
            .unwrap();
        assert!(
            h.team_wake_receipt(&mut tx, "d", socket, "wake:original")
                .await
                .unwrap()
        );
        assert_eq!(
            hooks.0.lock().unwrap().pop().unwrap(),
            json!(["wake-start", "original"])
        );
        let unsent = json!({"op":"start","id":"invalidated","deviceId":"d"});
        let req = Operation {
            source: "team:start:invalidated",
            device: "d",
            actor: "team",
            op: "start",
            socket,
            args: &json!({"engine":"pi","cwd":"/tmp"}),
            via: None,
            timeout: 5000,
        };
        let Reservation::New(unsent_id) = tx.cli_reserve(&req, &h.0.cipher).await.unwrap() else {
            panic!()
        };
        tx.cli_bind_team_effect(&unsent, Some(&unsent_id), None, false)
            .await
            .unwrap();
        tx.cli_unsent(&unsent_id, socket, &h.0.cipher)
            .await
            .unwrap();
        let proof = tx.cli_team_evidence(&unsent, &h.0.cipher).await.unwrap();
        assert!(proof["online"] == true && proof["notExecuted"] == true);
        assert_eq!(proof["deviceId"], "d");
        assert_eq!(proof["sourceKey"], "invalidated");
        let req = Operation {
            source: "team:start:test",
            device: "d",
            actor: "team",
            op: "start",
            socket,
            args: &json!({"engine":"pi","cwd":"/tmp"}),
            via: None,
            timeout: 5000,
        };
        let Reservation::New(id) = tx.cli_reserve(&req, &h.0.cipher).await.unwrap() else {
            panic!()
        };
        let action = json!({"op":"start","deviceId":"d","id":"start-test"});
        tx.cli_bind_team_effect(&action, Some(&id), None, false)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut unknown =
            json!({"type":"cli.reply","opId":id,"ok":false,"error":{"code":"unknown"}});
        h.receive_frame("d", socket, &mut incoming, &mut unknown)
            .await
            .unwrap();
        assert_eq!(hooks.0.lock().unwrap().len(), 2);
        assert_eq!(h.reconcile_team(job, &action).await, Err(CoreError::Busy));
        nex_tests::recover_queue(&h, Default::default())
            .await
            .unwrap();
        assert_eq!(
            h.reconcile_team(job, &action).await.unwrap()["status"],
            "unknown"
        );
        for _ in 0..2 {
            let mut ok = json!({"type":"cli.reply","opId":id,"ok":true,"result":{"ref":"pi:test"}});
            h.receive_frame("d", socket, &mut incoming, &mut ok)
                .await
                .unwrap();
        }
        let proof = h.reconcile_team(job, &action).await.unwrap();
        assert_eq!(proof["sourceKey"], "start-test");
        assert_eq!(proof["key"], key);
        assert_eq!(
            &hooks.0.lock().unwrap()[2..],
            &[json!(["start", "start-test"])]
        );
    }
    isolated(run).await;
}

async fn rename_after_change(h: &Hub) -> Result<Value> {
    let mut tx = h.write(&h.0.job, &call()).await?;
    let result = tx
        .cli_mark(
            "sessions/rename",
            &json!({"key":"d:pi:test","title":"ready"}),
        )
        .await?;
    tx.commit().await?;
    Ok(result)
}

#[tokio::test]
async fn stop_unknown_holds_only_until_the_exact_late_success() {
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let job = &h.0.job;
        let mut tx = h.write(job, &call()).await.unwrap();
        let id = tx.cli_board_id("d:pi:test").await.unwrap();
        tx.commit().await.unwrap();
        let (frames, mut rx) = mpsc::channel(2);
        h.0.test_frames.set(frames).unwrap();
        let plan = json!({"id":id,"key":"d:pi:test","expectedVersion":1,"mode":"native","accountId":"target"});
        let op = async { h.apply_switch(job, "stop-timeout", plan, &call()).await };
        let device = async {
            let (_, generation, frame) = rx.recv().await.unwrap();
            assert_eq!(generation, socket);
            assert_eq!(frame["op"], "stop_session");
            let mut reply = json!({"type":"cli.reply","opId":frame["opId"],"ok":false,"error":{"code":"unknown"}});
            h.receive_frame(
                "d",
                socket,
                &mut IncomingFrames::new(Round::default()),
                &mut reply,
            )
            .await
            .unwrap();
            frame["opId"].clone()
        };
        let (result, op_id) =
            tokio::time::timeout(Duration::from_secs(6), async { tokio::join!(op, device) })
                .await
                .unwrap();
        assert_eq!(result, Err(CoreError::UnknownEffect));
        assert_eq!(rename_after_change(&h).await, Err(err(CliErrorCode::Busy)));
        let mut success =
            json!({"type":"cli.reply","opId":op_id,"ok":true,"result":{"stopped":true}});
        h.receive_frame(
            "d",
            socket,
            &mut IncomingFrames::new(Round::default()),
            &mut success,
        )
        .await
        .unwrap();
        rename_after_change(&h).await.unwrap();
        assert!(rx.try_recv().is_err());
    }
    isolated(run).await;
}

#[tokio::test]
async fn worker_history_rechecks_each_native_key_and_never_expands_a_board() {
    const PATH: &str = "sessions/worker-history";
    async fn run(db: Database) {
        let (h, socket) = linked(&db).await;
        let job = &h.0.job;
        let f = job.claim(&h.0.store, &call()).await.unwrap();
        h.links().unwrap().get_mut("d").unwrap().cap.features = Some(vec!["sessionManage".into()]);
        let mut incoming = IncomingFrames::new(Round::default());
        let mut directory = json!({"type":"cli.sessions","full":true,"seq":2,"removes":[],"upserts":[
            {"engine":"pi","nativeId":"test","cwd":"/tmp","configDir":"","state":"stopped","title":"old","lastActivityAt":5},
            {"engine":"pi","nativeId":"new","cwd":"/tmp","configDir":"","state":"stopped","title":"new","lastActivityAt":5,"workerSpace":true},
            {"engine":"pi","nativeId":"lead","cwd":"/tmp","configDir":"","state":"stopped","title":"lead","lastActivityAt":5}
        ]});
        h.receive_frame("d", socket, &mut incoming, &mut directory)
            .await
            .unwrap();
        db.seed(&h.0.store, job, &f, "
            INSERT INTO app.cli_agent_workbench(wid,id,session_key,device_id,engine,kind,parent_id,created_at,updated_at)
            VALUES(app.current_wid(),'lead','d:pi:lead','d','pi','main',NULL,1,1),
                  (app.current_wid(),'old','d:pi:test','d','pi','worker','lead',1,1),
                  (app.current_wid(),'new','d:pi:new','d','pi','worker','lead',1,1),
                  (app.current_wid(),'child','d:pi:other','d','pi','worker','old',1,1);
            INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at,finished_at)
            VALUES(app.current_wid(),'worker-history','d:pi:lead','d','task','/tmp','{}','finished',1,10,10);
            INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
            VALUES(app.current_wid(),'w','worker-history','one','pi','d','d:pi:test','/tmp','full','stopped',1,10),
                  (app.current_wid(),'w2','worker-history','two','pi','d','d:pi:new','/tmp','full','stopped',1,10);
        ").await;
        let (frames, mut rx) = mpsc::channel(2);
        h.0.test_frames.set(frames).unwrap();
        assert_eq!(
            h.sessions(job, Some("d:pi:new")).await.unwrap()[0]["workerSpace"],
            true
        );
        let preview = || async {
            h.change(job, PATH, json!({"action":"preview"}), &call())
                .await
        };
        assert_eq!(preview().await.unwrap(), json!({"items":[]}));
        h.links().unwrap().get_mut("d").unwrap().cap.features =
            Some(vec!["sessionManage".into(), "workerHistoryV1".into()]);
        let item = json!({"key":"d:pi:test","lastActivityAt":5});
        let request = |action: &str| {
            json!({"action":action,"items":[
                {"key":"d:pi:lead","lastActivityAt":5},item,{"key":"d:pi:new","lastActivityAt":5}
            ]})
        };
        assert!(
            h.change(job, PATH, request("delete"), &call())
                .await
                .is_err()
        );
        let mut short = call();
        short.deadline = Instant::now() + Duration::from_millis(500);
        assert_eq!(
            h.change(job, PATH, request("archive"), &short)
                .await
                .unwrap(),
            json!({"succeeded":[],"failed":["d:pi:lead","d:pi:test","d:pi:new"]})
        );
        assert!(rx.try_recv().is_err());
        for (action, archive) in [("archive", true), ("restore", false)] {
            // Simulate a previous receipt arriving after its waiter left.
            // Both directions must use the synced device, not the stale board.
            db.seed(
                &h.0.store,
                job,
                &f,
                "UPDATE app.cli_agent_workbench SET archived=1-archived
                 WHERE wid=app.current_wid() AND id='old'",
            )
            .await;
            assert_eq!(
                preview().await.unwrap(),
                json!({"items":[{"key":"d:pi:test","engine":"pi","title":"old",
                    "lastActivityAt":5,"archived":!archive}]})
            );
            let opposite = if archive { "restore" } else { "archive" };
            assert_eq!(
                h.change(job, PATH, request(opposite), &call())
                    .await
                    .unwrap()["succeeded"],
                json!([])
            );
            let mut stale = request(action);
            stale["items"][1]["lastActivityAt"] = json!(4);
            assert_eq!(
                h.change(job, PATH, stale, &call()).await.unwrap()["succeeded"],
                json!([])
            );
            assert!(rx.try_recv().is_err());
            let apply = async { h.change(job, PATH, request(action), &call()).await };
            let device = async {
                let (_, target, frame) = rx.recv().await.unwrap();
                assert_eq!(target, socket);
                assert_eq!(frame["op"], "archive");
                assert_eq!(
                    frame["args"],
                    json!({"ref":"pi:test","archived":archive,"workerHistoryAt":5})
                );
                directory["upserts"][0]["archived"] = json!(archive);
                directory["seq"] = json!(if archive { 3 } else { 4 });
                h.receive_frame("d", socket, &mut incoming, &mut directory)
                    .await
                    .unwrap();
                let mut reply =
                    json!({"type":"cli.reply","opId":frame["opId"],"ok":true,"result":{}});
                h.receive_frame("d", socket, &mut incoming, &mut reply)
                    .await
                    .unwrap();
            };
            let (result, _) = tokio::time::timeout(Duration::from_secs(6), async {
                tokio::join!(apply, device)
            })
            .await
            .unwrap();
            assert_eq!(
                result.unwrap(),
                json!({"succeeded":["d:pi:test"],"failed":["d:pi:lead","d:pi:new"]})
            );
            assert!(rx.try_recv().is_err());
            let mut read = h.0.store.read(job).await.unwrap();
            for id in ["lead", "child", "new", "old"] {
                let board = read.cli_view(id).await.unwrap();
                assert_eq!(board["archived"], id == "old" && archive);
                let version = match (id, archive) {
                    ("old", true) => 2,
                    ("old", false) => 3,
                    _ => 1,
                };
                assert_eq!(board["version"], version);
                assert_eq!(board["deleted"], false);
            }
        }
        // Pending work, an approval, and a pool reservation each block the
        // otherwise eligible worker. Closing each one makes it visible again.
        for (open, close) in [
            (
                "INSERT INTO app.cli_team_tasks(wid,id,run_id,worker_id,title,spec,status,created_at,updated_at)
                 VALUES(app.current_wid(),'t','worker-history','w','task','spec','blocked',1,2)",
                "UPDATE app.cli_team_tasks SET status='cancelled' WHERE wid=app.current_wid() AND id='t'",
            ),
            (
                "INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,status,created_at,expires_at)
                 VALUES(app.current_wid(),'q','d:pi:test','permission','test','{}','pending',4,9999999999999)",
                "UPDATE app.cli_agent_requests SET status='resolved' WHERE wid=app.current_wid() AND id='q'",
            ),
            (
                "INSERT INTO app.cli_team_worker_pool(wid,id,lead_key,source_worker_id,session_key,checkpoint_at,privacy_epoch,state,updated_at,expires_at)
                 VALUES(app.current_wid(),'p','d:pi:lead','w','d:pi:test',5,0,'available',10,9999999999999)",
                "UPDATE app.cli_team_worker_pool SET expires_at=11 WHERE wid=app.current_wid() AND id='p'",
            ),
            (
                "UPDATE app.cli_team_worker_pool SET state='reserved',reserved_worker_id='w' WHERE wid=app.current_wid() AND id='p'",
                "UPDATE app.cli_team_worker_pool SET state='available',reserved_worker_id=NULL WHERE wid=app.current_wid() AND id='p'",
            ),
            (
                "UPDATE app.cli_team_worker_pool SET state='bound',reserved_worker_id='w' WHERE wid=app.current_wid() AND id='p'",
                "UPDATE app.cli_team_worker_pool SET state='disabled' WHERE wid=app.current_wid() AND id='p'",
            ),
        ] {
            db.seed(&h.0.store, job, &f, open).await;
            assert_eq!(preview().await.unwrap(), json!({"items":[]}));
            db.seed(&h.0.store, job, &f, close).await;
            assert_eq!(preview().await.unwrap()["items"][0]["key"], "d:pi:test");
        }
        // A new assignment on the same native thread invalidates the preview,
        // even when the device activity stamp has not yet changed.
        db.seed(&h.0.store, job, &f, "
            INSERT INTO app.cli_team_runs(wid,id,lead_key,device_id,title,cwd,limits_json,status,created_at,updated_at)
            VALUES(app.current_wid(),'worker-history-active','d:pi:lead','d','task','/tmp','{}','paused',11,11);
            INSERT INTO app.cli_team_workers(wid,id,run_id,name,engine,device_id,session_key,cwd,permissions,status,created_at,updated_at)
            VALUES(app.current_wid(),'w3','worker-history-active','three','pi','d','d:pi:test','/tmp','full','active',11,11);
        ").await;
        assert_eq!(preview().await.unwrap(), json!({"items":[]}));
        assert_eq!(
            h.change(job, PATH, request("archive"), &call())
                .await
                .unwrap()["succeeded"],
            json!([])
        );
        assert!(rx.try_recv().is_err());
        db.seed(&h.0.store, job, &f, "
            UPDATE app.cli_team_runs SET status='finished',finished_at=15
            WHERE wid=app.current_wid() AND id='worker-history-active';
            INSERT INTO app.cli_agent_ops(wid,id,device_id,session_key,op,args_json,status,created_by,created_at)
            VALUES(app.current_wid(),'user-op','d','d:pi:test','continue','{}','succeeded','user',12);
        ").await;
        assert_eq!(preview().await.unwrap(), json!({"items":[]}));
    }
    isolated(run).await;
}

#[tokio::test]
async fn lifecycle_replaced_connection_before_dispatch_releases_boards_immediately() {
    async fn run(db: Database) {
        let (h, _) = linked(&db).await;
        let job = &h.0.job;
        h.links().unwrap().get_mut("d").unwrap().cap.features = Some(vec!["sessionManage".into()]);
        let (frames, mut rx) = mpsc::channel(1);
        h.0.test_frames.set(frames).unwrap();
        let f = job.claim(&h.0.store, &call()).await.unwrap();
        db.seed(&h.0.store,job,&f,"UPDATE app.devices SET connection=gen_random_uuid() WHERE wid=app.current_wid() AND id='d'").await;
        let request = json!({"key":"d:pi:test"});
        assert!(
            h.lifecycle(job, "archive", "sessions/archive", &request, &call())
                .await
                .is_err()
        );
        assert!(rx.try_recv().is_err());
        rename_after_change(&h).await.unwrap();
    }
    isolated(run).await;
}

#[tokio::test]
async fn lifecycle_worker_set_change_releases_successful_plan_without_finalizing_it() {
    async fn run(db: Database) {
        let (mut h, socket) = linked(&db).await;
        let ext = Arc::new(Fixture(db.wid, Default::default()));
        Arc::get_mut(&mut h.0).unwrap().ext = ext.clone();
        h.links().unwrap().get_mut("d").unwrap().cap.features = Some(vec!["sessionManage".into()]);
        let (frames, mut rx) = mpsc::channel(1);
        h.0.test_frames.set(frames).unwrap();
        let request = async {
            h.lifecycle(
                &h.0.job,
                "archive",
                "sessions/archive",
                &json!({"key":"d:pi:test"}),
                &call(),
            )
            .await
        };
        let device = async {
            let (_, _, frame) = rx.recv().await.unwrap();
            assert_eq!(frame["op"], "archive");
            ext.1.store(true, std::sync::atomic::Ordering::SeqCst);
            let mut reply = json!({"type":"cli.reply","opId":frame["opId"],"ok":true,"result":{}});
            h.receive_frame(
                "d",
                socket,
                &mut IncomingFrames::new(Round::default()),
                &mut reply,
            )
            .await
            .unwrap();
        };
        let (result, _) = tokio::time::timeout(Duration::from_secs(6), async {
            tokio::join!(request, device)
        })
        .await
        .unwrap();
        assert_eq!(result, Err(CoreError::Conflict));
        assert_eq!(
            rename_after_change(&h).await.unwrap()["session"]["archived"],
            false
        );
        assert!(rx.try_recv().is_err());
    }
    isolated(run).await;
}

#[tokio::test]
async fn full_outbound_channel_unwinds_supervision_before_admission() {
    isolated(|db|async move {
        let (h,socket)=linked(&db).await;
        let job=&h.0.job;
        let f=job.claim(&h.0.store,&call()).await.unwrap();
        db.seed(&h.0.store,job,&f,"INSERT INTO app.cli_session_attention(wid,session_key,workspace_id,owner_user_id,phase,phase_since,turn_ended_at,turn_device_ended_at,turn_reason,turn_error)
          VALUES(app.current_wid(),'d:pi:test','ws','owner','error',1,1,1,'error','overloaded');
          INSERT INTO app.cli_agent_supervision_actions(wid,id,session_key,turn,ended_at,kind,attempt,due_at,status,created_at)
          VALUES(app.current_wid(),'retry-one','d:pi:test',1,1,'retry',1,1,'pending',1)").await;
        let (tx,mut frames) = mpsc::channel(1);
        h.0.test_frames.set(tx).unwrap();
        h.frame("d",socket,json!({"type":"fill"})).unwrap();
        let source="supervision:retry-one";
        let result=h.op_pinned(job,source,("d",Some(socket)),"send",json!({"ref":"pi:test","text":"continue"}),&call()).await;
        assert_eq!(result,Err(CoreError::Busy));
        assert_eq!(frames.try_recv().unwrap().2["type"],"fill");
        let mut tx=h.0.store.read(job).await.unwrap();
        assert_eq!(tx.cli_receipt(source,None,&h.0.cipher).await.unwrap(),None);
        assert!(tx.cli_eligible("d:pi:test",1).await.unwrap());
    }).await;
}

#[path = "permission_tests.rs"]
mod permission_tests;
#[path = "link_review.rs"]
mod review;

#[tokio::test]
async fn delete_invalidates_the_managed_generation_on_the_same_socket() {
    isolated(|db| async move {
        let (h, socket) = linked(&db).await;
        let key = "d:pi:test";
        let managed = json!({"engine":"pi","state":"idle","liveIn":"background","sendVia":"rpc"});
        let before = {
            let mut links = h.links().unwrap();
            let l = links.get_mut("d").unwrap();
            l.cap.features = Some(vec!["sessionManage".into()]);
            l.observe(key, &managed);
            l.sessions.insert(key.into(), managed.clone());
            l.generations[key]
        };
        let (frames, mut rx) = mpsc::channel(1);
        h.0.test_frames.set(frames).unwrap();
        let request = async {
            h.lifecycle(
                &h.0.job,
                "delete",
                "sessions/delete",
                &json!({"key":key}),
                &call(),
            )
            .await
        };
        let device = async {
            let (_, _, frame) = rx.recv().await.unwrap();
            assert_eq!(frame["op"], "delete");
            let mut reply = json!({"type":"cli.reply","opId":frame["opId"],"ok":true,"result":{}});
            h.receive_frame(
                "d",
                socket,
                &mut IncomingFrames::new(Round::default()),
                &mut reply,
            )
            .await
            .unwrap();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(6), async {
            tokio::join!(request, device)
        })
        .await
        .unwrap();
        result.unwrap();
        let mut links = h.links().unwrap();
        let l = links.get_mut("d").unwrap();
        assert!(!l.sessions.contains_key(key));
        assert!(!l.generations.contains_key(key));
        l.observe(key, &managed);
        assert_ne!(l.generations[key], before);
    })
    .await;
}

#[tokio::test]
async fn fresh_queue_notice_resets_retries_and_success_cancels_the_pending_notice() {
    isolated(|db| async move {
        let (h, _) = linked(&db).await;
        let key = "d:pi:test";
        let now = Instant::now();
        h.defer_queue_notice(key, now, 3);
        h.defer_queue_notice(key, now, 0);
        assert_eq!(
            h.0.queue_notices.lock().unwrap()[key],
            (now + Duration::from_secs(1), 0)
        );
        let mut events = h.0.events.subscribe();
        h.publish_queue(key).await.unwrap();
        assert!(h.0.queue_notices.lock().unwrap().is_empty());
        h.retry_queue_notices(
            now + Duration::from_secs(10),
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;
        assert_eq!(events.try_recv().unwrap()["type"], "queue");
        assert!(events.try_recv().is_err());
    })
    .await;
}

#[tokio::test]
async fn late_request_snapshot_cannot_reannounce_a_closed_question() {
    isolated(|db| async move {
        let (h, _) = linked(&db).await;
        let mut events = h.0.events.subscribe();
        let recent = Resolutions::default();
        let key = "d:codex:01900000-0000-7000-8000-000000000042";
        let live = json!({"id":"live","kind":"question"});
        let permission = json!({"id":"approve","kind":"permission"});
        let rows = vec![json!({"id":"old"}), live.clone(), permission.clone()];
        recent.remember("old").unwrap();
        recent.record("live", true).unwrap();
        recent.record("old", true).unwrap();
        recent.publish(&h, key, rows, Some("live")).unwrap();
        assert_eq!(
            *events.try_recv().unwrap(),
            json!({"type":"requests","key":key,"requests":[live,permission]})
        );
    })
    .await;
}

#[tokio::test]
async fn failed_codex_async_answer_emits_terminal_resolution_and_closes_card() {
    isolated(|db| async move {
        let (h, socket) = linked(&db).await;
        let job = &h.0.job;
        let f = job.claim(&h.0.store, &call()).await.unwrap();
        let key = "d:codex:01900000-0000-7000-8000-000000000042";
        let card_id = "codex-ask:01900000-0000-7000-8000-000000000042:call_1";
        let mut tx = h.0.store.write(job, &f).await.unwrap();
        tx.cli_directory(
            "d",
            &json!({"full":false,"seq":2,"removes":[],"upserts":[
                {"engine":"codex","nativeId":"01900000-0000-7000-8000-000000000042","cwd":"/demo","configDir":"","state":"idle","title":"codex","lastActivityAt":1000}
            ]}),
        )
        .await
        .unwrap();
        tx.cli_event(
            key,
            &json!({
                "type":"cli.request",
                "kind":"question",
                "tool":"request_user_input_async",
                "id":card_id,
                "summary":"choose",
                "questions":[{"question":"choose","options":[{"label":"A"}]}],
                "expiresAt":now_ms()+60_000
            }),
            &h.0.cipher,
            "ws",
            "user",
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let (frames, mut rx) = mpsc::channel(2);
        h.0.test_frames.set(frames).unwrap();
        let mut events = h.0.events.subscribe();
        let body = json!({"id":card_id,"decision":"allow","answers":{"choose":"A"}});
        let request = async { h.change(job, "answer", body, &call()).await };
        let respond = async {
            let (_, g, frame) = rx.recv().await.unwrap();
            assert_eq!(g, socket);
            assert_eq!(frame["op"], "answer");
            let mut reply = json!({
                "type":"cli.reply",
                "opId":frame["opId"],
                "ok":false,
                "error":{"code":"turn_changed"}
            });
            h.receive_frame(
                "d",
                g,
                &mut IncomingFrames::new(Round::default()),
                &mut reply,
            )
            .await
            .unwrap();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(request, respond)
        })
        .await
        .unwrap();
        assert!(matches!(
            result,
            Err(CoreError::Cli {
                code: core_wire::public::CliErrorCode::TurnChanged,
                ..
            })
        ));
        let resolved = events.recv().await.unwrap();
        assert_eq!(
            *resolved,
            json!({"type":"request.resolved","key":key,"id":card_id,"by":"terminal"})
        );
        assert!(
            h.0.store
                .read(job)
                .await
                .unwrap()
                .cli_requests(Some(key), &h.0.cipher)
                .await
                .unwrap()
                .is_empty()
        );
    })
    .await;
}

#[path = "mobile_notify_tests.rs"]
mod mobile_notify;
#[path = "team_hub_tests.rs"]
mod team_hub;

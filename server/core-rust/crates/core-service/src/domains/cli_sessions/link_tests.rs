use super::*;
use core_domain::access::{Grant, GrantVerifier, SignedEnvelope, Verification};
use core_domain::ports::Authorize;
use core_store::postgres::fixture::{Database, call, isolated};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};

struct Fixture(Uuid);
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
    let fixture = Arc::new(Fixture(db.wid));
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
                installed: true,
                ready: true,
                cap,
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

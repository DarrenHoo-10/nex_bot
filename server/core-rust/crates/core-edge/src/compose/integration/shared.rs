//! Run the real LEGACY lane and G command router with two isolated N accounts.
use super::*;
use crate::http::jobs::{Phase, Run};
use crate::{composition::feishu::SharedFeishu, domains::shared_feishu::JOBS};
use core_domain::domains::shared_feishu::{Incoming, digest, sign, verify};
use core_store::domains::shared_feishu::{LEGACY, Reservation};
use core_wire::domains::shared_feishu::*;

fn incoming(actor: &str, id: &str, text: &str) -> Incoming {
    Incoming::parse("app",&json!({"header":{"app_id":"app","event_type":"im.message.receive_v1"},"event":{
        "sender":{"tenant_key":"tenant","sender_type":"user","sender_id":{"open_id":actor}},
        "message":{"chat_type":"p2p","chat_id":format!("chat-{actor}"),"message_id":id,"content":json!({"text":text}).to_string()}}}),false).unwrap()
}

#[tokio::test]
async fn stopped_roster_receives_and_replies_on_distinct_signed_links() {
    isolated(run).await;
}

async fn run(db: Database) {
    let dir = Folder::new();
    let (node, n) = socket().await;
    let (internal, callback) = socket().await;
    let (_workspace, w) = socket().await;
    let (_provider, p) = socket().await;
    let primary = Uuid::new_v4();
    let accounts = [Uuid::new_v4(), Uuid::new_v4()];
    let other = Uuid::new_v4();
    let store = db.edge_store().await;
    let ctx = identity::job_context(db.wid, 1, &call()).await.unwrap();
    let fence = ctx.claim(&store, &call()).await.unwrap();
    for wid in [primary, accounts[0], accounts[1], other] {
        sqlx::query("INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id) VALUES($1,$2,$2,'core')").bind(wid).bind(wid.to_string()).execute(&db.admin).await.unwrap();
        db.seed(&store,&ctx,&fence,&format!("INSERT INTO control.identity VALUES('{}','issuer','{wid}','{wid}',clock_timestamp(),NULL,1)",db.wid)).await;
    }
    db.seed(&store,&ctx,&fence,&format!("INSERT INTO control.shared_feishu_apps(wid,connector_id,app_id,brand,app_secret,bot_id,user_scopes_json,connection,created_at,profile_revision)
        VALUES('{}','c','app','feishu','cipher','bot','[]','connected',1,0)",db.wid)).await;
    let cfg = Settings {
        wid: db.wid,
        cut_id: db.cut,
        cut_epoch: 1,
        core_id: "core".into(),
        primary,
        workspace_epoch: 1,
        legacy: accounts.into(),
        workspace: w,
        node: n,
        issuer: p,
        origin: "http://127.0.0.1:8080".into(),
        #[cfg(unix)]
        workspace_socket: None,
        #[cfg(unix)]
        node_socket: None,
        ui: None,
        protection: dir.0.clone(),
        g_to_w: dir.key("gw"),
        w_to_g: dir.key("wg"),
        g_to_n: dir.key("gn"),
        bridge: dir.key("bridge"),
        index: dir.key("index"),
        root: dir.key("root"),
        shared_feishu: Some(
            serde_json::from_value(json!({"app":"app","disconnected":1,"catchup":"done"})).unwrap(),
        ),
        wecom_inventory: None,
        wecom_inventory_sha256: None,
    };
    let key = Key::load(&cfg.g_to_n).unwrap();
    let stop = CancellationToken::new();
    let app = compose(store.clone(), cfg, stop.clone()).await.unwrap();
    app.public
        .service::<ProtectionLog>()
        .unwrap()
        .activate(&store)
        .await
        .unwrap();
    let shared = app.public.service::<Arc<SharedFeishu>>().unwrap();
    assert_eq!(shared.links.len(), 3);
    let target = |wid| RouteTarget {
        wid,
        target: Target::Legacy,
    };
    for invalid in [other, primary] {
        assert!(shared.authority.authorized(target(invalid)).await.is_err());
    }
    for wid in accounts {
        assert!(shared.authority.authorized(target(wid)).await.unwrap());
        let actor = wid.to_string();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let owner = tx.feishu_account(wid).await.unwrap();
        let code = tx.feishu_change(&owner, "bind", "app", "").await.unwrap();
        let bind = incoming(
            &actor,
            &format!("bind-{actor}"),
            code["code"].as_str().unwrap(),
        );
        assert!(
            tx.feishu_receive(&bind, Some(&owner), primary)
                .await
                .unwrap()
        );
        let msg = incoming(&actor, &actor, "hello");
        assert_eq!(
            tx.binding_candidate(&msg, primary).await.unwrap(),
            Some(wid)
        );
        assert!(
            tx.feishu_receive(&msg, Some(&owner), primary)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
    }
    let (deliver, mut arrivals) = tokio::sync::mpsc::channel(8);
    let root = key.clone();
    let router = Router::new().route(
        RECEIVE,
        post(move |Json(packet): Json<Packet>| {
            let root = root.clone();
            let deliver = deliver.clone();
            async move {
                let (_, d) = accounts
                    .iter()
                    .find_map(|&wid| {
                        let (k, _) = root.legacy_feishu_keys(wid).unwrap();
                        verify::<Delivery>(
                            &k,
                            RouteTarget {
                                wid,
                                target: Target::Legacy,
                            },
                            1,
                            RECEIVE,
                            &packet,
                        )
                        .ok()
                    })
                    .unwrap();
                assert_eq!(d.digest, digest(&d));
                assert_eq!(d.destination.wid.to_string(), d.scope.actor_open_id);
                let receipt = Receipt {
                    source_key: d.source_key.clone(),
                    digest: d.digest.clone(),
                    receipt_id: Uuid::new_v4().to_string(),
                    response: None,
                };
                deliver.send(d).await.unwrap();
                Json(receipt)
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(node, router).await.unwrap() });
    let returns = tokio::spawn(async move {
        axum::serve(internal, crate::internal_router(app.internal))
            .await
            .unwrap()
    });
    let lane = JOBS.iter().find(|j| j.name == LEGACY).unwrap();
    (lane.run)(Run {
        state: app.public,
        context: ctx.clone(),
        fence: fence.clone(),
        stop: stop.clone(),
        phase: Phase::Tick,
    })
    .await
    .unwrap();
    let mut seen = HashSet::new();
    while let Ok(d) = arrivals.try_recv() {
        if d.message_id != d.destination.wid.to_string() {
            continue;
        }
        let wid = d.destination.wid;
        assert!(seen.insert(wid));
        let (forward, reply) = key.legacy_feishu_keys(wid).unwrap();
        let send = SendPart {
            scope: d.scope.clone(),
            source_key: format!("reply-{wid}"),
            part: 0,
            uuid: Uuid::new_v4().to_string(),
            operation: "send".into(),
            msg_type: "text".into(),
            target_id: Some(d.message_id),
            content: "{}".into(),
            inline: false,
        };
        // A recorded upstream receipt keeps the test completely offline.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let Reservation::Start(attempt) = tx.reserve_feishu(wid, &send, true).await.unwrap() else {
            panic!()
        };
        tx.confirm_feishu(
            attempt,
            &Outcome {
                state: "sent".into(),
                message_id: Some(format!("om_{wid}")),
                evidence: None,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let command = Command::Send(send);
        let request = |key: &Key, who| {
            let packet = sign(key, target(who), 1, COMMAND, &command).unwrap();
            reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap()
                .post(format!("http://{callback}{COMMAND}"))
                .json(&packet)
                .send()
        };
        let res = request(&reply, wid).await.unwrap();
        assert_eq!(res.status(), 200);
        assert_eq!(
            res.json::<Outcome>().await.unwrap().message_id,
            Some(format!("om_{wid}"))
        );
        assert!(!request(&forward, wid).await.unwrap().status().is_success());
        let peer = *accounts.iter().find(|&&id| id != wid).unwrap();
        assert!(!request(&reply, peer).await.unwrap().status().is_success());
        assert!(
            !request(&key.legacy_feishu_keys(peer).unwrap().1, peer)
                .await
                .unwrap()
                .status()
                .is_success()
        );
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!("UPDATE control.identity SET revoked_at=now() WHERE target_wid='{wid}'"),
        )
        .await;
        assert!(!request(&reply, wid).await.unwrap().status().is_success());
    }
    assert_eq!(seen, accounts.into());
    stop.cancel();
    server.abort();
    returns.abort();
}

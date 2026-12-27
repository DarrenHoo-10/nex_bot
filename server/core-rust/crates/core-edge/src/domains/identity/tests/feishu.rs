use super::*;
use crate::{
    composition::feishu::SharedFeishu,
    domains::shared_feishu::{Authority, JOBS, Ownership},
    http::jobs,
};
use core_domain::{
    domains::shared_feishu::{Incoming, Link, verify},
    legacy_crypto::WorkspaceCipher,
};
use core_store::{Store, WriteTx};
use core_wire::{
    domains::shared_feishu::{COMMAND, Command, Delivery, Packet, RECEIVE, Receipt},
    internal::RouteTarget,
};
use futures_util::future::BoxFuture;

struct Permit(RouteTarget);
impl Authority for Permit {
    fn authorized(&self, t: RouteTarget) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move { Ok(t == self.0) })
    }
    fn ownership(&self, app: &str) -> Result<Ownership> {
        assert_eq!(app, "app");
        Ok(Ownership {
            revoked: CancellationToken::new(),
            disconnected: 1,
            last_key: None,
            catchup: "test".into(),
        })
    }
}
#[tokio::test]
async fn gateway_wires_two_listeners_and_commits_delivery_receipt() {
    async fn run(db: Database) {
        let f = fixture(&db).await;
        let target = f.g.network.main();
        let store = &f.g.store;
        let ctx = &f.g.ctx;
        let fence = ctx.claim(store, &call()).await.unwrap();
        let (workspace, addr) = socket().await;
        let (listener, internal) = socket().await;
        let config = |epoch| {
            Arc::new(SharedFeishu {
                primary: target.wid,
                app: Some("app".into()),
                managed: true,
                links: vec![Link::new(target, epoch, key(11), key(12), &addr.to_string()).unwrap()],
                cipher: WorkspaceCipher::from_root(&[8; 32], None).unwrap(),
                authority: Arc::new(Permit(target)),
            })
        };
        let (public, private) = f.g.clone().install(CancellationToken::new());
        assert!(matches!(
            public.clone().with_shared_feishu(config(2)),
            Err(CoreError::Invalid)
        ));
        let cfg = config(1);
        let state = public.with_shared_feishu(cfg.clone()).unwrap();
        let internal_server = serve(
            listener,
            crate::internal_router(private.with_shared_feishu(cfg).unwrap()),
        );
        let callback = serve(
            workspace,
            Router::new().route(
                RECEIVE,
                axum::routing::post(move |Json(packet): Json<Packet>| async move {
                    let (_, d) = verify::<Delivery>(&key(11), target, 1, RECEIVE, &packet).unwrap();
                    Json(Receipt {
                        source_key: d.source_key,
                        digest: d.digest,
                        receipt_id: "committed".into(),
                        response: None,
                    })
                }),
            ),
        );
        db.seed(store,ctx,&fence,&format!("INSERT INTO control.identity(wid,issuer,subject,target_wid,version,verified_at) VALUES('{}','x','a','{}',1,now());
 INSERT INTO control.shared_feishu_apps(wid,connector_id,app_id,brand,app_secret,bot_id,user_scopes_json,connection,created_at,profile_revision)
 VALUES('{}','c','app','feishu','cipher','bot','[]','connected',1,0)",db.wid,target.wid,db.wid)).await;
        let mut tx = store.write(ctx, &fence).await.unwrap();
        let a = tx.feishu_account(target.wid).await.unwrap();
        let code = tx.feishu_change(&a, "bind", "app", "").await.unwrap();
        for (id, text) in [
            ("bind", code["code"].as_str().unwrap()),
            ("incoming", "test"),
        ] {
            let event=Incoming::parse("app",&json!({"header":{"app_id":"app","tenant_key":"tenant","event_type":"im.message.receive_v1"},"event":{
 "sender":{"tenant_key":"tenant","sender_type":"user","sender_id":{"open_id":"alice"}},
 "message":{"chat_type":"p2p","chat_id":"direct","message_id":id,"content":json!({"text":text}).to_string()}}}),false).unwrap();
            assert!(
                tx.feishu_receive(&event, Some(&a), target.wid)
                    .await
                    .unwrap()
            );
        }
        tx.commit().await.unwrap();
        let job = JOBS.iter().find(|j| j.name == "feishu.router").unwrap();
        (job.run)(jobs::Run {
            context: ctx.clone(),
            state: state.clone(),
            fence,
            stop: state.shutdown.child_token(),
            phase: jobs::Phase::Tick,
        })
        .await
        .unwrap();
        let (status,id,binding):(String,String,i64)=sqlx::query_as("SELECT state,receipt_id,binding_version FROM control.feishu_router_inbox WHERE message_id='incoming'").fetch_one(&db.admin).await.unwrap();
        assert_eq!((status, id), ("routed".into(), "committed".into()));
        let scope = core_wire::domains::shared_feishu::Scope {
            app_id: "app".into(),
            actor_open_id: "alice".into(),
            tenant_key: "tenant".into(),
            chat_id: "direct".into(),
            group: false,
            binding_version: binding,
            identity_version: 1,
        };
        let link = Link::new(target, 1, key(12), key(11), &internal.to_string()).unwrap();
        assert_eq!(
            link.post::<_, Value>(COMMAND, &Command::Check(scope))
                .await
                .unwrap()["ok"],
            true
        );
        let digest = core_domain::legacy_digest::hash("0123456789012345678901");
        let scan = core_wire::domains::shared_feishu::ScanRoute {
            digest: digest.clone(),
            expires: now() + 60000,
        };
        for _ in 0..2 {
            let result = link
                .post::<_, Value>(core_wire::domains::shared_feishu::REGISTER_SCAN, &scan)
                .await
                .unwrap();
            assert_eq!(result["ok"], true);
        }
        assert_eq!(
            f.g.read()
                .await
                .unwrap()
                .resource_route("feishu_scan", &digest)
                .await
                .unwrap()
                .destination,
            target
        );
        state.shutdown.cancel();
        internal_server.abort();
        callback.abort();
    }
    isolated(run).await
}

// D01 legacy-public.tsv c2fd00f8f. Each account handler must require
// credentials, including in the absence of a browser cookie.
#[tokio::test]
async fn legacy_shared_feishu_routes_reach_the_account_handler() {
    async fn scenario(db: Database) {
        let f = fixture(&db).await;
        let (public, _) = f.g.clone().install(CancellationToken::new());
        let target = f.g.network.main();
        let state = public
            .with_shared_feishu(Arc::new(SharedFeishu {
                primary: target.wid,
                app: Some("app".into()),
                managed: true,
                links: vec![Link::new(target, 1, key(11), key(12), "127.0.0.1:1").unwrap()],
                cipher: WorkspaceCipher::from_root(&[8; 32], None).unwrap(),
                authority: Arc::new(Permit(target)),
            }))
            .unwrap();
        let router = crate::http::router(crate::domains::REGISTRY, state);
        for (method, path) in [
            ("GET", "/api/feishu/accounts"),
            ("POST", "/api/feishu/accounts/bind"),
            ("POST", "/api/feishu/accounts/claim"),
            ("POST", "/api/feishu/accounts/unbind"),
        ] {
            let req = HttpRequest::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap();
            assert_eq!(
                router.clone().oneshot(req).await.unwrap().status(),
                401,
                "{method} {path}"
            );
        }
    }
    isolated(scenario).await
}

fn shared_config(target: RouteTarget, app: Option<&str>) -> SharedFeishu {
    SharedFeishu {
        primary: target.wid,
        app: app.map(str::to_owned),
        managed: true,
        links: vec![Link::new(target, 1, key(11), key(12), "127.0.0.1:1").unwrap()],
        cipher: WorkspaceCipher::from_root(&[8; 32], None).unwrap(),
        authority: Arc::new(Permit(target)),
    }
}

#[tokio::test]
async fn workspace_channel_keys_are_unique_in_both_directions() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let target = f.g.network.main();
        let peer = RouteTarget {
            wid: sqlx::query_scalar("SELECT wid FROM control.workspace WHERE legacy_key='legacy'")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            target: core_wire::internal::Target::Legacy,
        };
        let (public, _) = f.g.clone().install(CancellationToken::new());
        for (outbound, inbound) in [(11, 14), (12, 14), (13, 11), (13, 12), (13, 14)] {
            let mut cfg = shared_config(target, Some("app"));
            cfg.links
                .push(Link::new(peer, 1, key(outbound), key(inbound), "127.0.0.1:1").unwrap());
            let result = public.clone().with_shared_feishu(Arc::new(cfg));
            if (outbound, inbound) == (13, 14) {
                assert!(result.is_ok())
            } else {
                assert!(matches!(result, Err(CoreError::Invalid)))
            }
        }
    })
    .await
}

#[tokio::test]
async fn no_shared_app_still_serves_private_scans_and_authenticates_accounts() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let target = f.g.network.main();
        let (public, private) = f.g.clone().install(CancellationToken::new());
        let path = "/api/feishu/accounts";
        let missing = crate::http::router(crate::domains::REGISTRY, public.clone());
        run(
            &missing,
            HttpRequest::builder()
                .uri(path)
                .body(Body::empty())
                .unwrap(),
            401,
        )
        .await;
        run(&missing, req(path, "wrong", None), 401).await;
        assert!(
            public
                .clone()
                .with_shared_feishu(Arc::new(shared_config(target, Some("  "))))
                .is_err()
        );
        let cfg = Arc::new(shared_config(target, None));
        let state = public.with_shared_feishu(cfg.clone()).unwrap();
        let accounts = crate::http::router(crate::domains::REGISTRY, state.clone());
        assert_eq!(
            run(&accounts, req(path, "synthetic", None), 200).await.1,
            json!([])
        );
        let ctx = &f.g.ctx;
        let fence = ctx.claim(&f.g.store, &call()).await.unwrap();
        let connection = JOBS.iter().find(|j| j.name == "feishu.connection").unwrap();
        let next = (connection.run)(jobs::Run {
            context: ctx.clone(),
            state: state.clone(),
            fence,
            stop: state.shutdown.child_token(),
            phase: jobs::Phase::Tick,
        })
        .await
        .unwrap()
        .unwrap();
        assert!(next > tokio::time::Instant::now() + std::time::Duration::from_secs(250));
        let (listener, addr) = socket().await;
        let server = serve(
            listener,
            crate::internal_router(private.with_shared_feishu(cfg).unwrap()),
        );
        let link = Link::new(target, 1, key(12), key(11), &addr.to_string()).unwrap();
        let scan = core_wire::domains::shared_feishu::ScanRoute {
            digest: core_domain::legacy_digest::hash("synthetic-scan"),
            expires: now() + 60_000,
        };
        assert_eq!(
            link.post::<_, Value>(core_wire::domains::shared_feishu::REGISTER_SCAN, &scan)
                .await
                .unwrap()["ok"],
            true
        );
        assert_eq!(
            f.g.read()
                .await
                .unwrap()
                .resource_route("feishu_scan", &scan.digest)
                .await
                .unwrap()
                .destination,
            target
        );
        server.abort();
    })
    .await
}

async fn scan_clock(db: Database, offset: i64) {
    use core_wire::domains::shared_feishu::{REGISTER_SCAN, ScanRoute};
    let f = fixture(&db).await;
    let target = f.g.network.main();
    let (_, private) = f.g.clone().install(CancellationToken::new());
    let (listener, addr) = socket().await;
    let server = serve(
        listener,
        crate::internal_router(
            private
                .with_shared_feishu(Arc::new(shared_config(target, None)))
                .unwrap(),
        ),
    );
    let link = Link::new(target, 1, key(12), key(11), &addr.to_string()).unwrap();
    let start = now();
    let mut scan = ScanRoute {
        digest: "a".repeat(64),
        expires: start + 900_000 + offset,
    };
    assert_eq!(
        link.post::<_, Value>(REGISTER_SCAN, &scan).await.unwrap()["ok"],
        true
    );
    let expires:i64=sqlx::query_scalar("SELECT (extract(epoch FROM expires_at)*1000)::bigint FROM control.route WHERE kind='feishu_scan' AND digest=decode($1,'hex')").bind(&scan.digest).fetch_one(&db.admin).await.unwrap();
    assert!(expires <= now() + 900_000);
    if offset < 0 {
        assert_eq!(expires, scan.expires)
    } else {
        assert!(expires >= start + 900_000 && expires < scan.expires)
    }
    scan.digest = "B".repeat(64);
    assert!(link.post::<_, Value>(REGISTER_SCAN, &scan).await.is_err());
    scan.digest = "c".repeat(64);
    for expires in [now() - 1, now() + 940_000] {
        scan.expires = expires;
        assert!(link.post::<_, Value>(REGISTER_SCAN, &scan).await.is_err());
    }
    server.abort();
}
#[tokio::test]
async fn scan_accepts_a_workspace_clock_ahead_but_caps_the_route() {
    isolated(|db| scan_clock(db, 20_000)).await
}
#[tokio::test]
async fn scan_preserves_the_expiry_from_a_workspace_clock_behind() {
    isolated(|db| scan_clock(db, -20_000)).await
}

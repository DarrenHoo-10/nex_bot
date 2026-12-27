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

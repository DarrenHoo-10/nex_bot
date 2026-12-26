use super::*;
use core_domain::domains::external_bots::Response as Output;
use core_domain::domains::todos::Pending;
use core_domain::{
    access::{Grant, GrantVerifier, Session, SignedEnvelope, Verification, WorkspaceContext},
    ports::{Authorize, Call},
};
use core_store::postgres::fixture::{Database, call, isolated};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
struct Owner(Uuid, Principal);
impl GrantVerifier for Owner {
    async fn verify(&self, req: Verification<'_>, _: &Call) -> Result<Grant> {
        Ok(req.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            self.1.clone(),
            Default::default(),
            1,
            matches!(self.1, Principal::User(_)).then_some(Session {
                id: "owner".into(),
                version: 1,
            }),
        ))
    }
}
async fn context(wid: Uuid, principal: Principal) -> WorkspaceContext {
    let owner = matches!(principal, Principal::User(_));
    let raw = serde_json::to_vec(&RouteEnvelope {
        version: ROUTE_VERSION,
        wid,
        target: Target::Workspace,
        route: "POST /fixture".into(),
        session_id: owner.then_some("owner".into()),
        session_version: owner.then_some(1),
        cut_epoch: 1,
        request_id: Uuid::new_v4(),
        deadline: i64::MAX,
        nonce: "test".into(),
    })
    .expect("request");
    Owner(wid, principal)
        .check(
            SignedEnvelope {
                raw: &raw,
                signature: b"fixture",
            },
            "POST",
            RouteId("/fixture"),
            &call(),
        )
        .await
        .expect("authorized")
}

use crate::http::{Config, RequestAuth};
use axum::{
    body::{Body, to_bytes},
    http::{Request as Http, request::Parts},
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
struct Fake {
    connected: bool,
}
impl RequestAuth for Owner {
    fn authorize<'a>(
        &'a self,
        _: RouteId,
        _: &'a Parts,
        _: &'a Call,
    ) -> futures_util::future::BoxFuture<'a, Result<WorkspaceContext>> {
        Box::pin(async move { Ok(context(self.0, self.1.clone()).await) })
    }
}
mod organizer_flow;
impl Runtime<PgWrite> for Fake {
    fn organizer(&self, _: organizer::Domain) -> Option<&dyn organizer::Sources<PgWrite>> {
        self.connected.then_some(self)
    }
    fn directory<'a>(&'a self, _: &'a mut PgWrite, _: Directory<'a>) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn lifecycle<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: Lifecycle<'a>,
    ) -> Pending<'a, Option<Created>> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn machine<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
    ) -> Pending<'a, Option<(String, String)>> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn device<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Pending<'a, Option<Device>> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn mail<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, op: Mail<'a>) -> Pending<'a, Value> {
        Box::pin(async move {
            assert!(matches!(op, Mail::Unread { after: 0 }));
            Ok(json!({"count":0,"seq":0}))
        })
    }
    fn resource<'a>(&'a self, _: &'a mut PgWrite, _: Resource<'a>) -> Pending<'a, Output> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn result<'a>(&'a self, _: &'a mut PgWrite, _: &'a Bot, _: &'a str) -> Pending<'a, Output> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
impl net::Transport for Fake {
    fn fetch<'a>(&'a self, r: net::Fetch<'a>) -> Pending<'a, net::Received> {
        Box::pin(async move {
            assert_eq!(r.method, "GET");
            Ok(net::Received {
                status: 200,
                location: None,
                content_type: "text/plain".into(),
                text: "ok".into(),
                truncated: false,
            })
        })
    }
    fn resolve<'a>(&'a self, host: &'a str) -> Pending<'a, Vec<std::net::IpAddr>> {
        Box::pin(async move {
            assert_eq!(host, "fixture.example");
            Ok(vec!["1.1.1.1".parse().expect("ip")])
        })
    }
    fn post<'a>(&'a self, r: net::Post<'a>) -> Pending<'a, u16> {
        Box::pin(async move {
            assert_eq!(r.addresses.len(), 1);
            let t = r
                .signature
                .strip_prefix("t=")
                .expect("time")
                .split(',')
                .next()
                .expect("timestamp")
                .parse()
                .expect("seconds");
            assert_eq!(r.signature, net::signature(b"fixture", t, r.raw));
            Ok(204)
        })
    }
}
#[tokio::test]
async fn protected_routes_long_poll_revocation_and_mcp() {
    async fn scenario(db: Database) {
        assert_eq!(ROUTES.len(), 46);
        let store = db.store().await;
        let actor = Principal::ExternalBot("b".into());
        let ctx = context(db.wid, actor.clone()).await;
        let f = ctx.claim(&store, &call()).await.expect("fence");
        db.seed(&store,&ctx,&f,&format!("INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status) VALUES(app.current_wid(),'b','personal','local-owner','active');
 INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,signal_key_hash,created_at,updated_at) VALUES(app.current_wid(),'b','muse','{}','{}',1,1);",sha("nbext_fixture"),sha("nbsig_test"))).await;
        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "fixture".into(),
                now: SystemTime::now,
            },
            store.clone(),
            Arc::new(Owner(db.wid, actor)),
        )
        .with_service(VaultKey::from_root(&[9; 32], None).expect("key"))
        .with_service(External {
            port: Box::new(Fake { connected: true }),
            transport: Box::new(Fake { connected: true }),
            origin: "https://test.example".into(),
            groups: None,
            signals: Signals::default(),
        });
        let key = state.service::<VaultKey>().expect("key");
        let encrypted = key.encrypt("fixture").expect("synthetic");
        db.seed(&store,&ctx,&f,&format!("UPDATE app.external_bots SET wake_status='active',wake_url='https://fixture.example/notify',wake_secret_enc='{encrypted}' WHERE wid=app.current_wid()")).await;
        let owner = context(db.wid, Principal::User("local-owner".into())).await;
        let ext = state.service::<External>().expect("port");
        let mut tx = store.write(&owner, &f).await.expect("tx");
        let Output::Pending(ticket) = tx
            .external_owner(&ext.services(&key), Op::Wake, &json!({"botId":"b"}))
            .await
            .expect("queue")
        else {
            panic!("outbox")
        };
        tx.commit().await.expect("queued");
        let mut tx = store.write(&ctx, &f).await.expect("fetch");
        let Output::Pending(fetch_ticket) = tx
            .external_api(
                &ext.services(&key),
                &sha("nbext_fixture"),
                &Request {
                    op: Op::Fetch,
                    object: String::new(),
                    sub: String::new(),
                    data: json!({"url":"https://fixture.example/text"}),
                },
            )
            .await
            .expect("fetch")
        else {
            panic!("ticket")
        };
        tx.commit().await.expect("fetch saved");
        let run = jobs::Run {
            state: state.clone(),
            context: context(db.wid, Principal::Job(WAKE.into())).await,
            fence: f.clone(),
            stop: CancellationToken::new(),
            phase: jobs::Phase::Tick,
        };
        (JOBS
            .iter()
            .find(|job| job.name == WAKE)
            .expect("wake worker")
            .run)(run)
        .await
        .expect("mock webhook");
        let mut tx = store.write(&ctx, &f).await.expect("read");
        let response = tx
            .external_fetch_result(&ext.services(&key), &fetch_ticket, &sha("nbext_fixture"))
            .await
            .expect("response")
            .expect("ready");
        assert_eq!(response["text"], "ok");
        tx.commit().await.expect("end");
        let mut tx = store.write(&owner, &f).await.expect("tx");
        assert_eq!(
            tx.wake_result(&ticket, None)
                .await
                .expect("result")
                .expect("delivery")["ok"],
            true
        );
        tx.commit().await.expect("done");
        let app = crate::router(state.clone());
        let http = async |method: &str, route: &str, header: &str, value: &str, body: &str| {
            let r = app
                .clone()
                .oneshot(
                    Http::builder()
                        .method(method)
                        .uri(route)
                        .header(header, value)
                        .body(Body::from(body.to_string()))
                        .expect("request"),
                )
                .await
                .expect("response");
            let status = r.status().as_u16();
            let bytes = to_bytes(r.into_body(), 65536).await.expect("body");
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        };
        let rpc = async |body: &str| {
            http(
                "POST",
                "/api/ext/v1/mcp",
                "authorization",
                "Bearer nbext_fixture",
                body,
            )
            .await
        };
        let (s, v) = rpc(r#"{"method":"tools/list","id":12}"#).await;
        assert_eq!(s, 200);
        assert_eq!(v["result"]["tools"].as_array().expect("catalog").len(), 36);
        assert_eq!(
            rpc(r#"{"method":"notifications/initialized"}"#).await.0,
            202
        );
        assert_eq!(
            http(
                "GET",
                "/api/ext/v1/me",
                "authorization",
                "Bearer nbsig_test",
                ""
            )
            .await
            .0,
            401
        );
        let poll = http(
            "GET",
            "/api/ext/v1/signal?wait=20",
            "x-nexbot-signal-key",
            "nbsig_test",
            "",
        );
        let revoke = async {
            let signals = state.service::<External>().expect("signals");
            loop {
                if !signals.signals.0.lock().expect("slots").is_empty() {
                    break;
                }
                sleep(Duration::from_millis(10)).await
            }
            db.seed(
                &store,
                &ctx,
                &f,
                "UPDATE app.external_bots SET signal_key_hash=NULL WHERE wid=app.current_wid()",
            )
            .await;
        };
        let ((status, _), ()) =
            timeout(Duration::from_secs(3), async { tokio::join!(poll, revoke) })
                .await
                .expect("prompt revocation");
        assert_eq!(status, 401);
    }
    isolated(scenario).await;
}

#[tokio::test]
async fn stop_releases_unsent_work_and_drains_only_started_transports() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Stopping {
        stop: CancellationToken,
        calls: Arc<AtomicUsize>,
        cancel_in_dns: bool,
        redirect: bool,
    }
    impl net::Transport for Stopping {
        fn resolve<'a>(&'a self, _: &'a str) -> Pending<'a, Vec<std::net::IpAddr>> {
            Box::pin(async move {
                assert!(!self.stop.is_cancelled());
                if self.redirect && self.calls.load(Ordering::SeqCst) > 0 {
                    // The first HTTP response has arrived. A shutdown during
                    // the next DNS lookup must preserve that response.
                    self.stop.cancel();
                    return std::future::pending().await;
                }
                if self.cancel_in_dns {
                    self.stop.cancel();
                }
                Ok(vec!["1.1.1.1".parse().unwrap()])
            })
        }
        fn post<'a>(&'a self, _: net::Post<'a>) -> Pending<'a, u16> {
            Box::pin(async move {
                assert!(!self.stop.is_cancelled());
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.stop.cancel();
                tokio::task::yield_now().await;
                Ok(204)
            })
        }
        fn fetch<'a>(&'a self, _: net::Fetch<'a>) -> Pending<'a, net::Received> {
            Box::pin(async move {
                assert!(!self.stop.is_cancelled());
                self.calls.fetch_add(1, Ordering::SeqCst);
                if !self.redirect {
                    self.stop.cancel();
                }
                tokio::task::yield_now().await;
                Ok(net::Received {
                    status: if self.redirect { 302 } else { 200 },
                    location: self.redirect.then(|| "/next".into()),
                    content_type: "text/plain".into(),
                    text: "done".into(),
                    truncated: false,
                })
            })
        }
    }
    for (fetch, redirect) in [(false, false), (true, false), (true, true)] {
        isolated(move |db| async move {
            let store = db.store().await;
            let actor = Principal::ExternalBot("b".into());
            let ctx = context(db.wid, actor.clone()).await;
            let fence = ctx.claim(&store,&call()).await.unwrap();
            let key = VaultKey::from_root(&[9;32],None).unwrap();
            let encrypted = key.encrypt("fixture").unwrap();
            let token=sha("nbext_fixture");
            db.seed(&store,&ctx,&fence,&format!(
                "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
                 INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');
                 INSERT INTO app.external_bots(wid,bot_id,platform,token_hash,created_at,updated_at,wake_status,wake_url,wake_secret_enc)
                 VALUES(app.current_wid(),'b','muse','{token}',1,1,'active','https://fixture.example/notify','{encrypted}')"
            )).await;
            let calls=Arc::new(AtomicUsize::new(0));
            let worker=JOBS.iter().find(|j|j.name==WAKE).unwrap().run;
            for stage in 0..3 {
                let stop = CancellationToken::new();
                let state=AppState::new(CancellationToken::new(),Config{core_id:"fixture".into(),now:SystemTime::now},store.clone(),Arc::new(Owner(db.wid,actor.clone())))
                    .with_service(VaultKey::from_root(&[9;32],None).unwrap())
                    .with_service(External{port:Box::new(Fake{connected:true}),transport:Box::new(Stopping{stop:stop.clone(),calls:calls.clone(),cancel_in_dns:stage==1,redirect}),origin:"https://test.example".into(),groups:None,signals:Signals::default()});
                if stage==0 {
                    let ext=state.service::<External>().unwrap();
                    let owner=context(db.wid,Principal::User("local-owner".into())).await;
                    let mut tx=store.write(if fetch {&ctx} else {&owner},&fence).await.unwrap();
                    let output=if fetch {
                        tx.external_api(&ext.services(&key),&token,&Request {op:Op::Fetch,object:String::new(),sub:String::new(),data:json!({"url":"https://fixture.example/text"})}).await.unwrap()
                    } else {
                        tx.external_owner(&ext.services(&key),Op::Wake,&json!({"botId":"b"})).await.unwrap()
                    };
                    assert!(matches!(output,Output::Pending(_)));
                    tx.commit().await.unwrap();
                    stop.cancel();
                }
                worker(jobs::Run{state,context:context(db.wid,Principal::Job(WAKE.into())).await,fence:fence.clone(),stop:stop.clone(),phase:jobs::Phase::Tick}).await.unwrap();
                assert!(stop.is_cancelled());
                let row:(String,i32,bool)=sqlx::query_as(
                    "SELECT o.state,o.attempts,x.result IS NOT NULL FROM app.outbox o JOIN app.external_wakes x ON x.wid=o.wid AND x.id=o.payload_ref WHERE o.kind=$1"
                ).bind(WAKE).fetch_one(&db.admin).await.unwrap();
                assert_eq!(calls.load(Ordering::SeqCst),usize::from(stage==2));
                assert_eq!(row,if stage==2{("sent".into(),1,true)}else{("ready".into(),0,false)});
                if fetch && stage==2 {
                    let result:Value=sqlx::query_scalar("SELECT result FROM app.external_wakes WHERE kind='fetch'")
                        .fetch_one(&db.admin).await.unwrap();
                    let body:Value=serde_json::from_str(&key.decrypt(result["response"].as_str().unwrap()).unwrap()).unwrap();
                    assert_eq!(body["status"],if redirect {302}else{200});
                    assert_eq!(body["url"],"https://fixture.example/text");
                    assert_eq!(body["text"],"done");
                }
            }
        }).await;
    }
}

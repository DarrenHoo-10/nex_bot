use super::*;
use crate::{
    domains::identity::{
        Backend, Bindings, Endpoint, Network, ProtectionLog, ProviderClient, job_context,
    },
    http,
};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::Request,
};
use core_domain::domains::identity::{
    DeviceSnapshot, Devices, IdentityChanges, Key, LegacyAccounts, LegacyGrant, Pending, Vault,
};
use core_store::postgres::fixture::{call, isolated};
use core_wire::domains::identity::{Client, Login, Upstream};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

struct Dependencies;
impl Devices for Dependencies {
    fn list<'a>(&'a self, _: &'a [Client], _: &'a str, _: &'a Call) -> Pending<'a, Value> {
        Box::pin(async { Ok(json!([])) })
    }
    fn login<'a>(&'a self, _: Option<&'a str>, _: &'a Call) -> Pending<'a, DeviceSnapshot> {
        Box::pin(async {
            Ok(DeviceSnapshot {
                online: Default::default(),
                name: None,
            })
        })
    }
}
impl LegacyAccounts for Dependencies {
    fn prepare_refresh<'a>(
        &'a self,
        _: Uuid,
        _: &'a Session,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, Login> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn confirm_refresh<'a>(
        &'a self,
        _: Uuid,
        _: &'a Session,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn logout<'a>(&'a self, _: Uuid, _: &'a Session, _: &'a Call) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn quarantine<'a>(&'a self, _: Uuid, _: Uuid, _: bool, _: &'a Call) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn enroll<'a>(&'a self, _: Uuid, _: &'a str, _: &'a str, _: &'a Call) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn accept<'a>(&'a self, _: LegacyGrant<'a>, _: &'a Call) -> Pending<'a, Login> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn prepare_revoke<'a>(
        &'a self,
        _: Uuid,
        _: &'a Session,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn prepare_delete<'a>(
        &'a self,
        _: Uuid,
        _: Uuid,
        _: &'a Session,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, Upstream> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}
impl IdentityChanges for Dependencies {
    fn deliver<'a>(
        &'a self,
        _: &'a core_domain::domains::identity::Change,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}
struct Target(Uuid);
impl Transfer for Target {
    fn accept<'a>(&'a self, wid: Uuid, session: &'a str, grant: &'a Value) -> Reply<'a, String> {
        Box::pin(async move {
            assert_eq!(wid, self.0);
            assert!(Uuid::parse_str(session).is_ok());
            assert_eq!(grant["subject"], "u");
            assert!(grant.get("extra").is_none());
            Ok("b".into())
        })
    }
    fn verify<'a>(
        &'a self,
        wid: Uuid,
        _: &'a Session,
        issuer: &'a str,
        subject: &'a str,
    ) -> Reply<'a, String> {
        Box::pin(async move {
            assert_eq!((wid, issuer, subject), (self.0, "iss", "u"));
            Ok("b".into())
        })
    }
}
// Exercise the body limit and parsing used by the generic D02 route.
async fn forward(
    State(state): State<AppState>,
    req: Request<Body>,
) -> std::result::Result<Body, ApiError> {
    let api = state.service::<FinanceEdge>()?;
    let gateway = state.service::<Arc<Gateway>>()?;
    let selected = req.headers()["authorization"]
        .to_str()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap()
        .to_string();
    let grant = api
        .authorize_proxy(&gateway, &state, &selected, req, |_| Ok(()))
        .await?;
    assert!(!grant.request.headers().contains_key("cookie"));
    assert!(!grant.request.headers().contains_key("authorization"));
    api.recheck_proxy(&gateway, &grant.session, &grant.scope, |_| Ok(()))
        .await?;
    Ok(grant.request.into_body())
}

async fn proxy_checks(state: &AppState, gateway: &Gateway, token: &str) {
    let api = state.service::<FinanceEdge>().unwrap();
    let req = |path: &str| Request::get(path).body(Body::empty()).unwrap();
    let valid = "/api/agents/topics?bot=b";
    let Ok(grant) = api
        .authorize_proxy(gateway, state, token, req(valid), |digest| {
            assert_eq!(digest, hash(token));
            Ok(())
        })
        .await
    else {
        panic!("authorized finance session")
    };
    assert!(
        api.recheck_proxy(gateway, &grant.session, &grant.scope, |_| Ok(()))
            .await
            .is_ok()
    );
    assert!(
        api.recheck_proxy(gateway, &grant.session, "changed", |_| Ok(()))
            .await
            .is_err()
    );
    let mut changed = grant.session.clone();
    changed.version += 1;
    assert!(
        api.recheck_proxy(gateway, &changed, &grant.scope, |_| Ok(()))
            .await
            .is_err()
    );
    assert!(
        api.authorize_proxy(gateway, state, token, req(valid), |_| Err(
            CoreError::Unauthorized
        ))
        .await
        .is_err()
    );
    assert!(
        api.authorize_proxy(gateway, state, "ordinary", req(valid), |_| Ok(()))
            .await
            .is_err()
    );
    let upgrade = Request::get(valid)
        .header("upgrade", "websocket")
        .body(Body::empty())
        .unwrap();
    assert!(
        api.authorize_proxy(gateway, state, token, upgrade, |_| Ok(()))
            .await
            .is_err()
    );
    for path in [
        "/api/agents/topics?bot=other",
        "/api/agents/topics?bot=b&bot=other",
        "/api/devices/phone",
        "/api/wecom",
        "/api/finance/channel",
        "/api/state",
        "/api/events",
        "/api/finance/exchange",
    ] {
        assert!(matches!(
            api.authorize_proxy(gateway, state, token, req(path), |_| Ok(()))
                .await,
            Err(ApiError(CoreError::Identity { status: 403, .. }))
        ));
    }

    let routes = [
        Route::new("/api/agents/input", Timeout::Normal, || post(forward))
            .public()
            .body_limit(80),
        Route::new("/api/bots/model", Timeout::Normal, || post(forward)).public(),
        Route::new("/api/devices/phone", Timeout::Normal, || post(forward)).public(),
    ];
    let router = http::router(&[&routes], state.clone());
    for (path, body, status) in [
        (
            "/api/agents/input",
            r#"{ "botId" : "b", "content":"hi" }"#,
            200,
        ),
        ("/api/agents/input", r#"{"botId":"other"}"#, 403),
        ("/api/agents/input", r#"{"botId":"b","botId":"other"}"#, 403),
        ("/api/agents/input", r#"{"id":"b"}"#, 403),
        ("/api/agents/input", "{", 400),
        (
            "/api/agents/input",
            "                                                                                     {}",
            400,
        ),
        ("/api/bots/model", r#"{"id":"b"}"#, 200),
        ("/api/bots/model", r#"{"botId":"b"}"#, 403),
        ("/api/devices/phone", "{", 403),
    ] {
        let res = router
            .clone()
            .oneshot(
                Request::post(path)
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {token}"))
                    .header("cookie", "nex=fixture")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), status, "{path}");
        if body.len() > 80 {
            let bytes = to_bytes(res.into_body(), 256).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap()["error"],
                "请求过大"
            );
        } else if status == 200 {
            assert_eq!(
                to_bytes(res.into_body(), 256).await.unwrap().as_ref(),
                body.as_bytes()
            );
        }
    }
    let mut tx = gateway.write(&call()).await.unwrap();
    tx.block_credential(&hash(token), grant.session.version)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(
        api.recheck_proxy(gateway, &grant.session, &grant.scope, |_| Ok(()))
            .await
            .is_err()
    );
    assert!(
        api.authorize_proxy(gateway, state, token, req(valid), |_| Ok(()))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn edge_redeems_once_and_routes_only_the_finance_bot() {
    isolated(|db|async move{
        let dir=std::env::temp_dir().join(format!("d21-{}",Uuid::new_v4()));
        let builder=std::fs::DirBuilder::new();
        #[cfg(unix)] let mut builder=builder;
        #[cfg(unix)]{
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir).unwrap();
        let primary=sqlx::query_scalar("SELECT wid FROM control.workspace WHERE legacy_key='two'").fetch_one(&db.admin).await.unwrap();
        let store=db.edge_store().await;
        let ctx=job_context(db.wid,1,&call()).await.unwrap();
        let fence=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO control.users VALUES(app.current_wid(),'local-owner','owner','active',1,1,NULL,NULL);
        INSERT INTO control.workspaces VALUES(app.current_wid(),'personal','old-core',1,'local-owner','test','active',1,1);
        INSERT INTO control.memberships VALUES(app.current_wid(),'personal','local-owner','active',1,1);
        INSERT INTO control.external_identities VALUES(app.current_wid(),'ext','local-owner','native-v1','iss','u','active',1,NULL);
        INSERT INTO control.identity_provider VALUES(app.current_wid(),1,'nex-user','iss','Test','ext',TRUE,1);").await;
        db.seed(&store,&ctx,&fence,"INSERT INTO control.identity(wid,issuer,subject,target_wid,verified_at,version)
            VALUES(app.current_wid(),'iss','old',app.current_wid(),now(),1)").await;
        let calls=Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed=calls.clone();
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr=listener.local_addr().unwrap();
        let server=tokio::spawn(async move{
            let fake=Router::new().route("/api/v1/finance/session-exchanges/redeem",post(|Json(req):Json<Value>|async move{
                if req["code"]=="legacy" {
                    return Ok(Json(json!({"issuer":"iss","subject":"old","instanceId":"i","coreId":"core","delegationId":"legacy-id",
                        "expiresAt":now()+60000,"delegationToken":"test-old-grant","refreshToken":"test-old-refresh"})))
                }
                if req["code"]=="throttle" {
                    return Err(axum::http::StatusCode::TOO_MANY_REQUESTS);
                }
                if req["code"]=="offline" {
                    return Err(axum::http::StatusCode::SERVICE_UNAVAILABLE);
                }
                assert_eq!(req,json!({"code":"code","coreId":"core"}));
                Ok(Json(json!({"issuer":"iss","subject":"u","instanceId":"i","coreId":"core","delegationId":"g","expiresAt":now()+60000,"delegationToken":"grant","refreshToken":"refresh","extra":"private"})))
            })).layer(axum::middleware::from_fn(move |request:axum::extract::Request,next:axum::middleware::Next|{
                observed.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
                async move{next.run(request).await}
            }));
            axum::serve(listener,fake).await.unwrap();
        });
        let gateway=channel_gateway(store,ctx,primary,db.cut,addr,&dir);
        let stock=Stock::new(&format!("http://{addr}"),"x".repeat(32),"i".into(),"core".into(),None).unwrap();
        let (state,internal_state)=gateway.clone().install(CancellationToken::new());
        check_signed_edge_service(internal_state,primary).await;
        let state=state.with_service(FinanceEdge{primary,stock,transfer:Arc::new(Target(primary))});
        let router=http::router(&[ROUTES],state.clone());
        let req=||Request::post("/api/finance/exchange").header("content-type","application/json").header("authorization",format!("Bearer {}","x".repeat(32)));
        let missing = req().body(Body::from(r#"{"instanceId":"i"}"#)).unwrap();
        assert_eq!(router.clone().oneshot(missing).await.unwrap().status(),400);
        for (code,status) in [("throttle",429),("offline",503)]{
            let send=|close:bool|{
                let mut body=json!({"instanceId":"i","code":code});
                if close{body["closeUnknown"]=json!(true)}
                router.clone().oneshot(req().body(Body::from(body.to_string())).unwrap())
            };
            assert_eq!(send(false).await.unwrap().status(),status);
            let digest=hash(code);
            let state=||sqlx::query_scalar::<_,String>("SELECT state FROM control.finance_exchange WHERE digest=$1")
                .bind(&digest).fetch_one(&db.admin);
            assert_eq!(state().await.unwrap(),"unknown");
            assert_eq!(send(false).await.unwrap().status(),409);
            assert_eq!(send(true).await.unwrap().status(),200);
            assert_eq!(state().await.unwrap(),"closed");
            assert_eq!(send(false).await.unwrap().status(),409);
        }
        // The old target receives neither credential. Only one redeem may
        // reach Stock, even if the client replays the same one-use code.
        let old=||router.clone().oneshot(req().body(Body::from(r#"{"instanceId":"i","code":"legacy"}"#)).unwrap());
        let before=calls.load(std::sync::atomic::Ordering::SeqCst);
        let response=old().await.unwrap();
        assert_eq!(response.status(),403);
        let denied:Value=serde_json::from_slice(&to_bytes(response.into_body(),2048).await.unwrap()).unwrap();
        assert_eq!(denied,json!({"error":"该账号暂不支持从 Stock 登录"}));
        assert_eq!(old().await.unwrap().status(),409);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst),before+1);
        let clean:bool=sqlx::query_scalar("SELECT NOT EXISTS(SELECT FROM control.user_sessions)
          AND NOT EXISTS(SELECT FROM app.stock_finance_sessions)
          AND NOT EXISTS(SELECT FROM app.stock_finance_bindings)
          AND NOT EXISTS(SELECT FROM control.finance_exchange f WHERE to_jsonb(f)::text LIKE '%test-old-%')
          AND NOT EXISTS(SELECT FROM app.audit_records a WHERE to_jsonb(a)::text LIKE '%test-old-%')")
          .fetch_one(&db.admin).await.unwrap();
        assert!(clean);
        let payload=||Body::from(r#"{"instanceId":"i","code":"code"}"#);
        let response=router.clone().oneshot(req().header("origin","https://example.org").body(payload()).unwrap()).await.unwrap();
        assert_eq!(response.status(),403);
        let response=router.clone().oneshot(req().body(payload()).unwrap()).await.unwrap();
        assert_eq!(response.status(),200);
        let v:Value=serde_json::from_slice(&to_bytes(response.into_body(),2048).await.unwrap()).unwrap();
        assert_eq!(v["botId"],"b");
        assert_eq!(v.as_object().unwrap().len(),3);
        let token=s(&v["token"]);
        assert!(token.starts_with("stock_"));
        proxy_checks(&state,&gateway,token).await;
        let replay=router.oneshot(req().body(payload()).unwrap()).await.unwrap();
        assert!(!replay.status().is_success());
        server.abort();
        drop(gateway);
        std::fs::remove_dir_all(dir).unwrap();
    }).await
}

#[test]
fn failed_cleanup_preserves_the_original_exchange_error_only_on_conflict() {
    let original = error(429, "请求过于频繁");
    assert_eq!(
        settle_exchange::<()>(Err(original.clone()), Err(CoreError::Conflict)),
        Err(original.clone())
    );
    assert_eq!(
        settle_exchange::<()>(Err(original), Err(CoreError::Busy)),
        Err(CoreError::Busy)
    );
    assert_eq!(
        settle_exchange(Ok(()), Err(CoreError::Conflict)),
        Err(CoreError::Conflict)
    );
}

#[tokio::test]
async fn stock_version_conflict_is_distinct_from_receiver_still_running() {
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let stock = Stock::new(&origin, "x".repeat(32), "i".into(), "core".into(), None).unwrap();
    let server = tokio::spawn(async move {
        let fake = Router::new().route(
            "/api/v1/finance/channels/feishu",
            post(|Json(body): Json<Value>| async move {
                (
                    axum::http::StatusCode::CONFLICT,
                    Json(json!({"detail":{"error":body["reason"]}})),
                )
            }),
        );
        axum::serve(listener, fake).await.unwrap();
    });
    for reason in [VERSION_CONFLICT, "OLD_RECEIVER_RUNNING"] {
        let err = stock
            .request(
                "channels/feishu",
                Some(json!({"reason":reason})),
                Auth::Service,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err == version_conflict(), reason == VERSION_CONFLICT);
    }
    server.abort();
}

async fn check_signed_edge_service(state: AppState, wid: Uuid) {
    use core_domain::domains::identity::envelope;
    use core_wire::{
        domains::identity::{ENVELOPE, SIGNATURE},
        internal::{RouteTarget, Target},
    };
    let router = crate::internal_router(state);
    let body = json!({"issuer":"iss","subject":"u","session":null}).to_string();
    let proof = || {
        let mut env = envelope(
            RouteTarget {
                wid,
                target: Target::Workspace,
            },
            1,
            Uuid::new_v4(),
            None,
            format!("POST {}", wire::ACTIVE),
            wire::ACTIVE,
        )
        .unwrap();
        let (salt, path) = env.nonce.split_once('.').unwrap();
        env.nonce = format!("{salt}~service~{}.{path}", wire::digest(body.as_bytes()));
        Key::new(&[3; 32]).unwrap().sign(&env).unwrap().encode()
    };
    let request = |path: &str, (raw, sig): &(String, String), bytes: String| {
        router.clone().oneshot(
            Request::post(path)
                .header(ENVELOPE, raw)
                .header(SIGNATURE, sig)
                .header("content-type", "application/json")
                .body(Body::from(bytes))
                .unwrap(),
        )
    };
    let signed = proof();
    assert!(
        !request(wire::REVOKE, &signed, body.clone())
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert_eq!(
        request(wire::ACTIVE, &signed, body.clone())
            .await
            .unwrap()
            .status(),
        200
    );
    assert!(
        !request(wire::ACTIVE, &signed, body.clone())
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert_eq!(
        request(wire::ACTIVE, &proof(), body.clone() + " ")
            .await
            .unwrap()
            .status(),
        403
    );
}

pub(crate) fn channel_gateway(
    store: core_store::postgres::PgStore,
    ctx: core_domain::access::WorkspaceContext,
    primary: Uuid,
    cut: Uuid,
    addr: std::net::SocketAddr,
    dir: &std::path::Path,
) -> Arc<Gateway> {
    let key = |n| Key::new(&[n; 32]).unwrap();
    let backend = |n| Backend::new(Endpoint::Loopback(addr), key(n), 1).unwrap();
    let network = Network::new(
        primary,
        1,
        Default::default(),
        backend(1),
        backend(2),
        key(3),
        &[],
    )
    .unwrap();
    let bindings = Bindings {
        events: Arc::new(Dependencies),
        devices: Arc::new(Dependencies),
        legacy: Arc::new(Dependencies),
        protection: ProtectionLog::open(dir, cut, ctx.wid()).unwrap(),
        index_key: key(4),
    };
    Arc::new(
        Gateway::new(
            store,
            ctx,
            network,
            ProviderClient::new(None).unwrap(),
            Vault::new(&[7; 32], None).unwrap(),
            ("core", "https://example.org"),
            bindings,
        )
        .unwrap(),
    )
}

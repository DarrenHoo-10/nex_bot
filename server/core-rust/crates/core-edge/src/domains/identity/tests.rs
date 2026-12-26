use super::*;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request as HttpRequest},
};
use core_domain::access::{Principal, Session};
use core_service::{
    domains::identity::{EdgeEndpoint, WorkspaceAuth},
    http as wh,
};
use core_store::postgres::fixture::{Database, call, isolated};
use core_wire::domains::identity::{Client, ENVELOPE, SIGNATURE};
use std::net::SocketAddr;
use tokio::{net::TcpListener, task::JoinHandle};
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
async fn socket() -> (TcpListener, SocketAddr) {
    let s = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = s.local_addr().unwrap();
    (s, addr)
}
fn serve(listener: TcpListener, router: Router) -> JoinHandle<()> {
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() })
}
fn key(b: u8) -> Key {
    Key::new(&[b; 32]).unwrap()
}
struct Fixture {
    g: Arc<Gateway>,
    public: Router,
    private: Router,
    workspace: Router,
    servers: Vec<JoinHandle<()>>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for h in &self.servers {
            h.abort()
        }
    }
}
fn registration_reply(data: Value, code: bool) -> (axum::http::StatusCode, Json<Value>) {
    use axum::http::StatusCode;
    let email = data["email"].as_str().unwrap_or_default();
    let invited = email == "invited@example.org";
    if email == "closed@example.org" {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"registration_unavailable"})),
        );
    }
    if invited && data["invite"] != "ABCD-2345-XYZA-6723-PQRS" {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error":"invalid_invite"})),
        );
    }
    let mut expected = json!({"email":email});
    if !code {
        expected["displayName"] = json!("Dev");
        expected["code"] = json!("123456");
        expected["password"] = json!("synthetic");
    }
    if invited {
        expected["invite"] = data["invite"].clone();
    }
    if data != expected {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"invalid_request"})),
        );
    }
    (
        StatusCode::OK,
        Json(json!({"status":if code{"accepted"}else{"registered"}})),
    )
}
async fn fixture(db: &Database) -> Fixture {
    let (issuer, addr) = socket().await;
    let (edge, internal) = socket().await;
    let (w, workspace_addr) = socket().await;
    let (n, node) = socket().await;
    let primary: Uuid =
        sqlx::query_scalar("SELECT wid FROM control.workspace WHERE legacy_key='two'")
            .fetch_one(&db.admin)
            .await
            .unwrap();
    let w_ctx = core_store::test_support::workspace(primary, 1).0;
    let w_fence = w_ctx.claim(&db.other, &call()).await.unwrap();
    db.seed(
        &db.other,
        &w_ctx,
        &w_fence,
        "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
    )
    .await;
    let legacy = Uuid::new_v4();
    sqlx::query("INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id) VALUES($1,'legacy','legacy','core')").bind(legacy).execute(&db.admin).await.unwrap();

    let mut provider = ProviderClient::new(Some(&[9; 32])).unwrap();
    provider.base = format!("http://{addr}");
    let user = json!({"userId":"one","displayName":"Login name","isInternal":true});
    let user_reply = json!({"user":user,"csrfToken":"csrf"});
    let server = Router::new()
        .route(
            "/v1/nexbot/login",
            post(move || async move {
                (
                    [(
                        "set-cookie",
                        format!(
                            "nexbot_session=nexbot_{}; HttpOnly; Max-Age=6000000",
                            "1".repeat(64)
                        ),
                    )],
                    Json(user_reply),
                )
            }),
        )
        .route(
            "/v1/nexbot/session",
            get(move |h: HeaderMap| async move {
                assert!(h["cookie"].to_str().unwrap().starts_with("nexbot_session="));
                Json(json!({"user":user}))
            }),
        )
        .route(
            "/v1/nexbot/providers",
            get(|| async { Json(json!({"google":true})) }),
        )
        .route(
            "/v1/nexbot/register/code",
            post(|Json(data): Json<Value>| async move { registration_reply(data, true) }),
        )
        .route(
            "/v1/nexbot/register",
            post(|Json(data): Json<Value>| async move { registration_reply(data, false) }),
        )
        .route(
            "/v1/nexbot/account/methods",
            post(|| async { Json(json!({"canBind":true,"available":["apple","invalid"]})) }),
        );
    let vault = Vault::new(&[4; 32], None).unwrap();
    let s = Upstream {
        cookie: format!("nexbot_{}", "2".repeat(64)),
        subject: "one".into(),
        expires_at: now() + MONTH * 2,
        csrf: "csrf".into(),
        display_name: "test".into(),
        email: None,
        is_internal: false,
    };
    let store = db.edge_store().await;
    let ctx = job_context(db.wid, 1, &call()).await.unwrap();
    let fence = ctx.claim(&store, &call()).await.unwrap();
    let digest = hash("synthetic");
    let base = &provider.base;
    let cipher = vault.seal(&s).unwrap();
    db.seed(&store,&ctx,&fence,&format!("
 INSERT INTO control.users VALUES('{0}','local-owner','owner','active',1,1,NULL,'name@example.org');
 INSERT INTO control.workspaces VALUES('{0}','personal','old-core',1,'local-owner','test','active',1,1);
 INSERT INTO control.memberships VALUES('{0}','personal','local-owner','active',1,1);
 INSERT INTO control.external_identities VALUES('{0}','ext','local-owner','native-v1','{base}','one','active',1,NULL);
 INSERT INTO control.identity_provider VALUES('{0}',1,'nex-user','{base}','Test','ext',TRUE,1);
 INSERT INTO control.identity_secrets VALUES('{0}','identity-session:s','{cipher}');
 INSERT INTO control.user_sessions VALUES('{0}','s','personal','local-owner','{digest}','native-v1','ext','identity-session:s','native_status',5,2,{1},NULL,9);
 INSERT INTO control.identity VALUES('{0}','{base}','old','{legacy}',clock_timestamp(),NULL,1);
 ",db.wid,now()+MONTH)).await;
    let network = Network::new(
        primary,
        1,
        [legacy].into(),
        Backend::new(Endpoint::Loopback(workspace_addr), key(1), 10).unwrap(),
        Backend::new(Endpoint::Loopback(node), key(2), 10).unwrap(),
        key(3),
        &["/api/thing/{id}"],
    )
    .unwrap();

    let g = Arc::new(
        Gateway::new(
            store,
            ctx,
            network,
            provider,
            vault,
            ("core", "https://example.org"),
            Bindings {
                events: Arc::new(Dependencies),
                legacy: Arc::new(Dependencies),
                devices: Arc::new(Dependencies),
                protection: ProtectionLog::memory(db.cut),
                index_key: key(5),
            },
        )
        .unwrap(),
    );
    let (a, b) = g.clone().install(CancellationToken::new());
    let public = crate::router(a);
    let private = crate::internal_router(b);
    let auth = WorkspaceAuth {
        wid: primary,
        epoch: 1,
        incoming: key(1),
        outgoing: key(3),
        endpoint: EdgeEndpoint::Loopback(internal),
    };
    let ws = wh::AppState::new(
        CancellationToken::new(),
        wh::Config {
            core_id: "primary".into(),
            now: std::time::SystemTime::now,
        },
        db.other.clone(),
        Arc::new(auth),
    );
    let workspace = wh::router(
        &[
            core_service::domains::identity::ROUTES,
            &[
                wh::Route::new("/api/devices/claim", wh::Timeout::Normal, || {
                    post(
                        |wh::Required(ctx): wh::Required<WorkspaceContext>,
                         body: axum::body::Bytes| async move {
                            assert!(
                                matches!(ctx.principal(),Principal::Callback(id) if id=="fixture")
                            );
                            body
                        },
                    )
                }),
                wh::Route::new("/api/ext/v1/inbox", wh::Timeout::Normal, || {
                    get(
                        |wh::Required(ctx): wh::Required<WorkspaceContext>, h: HeaderMap| async move {
                            assert!(
                                matches!(ctx.principal(),Principal::ExternalBot(id) if id=="bot")
                            );
                            assert!(!h.contains_key("cookie"));
                            Json(json!({"ok":true}))
                        },
                    )
                }),
                wh::Route::new("/api/attachments", wh::Timeout::Upload, || {
                    post(|body: axum::body::Bytes| async move { Json(json!({"size":body.len()})) })
                })
                .body_limit(36_000_000),
                wh::Route::new("/api/download", wh::Timeout::Normal, || {
                    get(|h: HeaderMap| async move {
                        assert_eq!(h["range"], "bytes=1-3");
                        assert_eq!(h["if-range"], "tag");
                        (
                            axum::http::StatusCode::PARTIAL_CONTENT,
                            [
                                ("etag", "tag"),
                                ("content-range", "bytes 1-3/5"),
                                ("content-length", "3"),
                            ],
                            vec![1u8, 2, 3],
                        )
                    })
                }),
                wh::Route::new("/api/events", wh::Timeout::Stream, || {
                    get(|| async {
                        let stream = futures_util::stream::unfold(false, |sent| async move {
                            if sent {
                                std::future::pending::<()>().await
                            }
                            Some((Ok::<_, std::convert::Infallible>("data: ready\n\n"), true))
                        });
                        (
                            [("content-type", "text/event-stream")],
                            Body::from_stream(stream),
                        )
                    })
                }),
                wh::Route::new("/api/computer/stream", wh::Timeout::Stream, || {
                    get(|upgrade: axum::extract::ws::WebSocketUpgrade| async move {
                        upgrade.on_upgrade(|mut socket| async move {
                            while let Some(Ok(message)) = socket.recv().await {
                                if socket.send(message).await.is_err() {
                                    break;
                                }
                            }
                        })
                    })
                }),
            ],
            &[wh::Route::new(
                "/api/thing/{id}",
                wh::Timeout::Normal,
                || {
                    get(
                        |wh::Required(ctx): wh::Required<WorkspaceContext>, h: HeaderMap| async move {
                            assert!(
                                matches!(ctx.principal(),Principal::User(s) if s=="local-owner")
                            );
                            assert!(!h.contains_key("cookie") && !h.contains_key("authorization"));
                            Json(
                                json!({"version":ctx.session().unwrap().version,"requestId":ctx.request_id()}),
                            )
                        },
                    )
                },
            )],
        ],
        ws,
    );
    let old = Router::new().route(
        "/api/thing/{id}",
        get(move |h: HeaderMap| async move {
            let proof = Proof::decode(
                h[ENVELOPE].to_str().unwrap(),
                h[SIGNATURE].to_str().unwrap(),
            )
            .unwrap();
            let env: core_wire::internal::RouteEnvelope =
                serde_json::from_slice(proof.signed().raw).unwrap();
            key(2)
                .verify(
                    proof.signed(),
                    &env,
                    core_wire::internal::RouteTarget {
                        target: core_wire::internal::Target::Legacy,
                        wid: legacy,
                    },
                    1,
                    "/api/thing/42",
                )
                .unwrap();
            assert_eq!(h["authorization"], "Bearer old-session");
            assert!(!h.contains_key("x-forwarded-for"));
            assert_ne!(
                h.get("x-nex-client-ip").and_then(|s| s.to_str().ok()),
                Some("192.0.2.111")
            );
            assert!(!h.contains_key("cookie"));
            Json(json!({"node":true}))
        }),
    );
    let servers = vec![
        serve(issuer, server),
        serve(edge, private.clone()),
        serve(w, workspace.clone()),
        serve(n, old),
    ];
    Fixture {
        g,
        public,
        private,
        workspace,
        servers,
    }
}
async fn run(router: &Router, request: Request, status: u16) -> (HeaderMap, Value) {
    let r = router.clone().oneshot(request).await.unwrap();
    let (p, b) = r.into_parts();
    let body = to_bytes(b, 64000).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    assert_eq!(p.status, status, "error={:?}", json["error"]);
    (p.headers, json)
}
fn req(path: &str, token: &str, body: Option<Value>) -> Request {
    HttpRequest::builder()
        .uri(path)
        .method(if body.is_some() { "POST" } else { "GET" })
        .header("cookie", format!("nex={token}"))
        .header("content-type", "application/json")
        .header("host", "example.org")
        .body(body.map(|v| Body::from(v.to_string())).unwrap_or_default())
        .unwrap()
}
#[tokio::test]
async fn old_cookie_proxy_envelope_nonce_and_revocation() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let path = "/api/thing/42?view=all";
        let mut request = req(path, "synthetic", None);
        request
            .headers_mut()
            .insert(ENVELOPE, "forged".parse().unwrap());
        let (headers, v) = run(&f.public, request, 200).await;
        assert_eq!(v["version"], 9);
        assert_eq!(v["requestId"], headers["x-request-id"].to_str().unwrap());
        run(&f.private, req(CHECK, "synthetic", Some(json!({}))), 401).await;
        let session = Session {
            id: "s".into(),
            version: 9,
        };
        let mut env = envelope(
            f.g.network.main(),
            1,
            Uuid::new_v4(),
            Some(&session),
            "GET /api/thing/{id}".into(),
            path,
        )
        .unwrap();
        let build = |env: &core_wire::internal::RouteEnvelope, key: &Key| {
            let (a, b) = key.sign(env).unwrap().encode();
            HttpRequest::get(path)
                .header(ENVELOPE, a)
                .header(SIGNATURE, b)
                .body(Body::empty())
                .unwrap()
        };
        run(&f.workspace, build(&env, &key(2)), 401).await;
        let original = env.wid;
        env.wid = db.wid;
        run(&f.workspace, build(&env, &key(1)), 401).await;
        env.wid = original;
        env.cut_epoch = 2;
        run(&f.workspace, build(&env, &key(1)), 401).await;
        env.cut_epoch = 1;
        env.session_version = Some(8);
        run(&f.workspace, build(&env, &key(1)), 401).await;
        env.session_version = Some(9);
        let mut swapped = build(&env, &key(1));
        *swapped.uri_mut() = "/api/thing/43".parse().unwrap();
        run(&f.workspace, swapped, 401).await;
        run(&f.workspace, build(&env, &key(1)), 200).await;
        run(&f.workspace, build(&env, &key(1)), 401).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.revoke_session("s", false, None, &f.g.vault)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        run(&f.public, req(path, "synthetic", None), 401).await;
        env.nonce = format!("{}.{}", token().unwrap(), hash(path));
        run(&f.workspace, build(&env, &key(1)), 401).await;
    })
    .await
}
#[tokio::test]
async fn login_register_profile_refresh_logout_and_replay() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let f = fixture(&db).await;
        let r = &f.public;
        let (_, profile) = run(r, req("/api/user/profile", "synthetic", None), 200).await;
        assert_eq!(profile["nickname"], "name");
        for (name, code) in [("A", 200), ("A", 200), ("B", 200), ("C", 200), ("D", 429)] {
            run(
                r,
                req(
                    "/api/user/nickname",
                    "synthetic",
                    Some(json!({"nickname":name})),
                ),
                code,
            )
            .await;
        }
        let (_, info) = run(r, req("/api/client/identity", "", None), 200).await;
        assert_eq!(info["loginMethods"], json!(["password", "browser:google"]));
        let data = json!({"email":"dev@example.org","displayName":"Dev","code":"123456","password":"synthetic"});
        run(
            r,
            req("/api/auth/register/code", "", Some(data.clone())),
            202,
        )
        .await;
        run(r, req("/api/auth/register", "", Some(data)), 201).await;
        let (_, mut challenge) = run(
            r,
            req(
                "/api/auth/start",
                "unrelated",
                Some(json!({"account":"dev@example.org"})),
            ),
            200,
        )
        .await;
        challenge["password"] = json!("synthetic");
        let mut wrong = challenge.clone();
        wrong["bindingToken"] = json!("bogus");
        run(r, req("/api/auth/respond", "", Some(wrong)), 401).await;
        let (headers, login) = run(
            r,
            req("/api/auth/respond", "", Some(challenge.clone())),
            200,
        )
        .await;
        assert!(
            headers["set-cookie"]
                .to_str()
                .unwrap()
                .ends_with("; Secure")
        );
        run(r, req("/api/auth/respond", "", Some(challenge)), 401).await;
        let first = login["token"].as_str().unwrap();
        run(
            r,
            req("/api/session", "", Some(json!({"token":first}))),
            200,
        )
        .await;
        let (_, methods) = run(r, req("/api/account/methods", first, Some(json!({}))), 200).await;
        assert_eq!(methods["available"], json!(["apple"]));
        let (_, next) = run(r, req("/api/auth/refresh", first, Some(json!({}))), 200).await;
        run(r, req("/api/clients", first, None), 401).await;
        let second = next["token"].as_str().unwrap();
        run(r, req("/api/clients", second, None), 200).await;
        run(
            r,
            req(
                "/api/account/delete",
                second,
                Some(json!({"confirm":"DELETE"})),
            ),
            403,
        )
        .await;
        run(r, req("/api/client/logout", second, Some(json!({}))), 200).await;
        run(r, req("/api/clients", second, None), 401).await;
    }
    isolated(scenario).await
}
#[tokio::test]
async fn concurrent_rotation_only_one_wins() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let g = &f.g;
        let s = g
            .read()
            .await
            .unwrap()
            .primary(Some(&hash("synthetic")), None)
            .await
            .unwrap()
            .unwrap();
        let rotate = |value: &'static str| {
            let s = &s;
            async move {
                let mut tx = g.write(&call()).await?;
                tx.rotate(s, &hash(value), now() + MONTH).await?;
                tx.commit().await?;
                Ok::<_, CoreError>(())
            }
        };
        let (a, b) = tokio::join!(rotate("first"), rotate("second"));
        assert!(matches!(
            (a, b),
            (Ok(()), Err(CoreError::Identity { status: 409, .. }))
                | (Err(CoreError::Identity { status: 409, .. }), Ok(()))
        ));
    })
    .await
}

#[tokio::test]
async fn node_and_workspace_have_disjoint_credentials_and_failure_boundaries() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let legacy = *f.g.network.legacy.iter().next().unwrap();
        let mut tx = f.g.write(&call()).await.unwrap();
        let l = Locator {
            wid: legacy,
            issuer: f.g.provider.base.clone(),
            subject: "old".into(),
            session: Session {
                id: "old".into(),
                version: 1,
            },
        };
        tx.record_legacy(&l, &sha(b"old-session"), now() + MONTH)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let path = "/api/thing/42";
        let bearer = || {
            HttpRequest::get(path)
                .header("host", "example.org")
                .header("authorization", "Bearer old-session")
                .header("x-forwarded-for", "192.0.2.111")
                .header("x-nex-client-ip", "192.0.2.111")
                .header("cookie", "other=private")
                .body(Body::empty())
                .unwrap()
        };
        let mut conflict = bearer();
        conflict
            .headers_mut()
            .insert("cookie", "nex=synthetic".parse().unwrap());
        let (_, selected) = run(&f.public, conflict, 200).await;
        assert_eq!(selected["node"], true);
        run(&f.public, req(path, "unknown", None), 401).await;
        let (_, r) = run(&f.public, bearer(), 200).await;
        assert_eq!(r["node"], true);
        let permit = f.g.network.node.limit_for_test().await;
        run(&f.public, bearer(), 503).await;
        run(&f.public, req(path, "synthetic", None), 200).await;
        drop(permit);
        let _permit = f.g.network.workspace.limit_for_test().await;
        run(&f.public, req(path, "synthetic", None), 503).await;
        run(&f.public, bearer(), 200).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.block_subject(&l).await.unwrap();
        tx.commit().await.unwrap();
        run(&f.public, bearer(), 401).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.tombstone(&l).await.unwrap();
        tx.commit().await.unwrap();
        assert!(matches!(
            f.g.read()
                .await
                .unwrap()
                .session_owner(&l.issuer, "old", f.g.network.primary)
                .await,
            Err(CoreError::Identity { status: 410, .. })
        ));
    })
    .await
}
#[tokio::test]
async fn browser_state_binding_replay_and_recovery() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let start = json!({"method":"browser","provider":"google"});
        let (_, p) = run(&f.public, req("/api/auth/start", "", Some(start)), 200).await;
        let url = url::Url::parse(p["authorizeUrl"].as_str().unwrap()).unwrap();
        let state = url.query_pairs().find(|(key, _)| key == "state").unwrap().1;
        run(&f.public, req("/api/auth/poll", "", Some(p.clone())), 202).await;
        let uri = format!("/api/auth/callback?state={state}&error=cancelled");
        run(&f.public, req(&uri, "", None), 200).await;
        run(
            &f.public,
            req(
                &format!("/api/auth/callback?state={state}&code=abcdefghijklmnop"),
                "",
                None,
            ),
            200,
        )
        .await;
        run(&f.public, req("/api/auth/poll", "", Some(p)), 401).await;
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.start_identity_effect("lost", "delete", "id")
            .await
            .unwrap();
        tx.consume_nonce("once", now() + TTL).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.maintain_identity(true).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = f.g.write(&call()).await.unwrap();
        assert!(matches!(
            tx.consume_nonce("once", now() + TTL).await,
            Err(CoreError::Unauthorized)
        ));
        assert!(matches!(
            tx.finish_identity_effect("lost", "done").await,
            Err(CoreError::Conflict)
        ));
    })
    .await
}

impl IdentityChanges for Dependencies {
    fn deliver<'a>(
        &'a self,
        c: &'a core_domain::domains::identity::Change,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(async move {
            if c.id.is_empty() {
                Err(CoreError::Invalid)
            } else {
                Ok(())
            }
        })
    }
}
#[tokio::test]
async fn logout_needs_no_provider_and_records_a_durable_revoke() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        f.servers[0].abort();
        let (h, _) = run(
            &f.public,
            req("/api/auth/logout", "synthetic", Some(json!({}))),
            200,
        )
        .await;
        assert!(h["set-cookie"].to_str().unwrap().ends_with("Max-Age=0"));
        assert_eq!(
            f.g.bindings.protection.check(&hash("synthetic")),
            Err(CoreError::Unauthorized)
        );
        let mut tx = f.g.write(&call()).await.unwrap();
        let event = tx.claim_identity_change().await.unwrap().unwrap();
        assert_eq!(event.kind, "revoked");
        assert_eq!(event.session_version, Some(10));
        tx.commit().await.unwrap();
        run(&f.public, req("/api/user/profile", "synthetic", None), 401).await;
    })
    .await
}

#[tokio::test]
async fn owner_link_requires_a_local_bootstrap_on_both_steps() {
    async fn scenario(db: core_store::postgres::fixture::Database) {
        let f = fixture(&db).await;
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        db.seed(&f.g.store,&f.g.ctx,&fence,&format!("
 DELETE FROM control.user_sessions;
 UPDATE control.identity_provider SET connected=false,external_identity_id=NULL;
 DELETE FROM control.external_identities;
 INSERT INTO control.user_sessions(wid,id,workspace_id,user_id,token_hash,protocol,revocation_mode,created_at,expires_at)
 VALUES('{}','desktop-owner','personal','local-owner','{}','local','local',1,{});
 ",db.wid,hash("bootstrap"),now()+MONTH)).await;
        let local = |path: &str, body: Option<Value>| {
            let mut r = req(path, "", body);
            r.headers_mut()
                .insert("cookie", "nex-bootstrap=bootstrap".parse().unwrap());
            r.extensions_mut().insert(Peer {
                loopback: true,
                ..Default::default()
            });
            r
        };
        let (_, status) = run(&f.public, local("/api/auth/status", None), 200).await;
        assert_eq!(status["canInitialize"], true);
        let account = json!({"account":"dev@example.org"});
        run(
            &f.public,
            req("/api/auth/start", "", Some(account.clone())),
            403,
        )
        .await;
        let (_, mut p) = run(&f.public, local("/api/auth/start", Some(account)), 200).await;
        p["password"] = json!("synthetic");
        run(
            &f.public,
            req("/api/auth/respond", "", Some(p.clone())),
            403,
        )
        .await;
        run(&f.public, local("/api/auth/respond", Some(p)), 200).await;
        assert!(f.g.configuration().await.unwrap().connected);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn avatar_version_and_owner_context_across_private_socket() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let path = "/api/user/avatar";
        let change = |version| {
            req(
                path,
                "synthetic",
                Some(json!({
                    "appearance":{"kind":"preset","id":"shades"},
                    "animated":false,
                    "version":version
                })),
            )
        };
        run(&f.workspace, change(0), 401).await;
        let (_, v) = run(&f.public, change(0), 200).await;
        assert_eq!(v["animated"], true);
        assert_eq!(v["version"], 1);
        let (_, conflict) = run(&f.public, change(0), 400).await;
        assert_eq!(conflict["error"], "头像已在其他设备更改，请重新打开后再试");
        run(&f.public, change(1), 200).await;
        let wid: Uuid =
            sqlx::query_scalar("SELECT wid FROM app.user_preferences WHERE key='user.avatar'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(wid, f.g.network.primary);
        assert_ne!(wid, db.wid);
    })
    .await
}

#[test]
fn node_header_selection() {
    for (authorization, cookie, expected) in [
        (None, "a=x; nex=first ; nex=second", Some("first")),
        (None, "NEX=a; neX=b", None),
        (None, "nex=; nex=second", None),
        (None, " nex=  spaces  ;nex=b", Some("  spaces")),
        (Some(""), "nex=a", None),
        (Some("Bearer old"), "nex=new", Some("old")),
        (Some("bearer lower"), "nex=a", Some("bearer lower")),
        (Some("Bearer  two"), "nex=a", Some(" two")),
        (Some(" Bearer abc  "), "nex=b", Some("abc")),
        (Some("raw"), "nex=b", Some("raw")),
        (Some("Bearer "), "nex=b", Some("Bearer")),
        (Some("Bearer\tabc"), "nex=b", Some("Bearer\tabc")),
    ] {
        let mut h = HeaderMap::new();
        if let Some(value) = authorization {
            h.append("authorization", value.parse().unwrap());
            h.append("authorization", "Bearer second".parse().unwrap());
        }
        h.append("cookie", cookie.parse().unwrap());
        assert_eq!(auth::credential(&h).ok(), expected);
    }
    let mut h = HeaderMap::new();
    h.append("cookie", "other=x".parse().unwrap());
    h.append("cookie", "nex=a;nex=b".parse().unwrap());
    assert_eq!(auth::credential(&h), Ok("a"));
}

#[tokio::test]
async fn invalid_credentials_and_route_specific_errors() {
    async fn scenario(db: Database) {
        let f = fixture(&db).await;
        let r = &f.public;
        let empty = || Some(json!({}));
        for (path, body, status, message) in [
            ("/api/client/identity", None, 200, ""),
            ("/api/auth/status", None, 200, ""),
            (
                "/api/auth/start",
                Some(json!({"account":"a@example.org"})),
                200,
                "",
            ),
            (
                "/api/auth/respond",
                Some(json!({"transactionId":"invalid","bindingToken":"x","stepId":"x"})),
                401,
                "登录事务无效或已过期，请重新登录",
            ),
            (
                "/api/auth/poll",
                Some(json!({"transactionId":"invalid","bindingToken":"x"})),
                401,
                "登录事务无效或已过期，请重新登录",
            ),
            ("/api/auth/callback", None, 200, ""),
            ("/api/auth/refresh", empty(), 401, "登录已失效，请重新登录"),
            ("/api/auth/logout", empty(), 200, ""),
            ("/api/client/logout", empty(), 200, ""),
            ("/api/client/login", empty(), 410, "请使用 NexorAI 账号登录"),
            ("/api/auth/register", empty(), 400, "请输入有效的邮箱地址"),
            (
                "/api/auth/register/code",
                empty(),
                400,
                "请输入有效的邮箱地址",
            ),
            (
                "/api/session",
                Some(json!({"token":"unknown"})),
                401,
                "登录已过期，请重新登录",
            ),
            ("/api/account/delete", empty(), 400, "请确认注销"),
            (
                "/api/account/delete",
                Some(json!({"confirm":"DELETE"})),
                401,
                "登录已失效，请重新登录",
            ),
            (
                "/api/account/link/start",
                empty(),
                401,
                "登录已失效，请重新登录",
            ),
            (
                "/api/account/link/poll",
                empty(),
                401,
                "登录已失效，请重新登录",
            ),
            (
                "/api/account/link/confirm",
                empty(),
                401,
                "登录已失效，请重新登录",
            ),
            (
                "/api/account/methods",
                empty(),
                401,
                "登录已失效，请重新登录",
            ),
            ("/api/clients", None, 401, "登录已过期，请重新登录"),
            (
                "/api/clients/invite",
                empty(),
                401,
                "登录已过期，请重新登录",
            ),
            (
                "/api/clients/revoke",
                empty(),
                401,
                "登录已过期，请重新登录",
            ),
            ("/api/user/avatar", empty(), 401, "登录已过期，请重新登录"),
            ("/api/user/nickname", empty(), 401, "登录已过期，请重新登录"),
            ("/api/user/profile", None, 401, "登录已过期，请重新登录"),
            ("/api/thing/42", None, 401, "登录已过期，请重新登录"),
        ] {
            let mut request = req(path, "synthetic", body);
            request
                .headers_mut()
                .insert("authorization", "Bearer invalid".parse().unwrap());
            let (h, v) = run(r, request, status).await;
            if status >= 400 {
                assert_eq!(v["error"], message, "{path}")
            }
            if path.ends_with("/status") {
                assert_eq!(v["authenticated"], false)
            }
            if path.ends_with("/logout") {
                assert!(h["set-cookie"].to_str().unwrap().ends_with("Max-Age=0"))
            }
        }
        let mut request = req("/api/user/profile", "expired", None);
        request
            .headers_mut()
            .insert("authorization", "Bearer synthetic".parse().unwrap());
        run(r, request, 200).await;
        let mut request = req("/api/user/profile", "synthetic", None);
        request
            .headers_mut()
            .insert("authorization", "".parse().unwrap());
        run(r, request, 401).await;
        let mut request = req("/api/user/profile", "synthetic", None);
        request
            .headers_mut()
            .append("cookie", "nex=stale".parse().unwrap());
        run(r, request, 200).await;
    }
    isolated(scenario).await
}
#[tokio::test]
async fn denied_browser_poll_is_terminal_and_only_visible_with_binding() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let (_, mut p) = run(
            &f.public,
            req(
                "/api/auth/start",
                "",
                Some(json!({"method":"browser","provider":"google"})),
            ),
            200,
        )
        .await;
        let url = url::Url::parse(p["authorizeUrl"].as_str().unwrap()).unwrap();
        let state = url.query_pairs().find(|(key, _)| key == "state").unwrap().1;
        let uri = format!("/api/auth/callback?state={state}&code=abcdefghijklmnop");
        run(&f.public, req(&uri, "", None), 200).await;
        for _ in 0..2 {
            let (_, v) = run(&f.public, req("/api/auth/poll", "", Some(p.clone())), 401).await;
            assert_eq!(v["error"], "该登录方式暂未开放");
        }
        p["bindingToken"] = json!("bad");
        let (_, v) = run(&f.public, req("/api/auth/poll", "", Some(p)), 401).await;
        assert_eq!(v["error"], "登录事务无效或已过期，请重新登录");
    })
    .await
}

#[tokio::test]
async fn special_routes_ignore_old_cookie_and_preserve_pairing_bytes() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let g = &f.g;
        let mut tx = g.write(&call()).await.unwrap();
        for (kind, token, id) in [
            ("device_pair", "test-key", "fixture"),
            ("ext", "external", "bot"),
        ] {
            let resource = Resource {
                destination: g.network.main(),
                version: 1,
                principal: id.into(),
            };
            tx.register_resource(
                kind,
                &g.resource_digest(kind, token).unwrap(),
                &resource,
                now() + MONTH,
            )
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let mut request = req("/api/ext/v1/inbox", "synthetic", None);
        request
            .headers_mut()
            .insert("authorization", "Bearer external".parse().unwrap());
        run(&f.public, request, 200).await;
        run(&f.public, req("/api/ext/v1/inbox", "synthetic", None), 401).await;
        let body = r#"{ "code":"TEST KEY", "name":"example" }"#;
        let mut request = req("/api/devices/claim", "synthetic", Some(json!({})));
        *request.body_mut() = Body::from(body);
        let reply = f.public.clone().oneshot(request).await.unwrap();
        assert_eq!(reply.status(), 200);
        assert_eq!(to_bytes(reply.into_body(), 1024).await.unwrap(), body);
        for path in [
            "/api/connectors/oauth/google/callback?state=unknown",
            "/api/connectors/oauth/github/callback?state=unknown",
            "/api/cli-agents/site/missing/index.html",
            "/api/devices/hold-status",
            "/feishu/s/0123456789012345678901",
            "/dcp/v1/connect",
        ] {
            run(&f.public, req(path, "synthetic", None), 401).await;
        }
        run(
            &f.public,
            req(
                "/hooks/github/11111111-1111-1111-1111-111111111111",
                "synthetic",
                Some(json!({})),
            ),
            401,
        )
        .await;
        run(
            &f.public,
            req(
                "/api/ext/v1/pair",
                "synthetic",
                Some(json!({"code":"test-key"})),
            ),
            401,
        )
        .await;
        let mut tx = g.write(&call()).await.unwrap();
        tx.revoke_resource(
            "device_pair",
            &g.resource_digest("device_pair", "test-key").unwrap(),
            g.network.primary,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        run(
            &f.public,
            req(
                "/api/devices/claim",
                "synthetic",
                Some(json!({"code":"test-key"})),
            ),
            401,
        )
        .await;
    })
    .await
}
#[tokio::test]
async fn upload_sse_and_websocket_cross_gateway() {
    use futures_util::{SinkExt, StreamExt};
    use http_body_util::BodyExt;
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
    isolated(|db| async move {
        let mut f = fixture(&db).await;
        let mut big = req("/api/attachments", "synthetic", Some(json!({})));
        *big.body_mut() = Body::from(vec![42u8; 512000]);
        let (_, value) = run(&f.public, big, 200).await;
        assert_eq!(value["size"], 512000);
        let mut range = req("/api/download", "synthetic", None);
        range
            .headers_mut()
            .insert("range", "bytes=1-3".parse().unwrap());
        range
            .headers_mut()
            .insert("if-range", "tag".parse().unwrap());
        let partial = f.public.clone().oneshot(range).await.unwrap();
        assert_eq!(partial.status(), 206);
        assert_eq!(partial.headers()["etag"], "tag");
        assert_eq!(partial.headers()["content-range"], "bytes 1-3/5");
        assert_eq!(
            to_bytes(partial.into_body(), 3).await.unwrap().as_ref(),
            [1, 2, 3]
        );
        let response = f
            .public
            .clone()
            .oneshot(req("/api/events", "synthetic", None))
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["x-accel-buffering"], "no");
        let mut body = response.into_body();
        let frame = tokio::time::timeout(std::time::Duration::from_secs(2), body.frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(frame.into_data().unwrap(), "data: ready\n\n");
        drop(body);
        let (listener, addr) = socket().await;
        f.servers.push(serve(listener, f.public.clone()));
        let mut request = format!("ws://{addr}/api/computer/stream?x=1")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("host", "example.org".parse().unwrap());
        request
            .headers_mut()
            .insert("cookie", "nex=synthetic".parse().unwrap());
        let (mut ws, r) = tokio_tungstenite::connect_async(request).await.unwrap();
        assert_eq!(r.status(), 101);
        let packet = Message::Binary(vec![0u8, 1, 2, 3, 255].into());
        ws.send(packet.clone()).await.unwrap();
        let reply = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(reply, packet);
        drop(ws);
        let _permit = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            f.g.network.workspace.limit_for_test(),
        )
        .await
        .unwrap();
    })
    .await
}

#[tokio::test]
async fn validation_order_and_terminal_state_messages() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        for (path, data, status, expected) in [
            (
                "/api/auth/respond",
                json!({"transactionId":"bad","bindingToken":"bad"}),
                400,
                "请输入有效内容（长度超出限制或为空）",
            ),
            (
                "/api/clients/invite",
                json!({}),
                410,
                "请在其他设备使用同一账号登录",
            ),
            (
                "/api/clients/revoke",
                json!({"sessionId":"bad"}),
                404,
                "客户端会话不存在",
            ),
            (
                "/api/user/nickname",
                json!({"nickname":" "}),
                400,
                "昵称不能为空",
            ),
            ("/api/user/avatar", json!({}), 400, "请选择有效的头像"),
            (
                "/api/account/link/start",
                json!({"provider":"bad"}),
                400,
                "请选择绑定方式",
            ),
            (
                "/api/account/link/confirm",
                json!({}),
                410,
                "验证已失效，请重试",
            ),
            (
                "/api/account/link/poll",
                json!({}),
                410,
                "验证已失效，请重试",
            ),
        ] {
            let (_, v) = run(&f.public, req(path, "synthetic", Some(data)), status).await;
            assert_eq!(v["error"], expected);
        }
        for (state, status, message) in [
            ("expired", 410, "登录已过期，请重新登录"),
            ("consumed", 401, "登录事务已使用，请重新登录"),
            ("denied", 401, "登录未完成，请重试"),
        ] {
            let (_, p) = run(
                &f.public,
                req(
                    "/api/auth/start",
                    "",
                    Some(json!({"method":"browser","provider":"google"})),
                ),
                200,
            )
            .await;
            let mut tx = f.g.write(&call()).await.unwrap();
            let id = p["transactionId"].as_str().unwrap();
            tx.close_login(id).await.unwrap();
            if state == "consumed" {
                tx.consume_login(id).await.unwrap();
            }
            tx.commit().await.unwrap();
            if state == "expired" {
                // The isolated fixture writes under G's role, with the same writer guard.
                let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
                db.seed(
                    &f.g.store,
                    &f.g.ctx,
                    &fence,
                    "UPDATE control.login_transactions SET status='expired' WHERE status='denied'",
                )
                .await;
            }
            let (_, body) = run(&f.public, req("/api/auth/poll", "", Some(p)), status).await;
            assert_eq!(body["error"], message);
        }
    })
    .await
}

#[test]
fn register_invite_validates_raw_length_before_trimming() {
    use routes::register_invite;
    assert!(register_invite(None).unwrap().is_none());
    assert!(register_invite(Some(&json!(""))).unwrap().is_none());
    for length in [20, 64] {
        let raw = json!("x".repeat(length));
        assert!(
            register_invite(Some(&raw))
                .unwrap()
                .is_some_and(|s| s == "X".repeat(length))
        );
    }
    let minimum = "a".repeat(20);
    let padded = json!(format!("\u{feff}{minimum}\u{3000}"));
    assert!(
        register_invite(Some(&padded))
            .unwrap()
            .is_some_and(|s| s == "A".repeat(20))
    );
    for bad in [
        Value::Null,
        json!(false),
        json!(3),
        json!([]),
        json!({}),
        json!(" "),
        json!("a".repeat(19)),
        json!("a".repeat(65)),
        json!(format!(" {}", "a".repeat(64))),
        json!(format!("{minimum}\n")),
        json!(format!("\u{0085}{minimum}")),
        json!(format!("{minimum} x")),
        json!(format!("{minimum}é")),
        json!(format!("{minimum}_")),
        json!(format!("{minimum}0")),
        json!(format!("{minimum}1")),
        json!(format!("{minimum}8")),
        json!(format!("{minimum}9")),
    ] {
        let Err(e) = register_invite(Some(&bad)) else {
            panic!("invalid registration field accepted")
        };
        assert_eq!(e, error(400, "请输入有效的邀请码"));
    }
}

#[tokio::test]
async fn register_routes_omit_empty_invites_and_support_in_place_retry() {
    async fn scenario(db: Database) {
        let f = fixture(&db).await;
        for (path, status, success) in [
            ("/api/auth/register/code", 202, "accepted"),
            ("/api/auth/register", 201, "registered"),
        ] {
            let mut data = json!({
                "email":"dev@example.org","displayName":"Dev",
                "code":"123456","password":"synthetic","role":"admin"
            });
            for empty in [false, true] {
                if empty {
                    data["invite"] = json!("");
                }
                let (h, v) = run(&f.public, req(path, "", Some(data.clone())), status).await;
                assert_eq!(v, json!({"status":success}));
                assert!(!h.contains_key("set-cookie"));
            }
            data["email"] = json!("invited@example.org");
            data.as_object_mut().unwrap().remove("invite");
            let (_, missing) = run(&f.public, req(path, "", Some(data.clone())), 409).await;
            assert_eq!(
                missing,
                json!({"error":"请输入有效的邀请码","code":"invite_required"})
            );
            data["invite"] = json!("invalid\ninput");
            let (_, malformed) = run(&f.public, req(path, "", Some(data.clone())), 400).await;
            assert_eq!(malformed, json!({"error":"请输入有效的邀请码"}));
            data["invite"] = json!("  abcd-2345-xyza-6723-pqrs  ");
            let (h, v) = run(&f.public, req(path, "", Some(data.clone())), status).await;
            assert_eq!(v, json!({"status":success}));
            assert!(!h.contains_key("set-cookie"));
            data["email"] = json!("closed@example.org");
            let (_, closed) = run(&f.public, req(path, "", Some(data)), 503).await;
            assert_eq!(
                closed,
                json!({"error":"邮箱注册暂未开放","code":"identity_unavailable"})
            );
        }
        // Only the operation reference is persisted. Malformed requests
        // never create an outbox row or contact the provider.
        let (total,redacted):(i64,i64)=sqlx::query_as(
            "SELECT count(*),count(*) FILTER(WHERE ref='registration')
             FROM control.identity_effect WHERE kind IN ('/v1/nexbot/register','/v1/nexbot/register/code')")
            .fetch_one(&db.admin).await.unwrap();
        assert_eq!((total, redacted), (10, 10));
    }
    isolated(scenario).await
}

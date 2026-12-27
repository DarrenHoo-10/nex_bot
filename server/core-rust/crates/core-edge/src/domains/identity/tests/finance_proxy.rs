//! Real G -> W dispatch and W -> G authorization, with only Stock's
//! delegation service replaced. Never contact an external provider.
use super::*;
use crate::domains::finance::{FinanceEdge, Transfer};
use core_domain::domains::finance::{Reply, Stock};
use core_store::domains::identity::protection::{Action, Protection};
use core_wire::internal::RouteEnvelope;

const TOKEN: &str = "stock_fixture_ticket";
const SID: &str = "delegated-session";
const READ: &str = "/api/agents/topics?bot=assistant";
const WRITE: &str = "/api/agents/input";
pub(super) const WORKSPACE: &[wh::Route] = &[
    wh::Route::new("/api/agents/topics", wh::Timeout::Normal, || get(observe)),
    wh::Route::new(WRITE, wh::Timeout::Normal, || post(observe)),
    wh::Route::new("/api/bots/model", wh::Timeout::Normal, || post(observe)),
];
async fn observe(
    State(state): State<wh::AppState>,
    wh::Required(ctx): wh::Required<WorkspaceContext>,
    h: HeaderMap,
    body: axum::body::Bytes,
) -> Json<Value> {
    assert!(!h.contains_key("authorization") && !h.contains_key("cookie"));
    let session = ctx.session().unwrap();
    if session.id != SID {
        assert!(finance_capability_scope(&ctx).is_none());
        return Json(json!({"native":session.id}));
    }
    let proof = Proof::decode(
        h[ENVELOPE].to_str().unwrap(),
        h[SIGNATURE].to_str().unwrap(),
    )
    .unwrap();
    let raw = std::str::from_utf8(proof.signed().raw).unwrap();
    assert!(!raw.contains(TOKEN) && !raw.contains(&hash(TOKEN)));
    let env: RouteEnvelope = serde_json::from_str(raw).unwrap();
    let scope = hash(&json!([ctx.wid(), SID, 7, "assistant"]).to_string());
    assert_eq!(finance_capability_scope(&ctx), Some(scope.as_str()));
    assert_eq!(
        finance_scope(env.nonce.split_once('.').unwrap().0).unwrap(),
        Some(scope.as_str())
    );
    assert!(!ctx.capabilities().contains("native-bearer"));
    assert!(!ctx.capabilities().contains("internal-account"));
    if h.contains_key("x-test-recheck") {
        state
            .service::<Arc<WorkspaceAuth>>()
            .unwrap()
            .recheck(&ctx, &call())
            .await
            .unwrap();
    }
    Json(json!({"reached":true,"body":std::str::from_utf8(&body).unwrap()}))
}

enum Change {
    None,
    Revoked,
    Rebound,
    Protected,
    StallSecond(Arc<tokio::sync::Notify>),
}
struct Delegation {
    gateway: Arc<Gateway>,
    database: sqlx::PgPool,
    calls: AtomicUsize,
    nonces: std::sync::Mutex<Vec<i64>>,
    change: Change,
}
async fn deny(g: &Gateway) {
    let mut tx = g.write(&call()).await.unwrap();
    tx.protect_changes(
        &g.bindings.protection,
        &Uuid::new_v4().to_string(),
        vec![Protection::new(Action::Session, hash(TOKEN), 7)],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}
impl Transfer for Delegation {
    fn accept<'a>(&'a self, _: Uuid, _: &'a str, _: &'a Value) -> Reply<'a, String> {
        panic!("proxy must not redeem a new grant")
    }
    fn verify<'a>(
        &'a self,
        wid: Uuid,
        session: &'a Session,
        issuer: &'a str,
        subject: &'a str,
    ) -> Reply<'a, String> {
        Box::pin(async move {
            assert_eq!(wid, self.gateway.network.primary);
            assert_eq!((session.id.as_str(), session.version), (SID, 7));
            assert_eq!(
                (issuer, subject),
                (self.gateway.provider.base.as_str(), "one")
            );
            // An out-of-scope request can reach the initial delegation lookup
            // without ever reaching W. Observe commits from a separate pool.
            let n: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM control.identity_nonce WHERE nonce LIKE '%~finance~%'",
            )
            .fetch_one(&self.database)
            .await
            .unwrap();
            self.nonces.lock().unwrap().push(n);
            match (self.calls.fetch_add(1, SeqCst), &self.change) {
                (1, Change::Revoked) => return Err(CoreError::Unauthorized),
                (1, Change::Rebound) => return Ok("other-assistant".into()),
                (1, Change::Protected) => deny(&self.gateway).await,
                (2, Change::StallSecond(started)) => {
                    started.notify_one();
                    std::future::pending::<()>().await;
                }
                _ => {}
            }
            Ok("assistant".into())
        })
    }
}
pub(super) fn probe(db: &Database, gateway: Arc<Gateway>) -> FinanceEdge {
    FinanceEdge {
        primary: gateway.network.primary,
        stock: Stock::new(
            "http://127.0.0.1:1",
            "x".repeat(32),
            "fixture".into(),
            "core".into(),
            None,
        )
        .unwrap(),
        transfer: Arc::new(Delegation {
            gateway,
            database: db.admin.clone(),
            calls: AtomicUsize::new(0),
            nonces: Default::default(),
            change: Change::None,
        }),
    }
}
async fn setup(
    db: &Database,
    change: Change,
    workspace: Option<Router>,
) -> (Fixture, Arc<Delegation>) {
    let mut f = fixture_settings(db, Arc::new(Dependencies), None, false, workspace).await;
    let g = f.g.clone();
    let fence = g.ctx.claim(&g.store, &call()).await.unwrap();
    db.seed(&g.store,&g.ctx,&fence,&format!(
        "INSERT INTO control.user_sessions(wid,id,workspace_id,user_id,token_hash,protocol,revocation_mode,created_at,expires_at,version)
         VALUES(app.current_wid(),'{SID}','personal','local-owner','{}','local','local',1,{},7)",hash(TOKEN),now()+MONTH)).await;
    let primary = g.network.primary;
    let ctx = core_store::test_support::workspace(primary, 1).0;
    let fence = ctx.claim(&db.other, &call()).await.unwrap();
    db.seed(&db.other,&ctx,&fence,&format!(
        "INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'assistant','local-owner','active');
         INSERT INTO app.agent_roles VALUES(app.current_wid(),'personal','local-owner','finance_assistant','assistant');
         INSERT INTO app.stock_finance_bindings(wid,instance_id,issuer,subject,grant_id,lease,expires_at,connector_id)
         VALUES(app.current_wid(),'fixture','issuer','one','grant','lease',{},'connector');
         INSERT INTO app.stock_finance_sessions(wid,session_id,instance_id,grant_id,lease)
         VALUES(app.current_wid(),'{SID}','fixture','grant','lease')",now()+MONTH)).await;
    let delegation = Arc::new(Delegation {
        gateway: g.clone(),
        database: db.admin.clone(),
        nonces: Default::default(),
        calls: AtomicUsize::new(0),
        change,
    });
    let stock = Stock::new(
        "http://127.0.0.1:1",
        "x".repeat(32),
        "fixture".into(),
        "core".into(),
        None,
    )
    .unwrap();
    let state = g
        .install(CancellationToken::new())
        .0
        .with_service(FinanceEdge {
            primary,
            stock,
            transfer: delegation.clone(),
        });
    f.public = crate::router(state);
    (f, delegation)
}

#[tokio::test]
async fn finance_read_write_keep_exact_bytes_scope_and_native_separation() {
    async fn scenario(db: Database) {
        let (f, d) = setup(&db, Change::None, None).await;
        let mut get = req(READ, "synthetic", None);
        get.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer {TOKEN}").parse().unwrap(),
        );
        let (_, out) = run(&f.public, get, 200).await;
        assert_eq!(out["reached"], true);
        assert_eq!(d.calls.load(SeqCst), 2);
        for (path, raw) in [
            (WRITE, r#"{ "botId" : "assistant", "message":"hello" }"#),
            ("/api/bots/model", r#"{"id":"assistant","other":42}"#),
        ] {
            let mut post = req(path, TOKEN, Some(json!({})));
            *post.body_mut() = Body::from(raw);
            let (_, out) = run(&f.public, post, 200).await;
            assert_eq!(out["body"], raw);
        }
        let projected: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.user_sessions WHERE id=$1")
                .bind(SID)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(projected, 0);
        let mut normal = req(READ, TOKEN, None);
        normal
            .headers_mut()
            .insert(header::AUTHORIZATION, "Bearer synthetic".parse().unwrap());
        let (_, out) = run(&f.public, normal, 200).await;
        assert_eq!(out["native"], "s");
        assert_eq!(d.calls.load(SeqCst), 6);
        let mut late = req(READ, TOKEN, None);
        late.headers_mut()
            .insert("x-test-recheck", "yes".parse().unwrap());
        let (_, out) = run(&f.public, late, 200).await;
        assert_eq!(out["reached"], true);
        assert_eq!(d.calls.load(SeqCst), 9);
        assert_eq!(*d.nonces.lock().unwrap(), [0, 1, 1, 2, 2, 3, 3, 4, 5]);
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.identity_nonce WHERE nonce LIKE '%~finance~%'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(n, 5);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn finance_rejects_other_routes_bodies_resources_upgrades_and_old_logins() {
    async fn scenario(db: Database) {
        let (f, d) = setup(&db, Change::None, None).await;
        for path in [
            "/api/state",
            "/api/ext/v1/inbox",
            "/api/devices/hold-status",
            "/api/events",
        ] {
            run(&f.public, req(path, TOKEN, None), 403).await;
        }
        run(&f.public, req("/api/dictation/stream", TOKEN, None), 404).await;
        let mut ws = req(READ, TOKEN, None);
        ws.headers_mut()
            .insert("upgrade", "websocket".parse().unwrap());
        ws.headers_mut()
            .insert("connection", "Upgrade".parse().unwrap());
        run(&f.public, ws, 403).await;
        seed_old(&f, "stock_old").await;
        run(&f.public, req(READ, "stock_old", None), 403).await;
        let mut invalid = req(READ, "synthetic", None);
        invalid.headers_mut().insert(
            header::AUTHORIZATION,
            "Bearer stock_unknown".parse().unwrap(),
        );
        run(&f.public, invalid, 401).await;
        run(
            &f.public,
            req("/api/session", "", Some(json!({"token":TOKEN}))),
            403,
        )
        .await;
        run(
            &f.public,
            req("/api/auth/refresh", TOKEN, Some(json!({}))),
            403,
        )
        .await;
        assert_eq!(d.calls.load(SeqCst), 0);
        for path in [
            "/api/agents/topics?bot=other",
            "/api/agents/topics?bot=assistant&bot=other",
        ] {
            run(&f.public, req(path, TOKEN, None), 403).await;
        }
        for (path, body) in [
            (WRITE, json!({"botId":"other"})),
            ("/api/bots/model", json!({"botId":"assistant"})),
        ] {
            run(&f.public, req(path, TOKEN, Some(body)), 403).await;
        }
        let big = req(
            WRITE,
            TOKEN,
            Some(json!({"botId":"assistant","text":"x".repeat(256001)})),
        );
        let (_, out) = run(&f.public, big, 400).await;
        assert_eq!(out["error"], "请求过大");
        let calls = d.calls.load(SeqCst);
        deny(&f.g).await;
        run(&f.public, req(READ, TOKEN, None), 401).await;
        assert_eq!(d.calls.load(SeqCst), calls);
        assert_eq!(*d.nonces.lock().unwrap(), [0; 4]);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn signed_return_rejects_revoked_rebound_or_protected_finance_session() {
    for change in [Change::Revoked, Change::Rebound, Change::Protected] {
        isolated(move |db| async move {
            let (f, d) = setup(&db, change, None).await;
            let (_, out) = run(&f.public, req(READ, TOKEN, None), 401).await;
            assert!(out["reached"].is_null());
            assert_eq!(d.calls.load(SeqCst), 2);
            assert_eq!(*d.nonces.lock().unwrap(), [0, 1]);
        })
        .await;
    }
}
#[tokio::test]
async fn unchecked_workspace_success_cannot_release_finance_data() {
    isolated(|db| async move {
        let bypass = Router::new().fallback(|| async { Json(json!({"reached":true})) });
        let (f, d) = setup(&db, Change::None, Some(bypass)).await;
        let (_, out) = run(&f.public, req(READ, TOKEN, None), 503).await;
        assert!(out["reached"].is_null());
        assert_eq!(d.calls.load(SeqCst), 1);
    })
    .await;
}

#[tokio::test]
async fn cancelled_second_signed_check_cannot_reuse_the_first_success() {
    isolated(|db| async move {
        let (sent, mut received) = tokio::sync::mpsc::channel(1);
        let workspace = Router::new().fallback(move |h: HeaderMap| {
            let sent = sent.clone();
            async move {
                let proof = Proof::decode(
                    h[ENVELOPE].to_str().unwrap(),
                    h[SIGNATURE].to_str().unwrap(),
                )
                .unwrap();
                let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
                key(1)
                    .verify(
                        proof.signed(),
                        &env,
                        core_wire::internal::RouteTarget {
                            wid: env.wid,
                            target: core_wire::internal::Target::Workspace,
                        },
                        1,
                        READ,
                    )
                    .unwrap();
                let (release, wait) = tokio::sync::oneshot::channel();
                sent.send((env, release)).await.unwrap();
                wait.await.unwrap();
                // A W handler that ignored the interrupted check still cannot
                // disclose its successful response through G.
                Json(json!({"reached":true}))
            }
        });
        let started = Arc::new(tokio::sync::Notify::new());
        let (f, d) = setup(&db, Change::StallSecond(started.clone()), Some(workspace)).await;
        let checks = async {
            let (env, release) = received.recv().await.unwrap();
            let scope = finance_scope(env.nonce.split_once('.').unwrap().0)
                .unwrap()
                .unwrap();
            let session = Session {
                id: env.session_id.unwrap(),
                version: env.session_version.unwrap(),
            };
            let signed = || {
                let mut back = envelope(
                    f.g.network.main(),
                    1,
                    env.request_id,
                    Some(&session),
                    format!("POST {CHECK}"),
                    CHECK,
                )
                .unwrap();
                bind_finance_scope(&mut back.nonce, scope).unwrap();
                let (raw, signature) = key(3).sign(&back).unwrap().encode();
                HttpRequest::post(CHECK)
                    .header(ENVELOPE, raw)
                    .header(SIGNATURE, signature)
                    .body(Body::empty())
                    .unwrap()
            };
            run(&f.private, signed(), 200).await;
            // Drop the second HTTP future only after the nonce commit and
            // the start of verification. No wall-clock timeout is needed.
            tokio::select! {
                _=started.notified()=>{},
                _=f.private.clone().oneshot(signed())=>panic!("unexpected check response"),
            }
            release.send(()).unwrap();
        };
        let ((_, out), ()) = tokio::join!(run(&f.public, req(READ, TOKEN, None), 503), checks);
        assert!(out["reached"].is_null());
        assert_eq!(*d.nonces.lock().unwrap(), [0, 1, 2]);
    })
    .await;
}

#[tokio::test]
async fn stock_logout_never_waits_for_the_owner_or_revokes_a_legacy_session() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        let old = "stock_legacy";
        seed_old(&f, old).await;
        let mut locked = f.g.write(&call()).await.unwrap();
        locked.lock_owner().await.unwrap();
        for path in ["/api/auth/logout", "/api/client/logout"] {
            for token in [old, TOKEN] {
                let (headers, _) = run(&f.public, req(path, token, Some(json!({}))), 403).await;
                assert!(!headers.contains_key(header::SET_COOKIE));
            }
            let mut bearer = req(path, "synthetic", Some(json!({})));
            bearer.headers_mut().insert(
                header::AUTHORIZATION,
                format!("Bearer {old}").parse().unwrap(),
            );
            run(&f.public, bearer, 403).await;
        }
        locked.commit().await.unwrap();
        run(
            &f.public,
            req("/api/auth/logout", old, Some(json!({}))),
            403,
        )
        .await;
        assert!(
            f.g.read()
                .await
                .unwrap()
                .legacy(&sha(old.as_bytes()))
                .await
                .unwrap()
                .is_some()
        );
        assert!(alive(&f, "synthetic").await);
    })
    .await
}

#[tokio::test]
async fn stock_length_and_missing_service_precede_legacy_lookup() {
    isolated(|db| async move {
        let f = fixture(&db).await;
        // An earlier legacy lookup would respond with 403 in both cases.
        let token = format!("stock_{}", "x".repeat(194));
        let long = format!("{token}x");
        seed_old(&f, &token).await;
        seed_old(&f, &long).await;
        run(&f.public, req(READ, &long, None), 401).await;
        let (_, out) = run(&f.public, req(READ, &token, None), 503).await;
        assert_eq!(out["error"], "此 Core 尚未连接 Stock");
    })
    .await
}

#[tokio::test]
async fn delegated_task_requires_a_live_exchange_and_checks_the_protection_log() {
    use core_service::composition::{EdgeRequest, SignedEdge};
    async fn run(db: Database) {
        let f = fixture(&db).await;
        let g = &f.g;
        let primary = g.network.primary;
        let issuer = g.provider.base.as_str();
        let check = async |id: &str, subject: &str| {
            f.auth
                .call(
                    primary,
                    EdgeRequest::ActiveDelegation {
                        session: id,
                        issuer,
                        subject,
                    },
                )
                .await
        };
        // Native owner identity and unexchanged local sessions cannot stand
        // in for a Stock exchange, even for this same external subject.
        assert!(check("s", "one").await.is_err());
        assert!(check("desktop-owner", "one").await.is_err());
        let fence = g.ctx.claim(&g.store, &call()).await.unwrap();
        db.seed(&g.store,&g.ctx,&fence,&format!(
            "INSERT INTO control.user_sessions(wid,id,workspace_id,user_id,token_hash,protocol,revocation_mode,created_at,expires_at)
             VALUES(app.current_wid(),'unlinked','personal','local-owner','{}','local','local',1,{});",hash("unused"),now()+MONTH)).await;
        assert!(check("unlinked", "one").await.is_err());
        let revoke = async |id: &str| {
            f.auth
                .call(primary, EdgeRequest::Revoke { session: id })
                .await
        };
        assert!(revoke("unlinked").await.is_err());
        assert!(revoke("s").await.is_err());
        for state in ["sending", "unknown", "closed", "failed", "unsent"] {
            let mut tx = g.write(&call()).await.unwrap();
            tx.finance_begin(&hash(state), state).await.unwrap();
            if state != "sending" {
                tx.finance_end(state, state).await.unwrap();
            }
            tx.commit().await.unwrap();
            db.seed(&g.store,&g.ctx,&fence,&format!(
                "INSERT INTO control.user_sessions(wid,id,workspace_id,user_id,token_hash,protocol,revocation_mode,created_at,expires_at)
                 VALUES(app.current_wid(),'{state}','personal','local-owner','{}','local','local',1,{});",hash(&format!("stub-{state}")),now()+MONTH)).await;
            assert!(check(state, "one").await.is_err(), "{state}");
            assert!(revoke(state).await.is_err(), "{state}");
        }
        for (id, token) in [
            (SID, TOKEN),
            ("expires", "stock_expire"),
            ("revoked", "stock_revoked"),
            ("logout", "stock_logout"),
        ] {
            let mut tx = g.write(&call()).await.unwrap();
            tx.finance_begin(&hash(id), id).await.unwrap();
            tx.commit().await.unwrap();
            let grant = json!({"issuer":issuer,"subject":"one","expiresAt":now()+MONTH});
            let mut tx = g.write(&call()).await.unwrap();
            tx.finance_issue(id, &hash(token), &grant, primary)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let proof = check(id, "one").await.unwrap();
            assert_eq!(proof["delegated"], true);
            assert!(proof["version"].as_u64().unwrap() > 0);
            assert!(proof.get("token_hash").is_none());
        }
        assert!(check(SID, "old").await.is_err());
        assert_eq!(revoke("logout").await.unwrap()["ok"], true);
        assert!(check("logout", "one").await.is_err());
        let before = check(SID, "one").await.unwrap();
        db.seed(
            &g.store,
            &g.ctx,
            &fence,
            &format!("UPDATE control.user_sessions SET version=version+1 WHERE id='{SID}'"),
        )
        .await;
        let after = check(SID, "one").await.unwrap();
        assert_ne!(before["version"], after["version"]);
        db.seed(
            &g.store,
            &g.ctx,
            &fence,
            "UPDATE control.user_sessions SET expires_at=created_at+1 WHERE id='expires';
            UPDATE control.user_sessions SET revoked_at=created_at+1 WHERE id='revoked'",
        )
        .await;
        assert!(check("expires", "one").await.is_err());
        assert!(check("revoked", "one").await.is_err());
        deny(g).await;
        assert!(check(SID, "one").await.is_err());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.user_sessions WHERE id=$1")
                .bind(SID)
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            0
        );
    }
    isolated(run).await
}

#[tokio::test]
async fn delegated_active_signed_requests_reject_malformed_json_without_owner_fallback() {
    use core_domain::domains::finance::internal::{ACTIVE, digest};
    async fn run(db: Database) {
        let f = fixture(&db).await;
        let issuer = &f.g.provider.base;
        let request = async |data: Vec<u8>| {
            let mut env = envelope(
                f.g.network.main(),
                1,
                Uuid::new_v4(),
                None,
                format!("POST {ACTIVE}"),
                ACTIVE,
            )
            .unwrap();
            let (salt, tail) = env.nonce.split_once('.').unwrap();
            env.nonce = format!("{salt}~stock~{}.{tail}", digest(&data));
            let (raw, sig) = f.auth.outgoing.sign(&env).unwrap().encode();
            let r = HttpRequest::post(ACTIVE)
                .header("host", "localhost")
                .header("content-type", "application/json")
                .header(ENVELOPE, raw)
                .header(SIGNATURE, sig)
                .body(Body::from(data))
                .unwrap();
            f.private
                .clone()
                .oneshot(r)
                .await
                .unwrap()
                .status()
                .as_u16()
        };
        let valid = |session: Value| {
            serde_json::to_vec(&json!({"session":session,"issuer":issuer,"subject":"one"})).unwrap()
        };
        assert_eq!(request(valid(Value::Null)).await, 200);
        assert_eq!(request(valid(json!("s"))).await, 200);
        for extra in [
            r#""session":null,"session":"s""#,
            r#""session":null,"se\u0073sion":"s""#,
            r#""session":null,"delegated":null"#,
            r#""session":null,"delegated":true"#,
            r#""session":"s","delegated":false"#,
            r#""session":"s","extra":1"#,
            r#""session":"s","issuer":"other""#,
            r#""session":2"#,
            r#""missing":null"#,
        ] {
            let raw = format!(r#"{{"issuer":"{issuer}","subject":"one",{extra}}}"#);
            assert_eq!(request(raw.into_bytes()).await, 403);
        }
        assert_eq!(
            request(serde_json::to_vec(&json!({"issuer":issuer,"subject":"one"})).unwrap()).await,
            403
        );
        assert_eq!(request(br#"[null,"iss","one"]"#.to_vec()).await, 403);
        let mut invalid = valid(json!("s"));
        invalid[2] = 0xff;
        assert_eq!(request(invalid).await, 403);
    }
    isolated(run).await
}

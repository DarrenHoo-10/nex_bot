use super::*;
use crate::http::{self, Config, RequestAuth};
use axum::{
    body::Body,
    http::{Request, request::Parts},
};
use core_domain::{
    access::{Grant, GrantVerifier, SignedEnvelope, Verification},
    ports::Authorize,
};
use core_store::postgres::fixture::{Database, call, isolated};
use core_wire::{
    internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget, Target},
    public::RouteId,
};
use futures_util::future::BoxFuture;
use std::{sync::Arc, time::SystemTime};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use uuid::Uuid;

const VERIFIED: &str = r#"{"action":"verified"}"#;
struct Callback(Uuid);
impl GrantVerifier for Callback {
    async fn verify(&self, v: Verification<'_>, _: &Call) -> core_domain::Result<Grant> {
        Ok(v.grant(
            RouteTarget {
                wid: self.0,
                target: Target::Workspace,
            },
            Principal::Callback(format!("wecom:{}", self.0)),
            [core_domain::domains::identity::hash(VERIFIED)].into(),
            1,
            None,
        ))
    }
}
impl RequestAuth for Callback {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        _: &'a Parts,
        call: &'a Call,
    ) -> BoxFuture<'a, core_domain::Result<WorkspaceContext>> {
        Box::pin(async move {
            let raw = serde_json::to_vec(&RouteEnvelope {
                version: ROUTE_VERSION,
                wid: self.0,
                target: Target::Workspace,
                route: format!("POST {}", route.0),
                session_id: None,
                session_version: None,
                cut_epoch: 1,
                request_id: Uuid::new_v4(),
                deadline: i64::MAX,
                nonce: "fixture".into(),
            })
            .unwrap();
            self.check(
                SignedEnvelope {
                    raw: &raw,
                    signature: b"fixture",
                },
                "POST",
                route,
                call,
            )
            .await
        })
    }
}

#[tokio::test]
async fn registry_query_does_not_activate_an_unclaimed_edge() {
    async fn scenario(db: Database) {
        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "fixture".into(),
                now: SystemTime::now,
            },
            db.edge_store().await,
            Arc::new(Callback(db.wid)),
        );
        let router = http::router(&[INTERNAL_ROUTES], state);
        let request = Request::post("/internal/wecom/registry")
            .header("content-type", "application/json")
            .body(Body::from(VERIFIED))
            .unwrap();
        // With no active lease the read must fail closed. A middleware
        // claim would have activated this edge and returned an empty list.
        assert_eq!(router.oneshot(request).await.unwrap().status(), 503);
        let unclaimed: bool =
            sqlx::query_scalar("SELECT owner_boot IS NULL FROM control.authority WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert!(unclaimed);
    }
    isolated(scenario).await;
}

struct TempDir(std::path::PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl TempDir {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("nex-wecom-test-{}", Uuid::new_v4()));
        std::fs::create_dir(&p).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        Self(p)
    }
}

struct TestCallback {
    edge: Uuid,
    target: Uuid,
}
impl GrantVerifier for TestCallback {
    async fn verify(&self, v: Verification<'_>, _: &Call) -> core_domain::Result<Grant> {
        let nonce = v.envelope.nonce.clone();
        Ok(v.grant(
            RouteTarget {
                wid: self.edge,
                target: Target::Workspace,
            },
            Principal::Callback(format!("wecom:{}", self.target)),
            [nonce].into(),
            1,
            None,
        ))
    }
}
impl RequestAuth for TestCallback {
    fn authorize<'a>(
        &'a self,
        route: RouteId,
        parts: &'a Parts,
        call: &'a Call,
    ) -> BoxFuture<'a, core_domain::Result<WorkspaceContext>> {
        let digest = parts
            .headers
            .get("x-test-body-sha")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        Box::pin(async move {
            let raw = serde_json::to_vec(&RouteEnvelope {
                version: ROUTE_VERSION,
                wid: self.edge,
                target: Target::Workspace,
                route: format!("POST {}", route.0),
                session_id: None,
                session_version: None,
                cut_epoch: 1,
                request_id: Uuid::new_v4(),
                deadline: i64::MAX,
                nonce: digest,
            })
            .unwrap();
            self.check(
                SignedEnvelope {
                    raw: &raw,
                    signature: b"fixture",
                },
                "POST",
                route,
                call,
            )
            .await
        })
    }
}

async fn post_registry(router: &axum::Router, body: &Value) -> (u16, Value) {
    let raw = body.to_string();
    let sha = core_domain::domains::identity::hash(&raw);
    let req = Request::post(REGISTRY)
        .header("content-type", "application/json")
        .header("x-test-body-sha", sha)
        .body(Body::from(raw))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

async fn run_wecom_job(
    state: &AppState,
    ctx: &WorkspaceContext,
    fence: &core_domain::access::WriteFence,
    phase: jobs::Phase,
) -> core_domain::Result<Option<tokio::time::Instant>> {
    (JOBS[0].run)(jobs::Run {
        state: state.clone(),
        context: ctx.clone(),
        fence: fence.clone(),
        stop: state.shutdown.child_token(),
        phase,
    })
    .await
}

#[tokio::test]
async fn recover_installs_replays_without_resurrection_and_rejects_empty_replacement() {
    use core_domain::domains::wecom::Registration;
    use std::collections::{BTreeMap, BTreeSet};

    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = crate::domains::identity::job_context(db.wid, 1, &call())
            .await
            .unwrap();
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let legacy = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
             VALUES($1,'legacy-r','legacy-r','core')",
        )
        .bind(legacy)
        .execute(&db.admin)
        .await
        .unwrap();

        let expected = BTreeSet::from([primary, legacy]);
        let manifest = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: BTreeMap::from([
                (
                    primary,
                    vec![Registration {
                        bot: "w-main".into(),
                        connector: "c-main".into(),
                        created_at: 1,
                        verified: true,
                    }],
                ),
                (legacy, vec![]),
            ]),
        };
        let readiness = WecomReadiness::pending();
        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "fixture".into(),
                now: SystemTime::now,
            },
            store.clone(),
            Arc::new(TestCallback {
                edge: db.wid,
                target: primary,
            }),
        )
        .with_service(readiness.clone())
        .with_service(Cutover {
            expected: expected.clone(),
            inventory: manifest.clone(),
        });
        let router = http::router(&[INTERNAL_ROUTES], state.clone());
        // Before Recover completes, /internal/wecom/registry must fail closed
        // with 503 Busy (never 403 Forbidden).
        let (st, _) = post_registry(&router, &json!({"action":"verified"})).await;
        assert_eq!(st, 503);
        let (st, _) = post_registry(
            &router,
            &json!({"action":"claim","botId":"w-main","connectorId":"c-main"}),
        )
        .await;
        assert_eq!(st, 503);

        run_wecom_job(&state, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();
        assert!(readiness.is_ready());
        let (st, body) = post_registry(&router, &json!({"action":"verified"})).await;
        assert_eq!(st, 200);
        assert_eq!(body["items"], json!([["w-main", "c-main"]]));

        // Release the bot, then replay Recover with the original manifest:
        // must succeed without resurrecting the released bot.
        let (st, _) = post_registry(
            &router,
            &json!({"action":"release","botId":"w-main","connectorId":"c-main"}),
        )
        .await;
        assert_eq!(st, 200);
        run_wecom_job(&state, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();
        let (st, body) = post_registry(&router, &json!({"action":"verified"})).await;
        assert_eq!(st, 200);
        assert_eq!(body["items"], json!([]));

        // Restarting with an empty manifest replacement for the same cut must
        // block prematurely with 503 Busy (even though control.wecom_cutover
        // already exists in PG), fail Recover with InputMismatch, stay 503
        // fail-closed, and NOT cancel shutdown / stop lease renewal.
        let tampered_readiness = WecomReadiness::pending();
        let tampered_state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "fixture".into(),
                now: SystemTime::now,
            },
            store,
            Arc::new(TestCallback {
                edge: db.wid,
                target: primary,
            }),
        )
        .with_service(tampered_readiness.clone())
        .with_service(Cutover {
            expected,
            inventory: Inventory {
                cut_id: db.cut,
                cut_epoch: 1,
                accounts: BTreeMap::from([(primary, vec![]), (legacy, vec![])]),
            },
        });
        let tampered_router = http::router(&[INTERNAL_ROUTES], tampered_state.clone());
        let (st, _) = post_registry(&tampered_router, &json!({"action":"verified"})).await;
        assert_eq!(st, 503);
        let err = run_wecom_job(&tampered_state, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap_err();
        assert_eq!(err, CoreError::InputMismatch);
        assert!(!tampered_state.shutdown.is_cancelled());
        assert!(tampered_readiness.is_failed());
        let (st, _) = post_registry(&tampered_router, &json!({"action":"verified"})).await;
        assert_eq!(st, 503);
        let (st, _) = post_registry(
            &tampered_router,
            &json!({"action":"claim","botId":"w-new","connectorId":"c-new"}),
        )
        .await;
        assert_eq!(st, 503);
    })
    .await;
}

#[tokio::test]
async fn missing_cutover_fails_closed_without_fabricating_empty_inventory() {
    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = crate::domains::identity::job_context(db.wid, 1, &call())
            .await
            .unwrap();
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "fixture".into(),
                now: SystemTime::now,
            },
            store.clone(),
            Arc::new(TestCallback {
                edge: db.wid,
                target: primary,
            }),
        );
        run_wecom_job(&state, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();
        assert!(
            !store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_inventory_ready(db.cut, 1)
                .await
                .unwrap()
        );
        let router = http::router(&[INTERNAL_ROUTES], state);
        for body in [
            json!({"action":"verified"}),
            json!({"action":"available","botId":"w1","connectorId":"c1"}),
            json!({"action":"claim","botId":"w1","connectorId":"c1"}),
        ] {
            let (st, _) = post_registry(&router, &body).await;
            assert_eq!(st, 403, "body={body}");
        }
    })
    .await;
}

struct FakeDeps;
impl core_domain::domains::identity::Devices for FakeDeps {
    fn login<'a>(
        &'a self,
        _: Option<&'a str>,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, core_domain::domains::identity::DeviceSnapshot>
    {
        Box::pin(async {
            Ok(core_domain::domains::identity::DeviceSnapshot {
                online: Default::default(),
                name: None,
            })
        })
    }
    fn list<'a>(
        &'a self,
        _: &'a [core_wire::domains::identity::Client],
        _: &'a str,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, Value> {
        Box::pin(async { Ok(json!([])) })
    }
}
impl core_domain::domains::identity::IdentityChanges for FakeDeps {
    fn deliver<'a>(
        &'a self,
        _: &'a core_domain::domains::identity::Change,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

struct ToggleLegacy {
    quarantine_online: std::sync::atomic::AtomicBool,
    quarantines: tokio::sync::Mutex<Vec<(Uuid, Uuid, bool)>>,
}
impl ToggleLegacy {
    fn new(online: bool) -> Self {
        Self {
            quarantine_online: std::sync::atomic::AtomicBool::new(online),
            quarantines: Default::default(),
        }
    }
}
impl core_domain::domains::identity::LegacyAccounts for ToggleLegacy {
    fn prepare_refresh<'a>(
        &'a self,
        _: Uuid,
        _: &'a core_domain::access::Session,
        _: &'a str,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, core_wire::domains::identity::Login> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn confirm_refresh<'a>(
        &'a self,
        _: Uuid,
        _: &'a core_domain::access::Session,
        _: &'a str,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn logout<'a>(
        &'a self,
        _: Uuid,
        _: &'a core_domain::access::Session,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn quarantine<'a>(
        &'a self,
        wid: Uuid,
        deletion: Uuid,
        hold: bool,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, ()> {
        Box::pin(async move {
            if !self
                .quarantine_online
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err(CoreError::Busy);
            }
            self.quarantines.lock().await.push((wid, deletion, hold));
            Ok(())
        })
    }
    fn enroll<'a>(
        &'a self,
        _: Uuid,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn accept<'a>(
        &'a self,
        _: core_domain::domains::identity::LegacyGrant<'a>,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, core_wire::domains::identity::Login> {
        Box::pin(async {
            Ok(core_wire::domains::identity::Login {
                needs_nickname: false,
                token: "enrolled-token".into(),
                session_id: "enrolled-session".into(),
                version: 1,
                protocol: "native-v1".into(),
                core_id: "core".into(),
                expires_at: core_domain::domains::identity::now() + 86_400_000,
            })
        })
    }
    fn prepare_revoke<'a>(
        &'a self,
        _: Uuid,
        _: &'a core_domain::access::Session,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn prepare_delete<'a>(
        &'a self,
        _: Uuid,
        _: Uuid,
        _: &'a core_domain::access::Session,
        _: &'a str,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, core_wire::domains::identity::Upstream> {
        Box::pin(async {
            Ok(core_wire::domains::identity::Upstream {
                cookie: format!("nexbot_{}", "7".repeat(64)),
                subject: "legacy-sub-2".into(),
                csrf: "csrf-ok".into(),
                expires_at: core_domain::domains::identity::now() + 86_400_000,
                display_name: "Legacy2".into(),
                email: None,
                is_internal: false,
            })
        })
    }
}

async fn make_gateway(
    db: &Database,
    primary: Uuid,
    legacy_wids: &[Uuid],
    issuer_addr: std::net::SocketAddr,
    legacy_port: Arc<ToggleLegacy>,
    store: &core_store::postgres::PgStore,
) -> (
    TempDir,
    Arc<crate::domains::identity::Gateway>,
    WorkspaceContext,
    core_domain::access::WriteFence,
) {
    use crate::domains::identity::{
        Backend, Bindings, Endpoint, Gateway, Network, ProtectionLog, ProviderClient,
    };
    use core_domain::domains::identity::{Key, Vault};

    let ctx = crate::domains::identity::job_context(db.wid, 1, &call())
        .await
        .unwrap();
    let fence = ctx.claim(store, &call()).await.unwrap();
    let dir = TempDir::new();
    let protection = ProtectionLog::pending(&dir.0, db.cut, db.wid, true).unwrap();
    protection.activate(store).await.unwrap();
    let dummy_addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
    let key = |b: u8| Key::new(&[b; 32]).unwrap();
    let network = Network::new(
        primary,
        1,
        legacy_wids.iter().copied().collect(),
        Backend::new(Endpoint::Loopback(dummy_addr), key(1), 4).unwrap(),
        Backend::new(Endpoint::Loopback(dummy_addr), key(2), 4).unwrap(),
        key(3),
        &[],
    )
    .unwrap();
    let secret = b"0123456789abcdef0123456789abcdef";
    let gw = Arc::new(
        Gateway::new(
            store.clone(),
            ctx.clone(),
            network,
            ProviderClient::loopback(issuer_addr, Some(secret)).unwrap(),
            Vault::new(&[9; 32], None).unwrap(),
            ("core", "https://example.org"),
            Bindings {
                legacy: legacy_port,
                protection,
                index_key: key(4),
                devices: Arc::new(FakeDeps),
                events: Arc::new(FakeDeps),
            },
        )
        .unwrap()
        .with_wecom_readiness(WecomReadiness::pending()),
    );
    (dir, gw, ctx, fence)
}

#[tokio::test]
async fn confirmed_stop_deletion_releases_registry_while_unknown_isolation_and_offline_n_preserve_it()
 {
    use core_domain::domains::wecom::Registration;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::Ordering::SeqCst;

    isolated(|db| async move {
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let legacy = Uuid::new_v4();
        let legacy2 = Uuid::new_v4();
        for (wid, key) in [(legacy, "legacy-del"), (legacy2, "legacy-del-2")] {
            sqlx::query(
                "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
                 VALUES($1,$2,$2,'core')",
            )
            .bind(wid)
            .bind(key)
            .execute(&db.admin)
            .await
            .unwrap();
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer_addr = listener.local_addr().unwrap();
        let issuer_url = format!("http://{issuer_addr}");
        let issuer_app = axum::Router::new()
            .route(
                "/v1/nexbot/session",
                axum::routing::get(|| async {
                    axum::Json(json!({
                        "user": {
                            "userId": "legacy-sub-2",
                            "displayName": "Legacy2",
                            "isInternal": false
                        }
                    }))
                }),
            )
            .route(
                "/v1/nexbot/account/delete",
                post(|| async { (axum::http::StatusCode::ACCEPTED, axum::Json(json!({}))) }),
            );
        let issuer_task =
            tokio::spawn(async move { axum::serve(listener, issuer_app).await.unwrap() });

        let toggle = Arc::new(ToggleLegacy::new(true));
        let store = db.edge_store().await;
        let (_dir, gw, ctx, fence) =
            make_gateway(&db, primary, &[legacy, legacy2], issuer_addr, toggle.clone(), &store).await;
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO control.users(wid,id,display_name,status,created_at)
                   VALUES(app.current_wid(),'local-owner','Owner','active',1);
                 INSERT INTO control.external_identities(wid,id,user_id,protocol,issuer,subject,status,created_at)
                   VALUES(app.current_wid(),'ext-1','local-owner','native-v1','{issuer_url}','primary-sub','active',1);
                 INSERT INTO control.identity_provider(wid,id,type,base_url,display_name,external_identity_id,connected,version)
                   VALUES(app.current_wid(),1,'nex-user','{issuer_url}','Test','ext-1',true,1);
                 INSERT INTO control.identity(wid,issuer,subject,target_wid,verified_at,version)
                   VALUES(app.current_wid(),'{issuer_url}','legacy-sub','{legacy}',clock_timestamp(),1),
                         (app.current_wid(),'{issuer_url}','legacy-sub-2','{legacy2}',clock_timestamp(),1);"
            ),
        )
        .await;

        let expected = BTreeSet::from([primary, legacy, legacy2]);
        let manifest = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: BTreeMap::from([
                (primary, vec![]),
                (
                    legacy,
                    vec![Registration {
                        bot: "w-legacy".into(),
                        connector: "c-legacy".into(),
                        created_at: 1,
                        verified: true,
                    }],
                ),
                (
                    legacy2,
                    vec![Registration {
                        bot: "w-direct".into(),
                        connector: "c-direct".into(),
                        created_at: 2,
                        verified: true,
                    }],
                ),
            ]),
        };
        let state = AppState::new(
            CancellationToken::new(),
            Config {
                core_id: "fixture".into(),
                now: SystemTime::now,
            },
            store.clone(),
            Arc::new(TestCallback {
                edge: db.wid,
                target: primary,
            }),
        )
        .with_service(gw.clone())
        .with_service(gw.wecom_readiness())
        .with_service(Cutover {
            expected,
            inventory: manifest,
        });
        run_wecom_job(&state, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();

        // Phase A: unknown deletion (isolated) must NEVER release wecom_registry;
        // reconcile_not_deleted restores the account with its registration intact.
        let del_unknown = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.start_identity_effect(&del_unknown.to_string(), "delete", &legacy.to_string())
            .await
            .unwrap();
        tx.finish_identity_effect(&del_unknown.to_string(), "unknown")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        run_wecom_job(&state, &ctx, &fence, jobs::Phase::Tick)
            .await
            .unwrap();
        assert!(toggle.quarantines.lock().await.is_empty());
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_verified(legacy, "")
                .await
                .unwrap(),
            vec![("w-legacy".into(), "c-legacy".into())]
        );
        gw.reconcile_not_deleted(legacy, del_unknown, "upstream-alive", &call())
            .await
            .unwrap();
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_verified(legacy, "")
                .await
                .unwrap(),
            vec![("w-legacy".into(), "c-legacy".into())]
        );

        // Phase B: reconcile_deleted while N is offline must NOT release yet;
        // once N comes back online and confirms quarantine(hold=true), wecom.registry
        // releases the BotID so primary can claim it.
        let del_done = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.start_identity_effect(&del_done.to_string(), "delete", &legacy.to_string())
            .await
            .unwrap();
        tx.finish_identity_effect(&del_done.to_string(), "unknown")
            .await
            .unwrap();
        tx.commit().await.unwrap();

        toggle.quarantine_online.store(false, SeqCst);
        gw.reconcile_deleted(legacy, del_done, "upstream-deleted", &call())
            .await
            .unwrap();
        // N was offline -> quarantine did not confirm stop -> registry MUST remain held.
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_has_registry_rows(legacy)
                .await
                .unwrap()
        );
        run_wecom_job(&state, &ctx, &fence, jobs::Phase::Tick)
            .await
            .unwrap();
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_has_registry_rows(legacy)
                .await
                .unwrap()
        );

        let retry_at = gw.wecom_readiness().cleanup.lock().await.backoff[&legacy].1;
        toggle.quarantine_online.store(true, SeqCst);
        tokio::time::sleep_until(retry_at).await;
        run_wecom_job(&state, &ctx, &fence, jobs::Phase::Tick)
            .await
            .unwrap();
        assert!(
            toggle
                .quarantines
                .lock()
                .await
                .contains(&(legacy, del_done, true))
        );
        assert!(
            !store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_has_registry_rows(legacy)
                .await
                .unwrap()
        );
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.wecom_registry(primary, "claim", "w-legacy", "c-reclaimed")
            .await
            .unwrap();
        tx.commit().await.unwrap();

        // Phase C: immediate POST /api/account/delete with confirmed stop releases right away.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.record_legacy(
            &core_store::domains::identity::Locator {
                wid: legacy2,
                session: core_domain::access::Session {
                    id: "old-sid".into(),
                    version: 1,
                },
                issuer: issuer_url,
                subject: "legacy-sub-2".into(),
            },
            &core_domain::domains::identity::sha(b"legacy-del-token"),
            core_domain::domains::identity::now() + 60_000,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let (public, _) = gw.clone().install(CancellationToken::new());
        let assets = crate::domains::public_assets::Assets::new(
            None,
            "https://example.org",
            true,
            true,
            crate::domains::public_assets::Downloads::new(None).unwrap(),
        )
        .unwrap();
        let router = crate::router(public.with_service(assets));
        let req = Request::post("/api/account/delete")
            .header("content-type", "application/json")
            .header("host", "example.org")
            .header("origin", "https://example.org")
            .header("cookie", "nex=legacy-del-token")
            .body(Body::from(json!({"confirm":"DELETE"}).to_string()))
            .unwrap();
        let resp = router.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), 202);
        assert!(
            toggle
                .quarantines
                .lock()
                .await
                .iter()
                .any(|(w, _, hold)| *w == legacy2 && *hold)
        );
        assert!(
            !store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_has_registry_rows(legacy2)
                .await
                .unwrap()
        );
        issuer_task.abort();
    })
    .await;
}

#[tokio::test]
async fn wecom_cutover_blocks_new_account_enroll_until_recover_then_enrolls_atomically() {
    use axum::{Json, Router};
    use std::collections::{BTreeMap, BTreeSet};

    isolated(|db| async move {
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer_addr = listener.local_addr().unwrap();
        let issuer_url = format!("http://{issuer_addr}");
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let verifications = Arc::new(AtomicUsize::new(0));
        let checked = verifications.clone();
        let user = |sub: &str| json!({"userId":sub,"displayName":"Brand New","isInternal":false});
        let cookie = |digit: &str| format!("nexbot_session=nexbot_{}", digit.repeat(64));
        let issuer_app = Router::new()
            .route(
                "/v1/nexbot/login",
                post(move |Json(body): Json<Value>| async move {
                    let (sub, digit) = match body["email"].as_str() {
                        Some("new@example.org") => ("brand-new-sub", "b"),
                        Some("new2@example.org") => ("brand-new-sub-2", "c"),
                        _ => panic!("unexpected login"),
                    };
                    (
                        [("set-cookie", format!("{}; HttpOnly; Max-Age=600000", cookie(digit)))],
                        Json(json!({"user":user(sub),"csrfToken":"local-csrf"})),
                    )
                }),
            )
            .route(
                "/v1/nexbot/session",
                axum::routing::get(move |headers: axum::http::HeaderMap| {
                    let checked = checked.clone();
                    async move {
                        let raw = headers["cookie"].to_str().unwrap();
                        let sub = if raw == cookie("b") {
                            "brand-new-sub"
                        } else {
                            assert_eq!(raw, cookie("c"));
                            "brand-new-sub-2"
                        };
                        checked.fetch_add(1, SeqCst);
                        Json(json!({"user":user(sub)}))
                    }
                }),
            );
        let issuer_task = tokio::spawn(async move { axum::serve(listener, issuer_app).await.unwrap() });

        let toggle = Arc::new(ToggleLegacy::new(true));
        let store = db.edge_store().await;
        let (_dir, gw, ctx, fence) =
            make_gateway(&db, primary, &[], issuer_addr, toggle, &store).await;
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO control.users(wid,id,display_name,status,created_at)
                   VALUES(app.current_wid(),'local-owner','Owner','active',1);
                 INSERT INTO control.external_identities(wid,id,user_id,protocol,issuer,subject,status,created_at)
                   VALUES(app.current_wid(),'ext-1','local-owner','native-v1','{issuer_url}','primary-sub','active',1);
                 INSERT INTO control.identity_provider(wid,id,type,base_url,display_name,external_identity_id,connected,version)
                   VALUES(app.current_wid(),1,'nex-user','{issuer_url}','Test','ext-1',true,1);"
            ),
        )
        .await;

        let (public, _internal) = gw.clone().install(CancellationToken::new());
        let assets = crate::domains::public_assets::Assets::new(
            None,
            "https://example.org",
            true,
            true,
            crate::domains::public_assets::Downloads::new(None).unwrap(),
        )
        .unwrap();
        let public = public
            .with_service(assets)
            .with_wecom_cutover(Cutover {
                expected: BTreeSet::from([primary]),
                inventory: Inventory {
                    cut_id: db.cut,
                    cut_epoch: 1,
                    accounts: BTreeMap::from([(primary, vec![])]),
                },
            })
            .unwrap();
        let router = crate::router(public.clone());
        let post_json = |path: &'static str, payload: Value| {
            let router = router.clone();
            async move {
                let req = Request::post(path)
                    .header("content-type", "application/json")
                    .header("host", "example.org")
                    .header("origin", "https://example.org")
                    .body(Body::from(payload.to_string()))
                    .unwrap();
                let resp = router.oneshot(req).await.unwrap();
                let status = resp.status().as_u16();
                let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.unwrap();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null))
            }
        };

        // Before wecom.registry Recover runs, new-account enrollment must fail
        // closed (503 Busy) and roll back control.identity.
        let (st, mut ch) = post_json("/api/auth/start", json!({"account":"new@example.org"})).await;
        assert_eq!(st, 200);
        ch["password"] = json!("temporary");
        let (st, _) = post_json("/api/auth/respond", ch).await;
        assert_eq!(st, 503);
        let enrolled_before: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.identity WHERE wid=$1 AND subject='brand-new-sub'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(enrolled_before, 0);
        assert_eq!(verifications.load(SeqCst), 1);
        assert_eq!(gw.wecom_readiness().check(), Err(CoreError::Busy));

        // Once wecom.registry Recover installs the manifest, the same login
        // enrolls control.identity and control.wecom_participant atomically.
        run_wecom_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();
        let (st, mut ch) = post_json("/api/auth/start", json!({"account":"new@example.org"})).await;
        assert_eq!(st, 200);
        ch["password"] = json!("temporary");
        let (st, response) = post_json("/api/auth/respond", ch).await;
        assert_eq!(st, 200, "error={:?}", response["error"]);
        assert_eq!(verifications.load(SeqCst), 2);
        assert!(gw.wecom_readiness().is_ready());
        let new_wid: Uuid = sqlx::query_scalar(
            "SELECT target_wid FROM control.identity WHERE wid=$1 AND subject='brand-new-sub'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        let participant: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.wecom_participant WHERE wid=$1 AND cut_id=$2 AND cut_epoch=1 AND target_wid=$3)",
        )
        .bind(db.wid)
        .bind(db.cut)
        .bind(new_wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(participant);

        // On restart, even though control.wecom_cutover is already installed in
        // PG, a new Gateway starting Pending must block new-account enrollment
        // with 503 Busy until Recover verifies the manifest fingerprint.
        public.shutdown.cancel();
        db.phase("RUST_ACTIVE").await;
        let store2 = db.edge_store().await;
        let toggle2 = Arc::new(ToggleLegacy::new(true));
        let (_dir2, gw2, ctx2, fence2) =
            make_gateway(&db, primary, &[], issuer_addr, toggle2, &store2).await;
        assert_ne!(fence.owner_boot(), fence2.owner_boot());
        assert!(fence2.epoch() > fence.epoch());
        let (public2, _) = gw2.clone().install(CancellationToken::new());
        let assets2 = crate::domains::public_assets::Assets::new(
            None,
            "https://example.org",
            true,
            true,
            crate::domains::public_assets::Downloads::new(None).unwrap(),
        )
        .unwrap();
        let public2 = public2
            .with_service(assets2)
            .with_wecom_cutover(Cutover {
                expected: BTreeSet::from([primary]),
                inventory: Inventory {
                    cut_id: db.cut,
                    cut_epoch: 1,
                    accounts: BTreeMap::from([(
                        primary,
                        vec![core_domain::domains::wecom::Registration {
                            bot: "w-tampered".into(),
                            connector: "c-tampered".into(),
                            created_at: 1,
                            verified: true,
                        }],
                    )]),
                },
            })
            .unwrap();
        let router2 = crate::router(public2.clone());
        let post_json2 = |path: &'static str, payload: Value| {
            let router = router2.clone();
            async move {
                let req = Request::post(path)
                    .header("content-type", "application/json")
                    .header("host", "example.org")
                    .header("origin", "https://example.org")
                    .body(Body::from(payload.to_string()))
                    .unwrap();
                let resp = router.oneshot(req).await.unwrap();
                let status = resp.status().as_u16();
                let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.unwrap();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null))
            }
        };
        let (st, mut ch) =
            post_json2("/api/auth/start", json!({"account":"new2@example.org"})).await;
        assert_eq!(st, 200);
        ch["password"] = json!("temporary");
        let (st, _) = post_json2("/api/auth/respond", ch).await;
        assert_eq!(st, 503);

        // Tampered Recover fails InputMismatch without cancelling shutdown and
        // stays permanently fail-closed (503 Busy) on enrollment.
        let err = run_wecom_job(&public2, &ctx2, &fence2, jobs::Phase::Recover)
            .await
            .unwrap_err();
        assert_eq!(err, CoreError::InputMismatch);
        assert!(!public2.shutdown.is_cancelled());
        assert!(gw2.wecom_readiness().is_failed());
        let (st, mut ch) =
            post_json2("/api/auth/start", json!({"account":"new2@example.org"})).await;
        assert_eq!(st, 200);
        ch["password"] = json!("temporary");
        let (st, _) = post_json2("/api/auth/respond", ch).await;
        assert_eq!(st, 503);
        let enrolled_after_fail: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.identity WHERE wid=$1 AND subject='brand-new-sub-2'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(enrolled_after_fail, 0);
        assert_eq!(verifications.load(SeqCst), 4);

        issuer_task.abort();
    })
    .await;
}

struct SelectiveLegacy {
    failing: std::collections::BTreeSet<Uuid>,
    in_flight: std::sync::atomic::AtomicUsize,
    peak: std::sync::atomic::AtomicUsize,
    confirmed: tokio::sync::Mutex<Vec<(Uuid, Uuid)>>,
}

impl core_domain::domains::identity::LegacyAccounts for SelectiveLegacy {
    fn prepare_refresh<'a>(
        &'a self,
        _: Uuid,
        _: &'a core_domain::access::Session,
        _: &'a str,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, core_wire::domains::identity::Login> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn confirm_refresh<'a>(
        &'a self,
        _: Uuid,
        _: &'a core_domain::access::Session,
        _: &'a str,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn logout<'a>(
        &'a self,
        _: Uuid,
        _: &'a core_domain::access::Session,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn quarantine<'a>(
        &'a self,
        wid: Uuid,
        deletion: Uuid,
        hold: bool,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, ()> {
        Box::pin(async move {
            use std::sync::atomic::Ordering::SeqCst;
            assert!(hold);
            let cur = self.in_flight.fetch_add(1, SeqCst) + 1;
            self.peak.fetch_max(cur, SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            self.in_flight.fetch_sub(1, SeqCst);
            if self.failing.contains(&wid) {
                return Err(CoreError::Busy);
            }
            self.confirmed.lock().await.push((wid, deletion));
            Ok(())
        })
    }
    fn enroll<'a>(
        &'a self,
        _: Uuid,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn accept<'a>(
        &'a self,
        _: core_domain::domains::identity::LegacyGrant<'a>,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, core_wire::domains::identity::Login> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn prepare_revoke<'a>(
        &'a self,
        _: Uuid,
        _: &'a core_domain::access::Session,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
    fn prepare_delete<'a>(
        &'a self,
        _: Uuid,
        _: Uuid,
        _: &'a core_domain::access::Session,
        _: &'a str,
        _: &'a Call,
    ) -> core_domain::domains::identity::Pending<'a, core_wire::domains::identity::Upstream> {
        Box::pin(async { Err(CoreError::Forbidden) })
    }
}

#[tokio::test]
async fn deleted_pending_fair_cursor_backoff_and_budget_do_not_starve_33rd_or_block_expiry() {
    use crate::domains::identity::{
        Backend, Bindings, Endpoint, Gateway, Network, ProtectionLog, ProviderClient,
    };
    use core_domain::domains::{
        identity::{Key, Vault},
        wecom::Registration,
    };
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::Ordering::SeqCst;

    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = crate::domains::identity::job_context(db.wid, 1, &call())
            .await
            .unwrap();
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();

        let mut legacy_wids: Vec<Uuid> = (0..33).map(|_| Uuid::new_v4()).collect();
        legacy_wids.sort();
        for (idx, wid) in legacy_wids.iter().enumerate() {
            sqlx::query(
                "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
                 VALUES($1,$2,$2,'core')",
            )
            .bind(wid)
            .bind(format!("legacy-fair-{idx}"))
            .execute(&db.admin)
            .await
            .unwrap();
        }
        let failing: BTreeSet<Uuid> = legacy_wids[..32].iter().copied().collect();
        let lucky = legacy_wids[32];
        let legacy_port = Arc::new(SelectiveLegacy {
            failing: failing.clone(),
            in_flight: Default::default(),
            peak: Default::default(),
            confirmed: Default::default(),
        });

        let dir = TempDir::new();
        let protection = ProtectionLog::pending(&dir.0, db.cut, db.wid, true).unwrap();
        protection.activate(&store).await.unwrap();
        let dummy_addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let key = |b: u8| Key::new(&[b; 32]).unwrap();
        let network = Network::new(
            primary,
            1,
            legacy_wids.iter().copied().collect(),
            Backend::new(Endpoint::Loopback(dummy_addr), key(1), 4).unwrap(),
            Backend::new(Endpoint::Loopback(dummy_addr), key(2), 4).unwrap(),
            key(3),
            &[],
        )
        .unwrap();
        let gw = Arc::new(
            Gateway::new(
                store.clone(),
                ctx.clone(),
                network,
                ProviderClient::loopback(dummy_addr, None).unwrap(),
                Vault::new(&[9; 32], None).unwrap(),
                ("core", "https://example.org"),
                Bindings {
                    legacy: legacy_port.clone(),
                    protection,
                    index_key: key(4),
                    devices: Arc::new(FakeDeps),
                    events: Arc::new(FakeDeps),
                },
            )
            .unwrap()
            .with_wecom_readiness(WecomReadiness::pending()),
        );

        let issuer_url = "http://127.0.0.1:1";
        let mut seed = format!(
            "INSERT INTO control.users(wid,id,display_name,status,created_at)
               VALUES(app.current_wid(),'local-owner','Owner','active',1);
             INSERT INTO control.external_identities(wid,id,user_id,protocol,issuer,subject,status,created_at)
               VALUES(app.current_wid(),'ext-1','local-owner','native-v1','{issuer_url}','primary-sub','active',1);
             INSERT INTO control.identity_provider(wid,id,type,base_url,display_name,external_identity_id,connected,version)
               VALUES(app.current_wid(),1,'nex-user','{issuer_url}','Test','ext-1',true,1);"
        );
        for (idx, wid) in legacy_wids.iter().enumerate() {
            seed.push_str(&format!(
                "INSERT INTO control.identity(wid,issuer,subject,target_wid,verified_at,version)
                   VALUES(app.current_wid(),'{issuer_url}','fair-sub-{idx}','{wid}',clock_timestamp(),1);"
            ));
        }
        db.seed(&store, &ctx, &fence, &seed).await;

        let mut expected = BTreeSet::from([primary]);
        expected.extend(legacy_wids.iter().copied());
        let mut accounts = BTreeMap::from([(primary, vec![])]);
        for (idx, wid) in legacy_wids.iter().enumerate() {
            accounts.insert(
                *wid,
                vec![Registration {
                    bot: format!("w-fair-{idx:02}"),
                    connector: format!("c-fair-{idx:02}"),
                    created_at: 1,
                    verified: true,
                }],
            );
        }
        let (public, _) = gw.clone().install(CancellationToken::new());
        let public = public
            .with_wecom_cutover(Cutover {
                expected,
                inventory: Inventory {
                    cut_id: db.cut,
                    cut_epoch: 1,
                    accounts,
                },
            })
            .unwrap();
        run_wecom_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();

        // Insert an expired provisional row on primary to verify wecom_expire
        // is never blocked by failing legacy deletion probes.
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO control.wecom_registry(wid,wecom_bot_id,target_wid,connector_id,expires_at)
                 VALUES(app.current_wid(),'w-expired','{primary}','c-exp',1)"
            ),
        )
        .await;

        // Confirm all 33 legacy accounts as deleted in PG.
        let mut del_ids = BTreeMap::new();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        for &wid in &legacy_wids {
            let del = Uuid::new_v4();
            tx.start_identity_effect(&del.to_string(), "delete", &wid.to_string())
                .await
                .unwrap();
            tx.finish_identity_effect(&del.to_string(), "unknown")
                .await
                .unwrap();
            tx.confirm_deleted(del, wid, "confirmed-fair")
                .await
                .unwrap();
            del_ids.insert(wid, del);
        }
        tx.commit().await.unwrap();

        // Run ticks: expired row must be cleaned immediately and the 33rd account
        // must be confirmed & released despite the first 32 continuously failing.
        run_wecom_job(&public, &ctx, &fence, jobs::Phase::Tick)
            .await
            .unwrap();

        assert!(
            !store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_has_registry_rows(primary)
                .await
                .unwrap(),
            "wecom_expire must clear expired rows even when 32 legacy accounts fail"
        );
        assert!(
            !store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_has_registry_rows(lucky)
                .await
                .unwrap(),
            "33rd account must not be starved by the first 32 failing accounts"
        );
        assert!(
            legacy_port
                .confirmed
                .lock()
                .await
                .contains(&(lucky, del_ids[&lucky]))
        );
        assert!(legacy_port.peak.load(SeqCst) <= DELETED_CONCURRENCY);
        for &bad in &failing {
            assert!(
                store
                    .read(&ctx)
                    .await
                    .unwrap()
                    .wecom_has_registry_rows(bad)
                    .await
                    .unwrap(),
                "unconfirmed failing account must retain its registry row"
            );
        }

        // allow_legacy remains strict: unenrolled/unknown workspace is rejected.
        assert_eq!(
            gw.confirm_legacy_stop(Uuid::new_v4(), Uuid::new_v4(), &call())
                .await,
            Err(CoreError::Forbidden)
        );
    })
    .await;
}

async fn run_bridge_job(
    state: &AppState,
    ctx: &WorkspaceContext,
    fence: &core_domain::access::WriteFence,
    phase: jobs::Phase,
) -> core_domain::Result<Option<tokio::time::Instant>> {
    (JOBS[1].run)(jobs::Run {
        state: state.clone(),
        context: ctx.clone(),
        fence: fence.clone(),
        stop: state.shutdown.child_token(),
        phase,
    })
    .await
}

#[tokio::test]
async fn legacy_wecom_bridge_end_to_end_events_pull_ack_readiness_and_security() {
    use crate::domains::identity::{
        Backend, Bindings, Endpoint, Gateway, Network, ProtectionLog, ProviderClient,
    };
    use axum::{Json, Router, body::Bytes, http::HeaderMap};
    use core_domain::domains::{
        identity::{Key, Proof, Vault, hash, hex, sha},
        wecom::{ACK_PATH, EVENTS_PATH, PULL_PATH, QUARANTINE_PATH, now, sign_legacy_reply},
    };
    use core_wire::{
        domains::identity::{ENVELOPE, SIGNATURE},
        internal::RouteEnvelope,
    };
    use std::collections::{BTreeMap, BTreeSet, VecDeque};
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};

    #[derive(Default)]
    struct MockNodeState {
        events_calls: AtomicUsize,
        pull_wids: tokio::sync::Mutex<Vec<Uuid>>,
        acked: tokio::sync::Mutex<Vec<(Uuid, Vec<Value>)>>,
        event_queue: tokio::sync::Mutex<VecDeque<(u64, Vec<Uuid>)>>,
        ops_by_wid: tokio::sync::Mutex<BTreeMap<Uuid, VecDeque<Value>>>,
        corrupt_proof: AtomicBool,
        bare_quarantine: AtomicBool,
        last_after_seq: AtomicU64,
    }

    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = crate::domains::identity::job_context(db.wid, 1, &call())
            .await
            .unwrap();
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let legacy = Uuid::new_v4();
        let untrusted = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
             VALUES($1,'legacy-e2e','legacy-e2e','core')",
        )
        .bind(legacy)
        .execute(&db.admin)
        .await
        .unwrap();

        let g_to_n_key = Key::new(&[0x33; 32]).unwrap();
        let mock_state = Arc::new(MockNodeState::default());
        let srv_state = mock_state.clone();
        let srv_key = g_to_n_key.clone();
        let edge_wid = db.wid;

        let verify_req = move |h: &HeaderMap, path: &str, data: &[u8]| -> RouteEnvelope {
            let proof = Proof::decode(
                h[ENVELOPE].to_str().unwrap(),
                h[SIGNATURE].to_str().unwrap(),
            )
            .unwrap();
            let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
            srv_key
                .verify(
                    proof.signed(),
                    &env,
                    RouteTarget {
                        wid: env.wid,
                        target: Target::Legacy,
                    },
                    1,
                    path,
                )
                .unwrap();
            assert_eq!(env.route, format!("POST {path}"));
            assert!(env.session_id.is_none());
            assert!(
                env.nonce
                    .ends_with(&format!("~body~{}.{}", hex(&sha(data)), hash(path)))
            );
            env
        };

        let srv_key2 = g_to_n_key.clone();
        let app = Router::new().fallback(
            move |uri: axum::http::Uri, h: HeaderMap, data: Bytes| {
                let state = srv_state.clone();
                let key = srv_key2.clone();
                let verify = verify_req.clone();
                async move {
                    let path = uri.path();
                    let env = verify(&h, path, &data);
                    let req: Value = serde_json::from_slice(&data).unwrap();
                    let sign = |body: String| {
                        let proof = if state.corrupt_proof.load(SeqCst) {
                            let bad = key.routing_digest("legacy-cli-reply", &env.wid.to_string());
                            let rk = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, bad.as_bytes());
                            let msg = format!(
                                "{}\n{}\n{}\n{}\n{}",
                                env.cut_epoch, env.request_id, env.nonce, env.deadline, body
                            );
                            base64::Engine::encode(
                                &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                                ring::hmac::sign(&rk, msg.as_bytes()).as_ref(),
                            )
                        } else {
                            sign_legacy_reply(&key, &env, &body)
                        };
                        Json(json!({"proof": proof, "body": body}))
                    };
                    match path {
                        EVENTS_PATH => {
                            assert_eq!(env.wid, edge_wid);
                            assert!(req["waitMs"].as_u64().unwrap() <= 4000);
                            state.events_calls.fetch_add(1, SeqCst);
                            state
                                .last_after_seq
                                .store(req["afterSeq"].as_u64().unwrap(), SeqCst);
                            let next = state.event_queue.lock().await.pop_front();
                            let (seq, wids) = next.unwrap_or((0, vec![]));
                            let wids: Vec<String> =
                                wids.into_iter().map(|w| w.to_string()).collect();
                            sign(json!({"seq": seq, "wids": wids}).to_string())
                        }
                        PULL_PATH => {
                            state.pull_wids.lock().await.push(env.wid);
                            let mut map = state.ops_by_wid.lock().await;
                            let ops = map
                                .get_mut(&env.wid)
                                .and_then(VecDeque::pop_front)
                                .unwrap_or_else(|| json!([]));
                            sign(json!({"ops": ops, "more": false}).to_string())
                        }
                        ACK_PATH => {
                            let results = req["results"].as_array().unwrap().clone();
                            state.acked.lock().await.push((env.wid, results));
                            sign(json!({"ok": true}).to_string())
                        }
                        QUARANTINE_PATH => {
                            if state.bare_quarantine.load(SeqCst) {
                                Json(json!({"ok": true}))
                            } else {
                                sign(
                                    json!({
                                        "ok": true,
                                        "wid": env.wid.to_string(),
                                        "deletionId": req["deletionId"],
                                        "held": true,
                                        "isolated": true,
                                        "wecomStopped": true,
                                    })
                                    .to_string(),
                                )
                            }
                        }
                        other => panic!("unexpected path {other}"),
                    }
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let node_addr = listener.local_addr().unwrap();
        let node_task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = TempDir::new();
        let protection = ProtectionLog::pending(&dir.0, db.cut, db.wid, true).unwrap();
        protection.activate(&store).await.unwrap();
        let dummy_addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let network = Network::new(
            primary,
            1,
            [legacy].into(),
            Backend::new(Endpoint::Loopback(dummy_addr), Key::new(&[1; 32]).unwrap(), 4).unwrap(),
            Backend::new(Endpoint::Loopback(node_addr), g_to_n_key, 4).unwrap(),
            Key::new(&[3; 32]).unwrap(),
            &[],
        )
        .unwrap();
        let real_legacy = Arc::new(network.accounts());
        let gw = Arc::new(
            Gateway::new(
                store.clone(),
                ctx.clone(),
                network,
                ProviderClient::loopback(dummy_addr, None).unwrap(),
                Vault::new(&[9; 32], None).unwrap(),
                ("core", "https://example.org"),
                Bindings {
                    legacy: real_legacy,
                    protection,
                    index_key: Key::new(&[4; 32]).unwrap(),
                    devices: Arc::new(FakeDeps),
                    events: Arc::new(FakeDeps),
                },
            )
            .unwrap()
            .with_wecom_readiness(WecomReadiness::pending()),
        );
        let (public, _) = gw.clone().install(CancellationToken::new());
        let public = public
            .with_wecom_cutover(Cutover {
                expected: BTreeSet::from([primary, legacy]),
                inventory: Inventory {
                    cut_id: db.cut,
                    cut_epoch: 1,
                    accounts: BTreeMap::from([(primary, vec![]), (legacy, vec![])]),
                },
            })
            .unwrap();

        // 1) Before wecom.registry Recover completes, wecom.legacy_bridge must stay
        // fail-closed (Busy) and send ZERO HTTP calls to N.
        assert_eq!(
            run_bridge_job(&public, &ctx, &fence, jobs::Phase::Recover).await,
            Err(CoreError::Busy)
        );
        assert_eq!(mock_state.events_calls.load(SeqCst), 0);

        // 2) Run wecom.registry Recover -> readiness opens, then bridge Recover succeeds.
        run_wecom_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();
        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();

        // 3) Enqueue events with legacy + untrusted wid, plus ops (claim -> verify -> held -> verified).
        let at = now();
        let op_claim = Uuid::new_v4();
        let op_verify = Uuid::new_v4();
        let op_verified = Uuid::new_v4();
        mock_state
            .event_queue
            .lock()
            .await
            .push_back((5, vec![untrusted, legacy]));
        mock_state.ops_by_wid.lock().await.insert(
            legacy,
            VecDeque::from([json!([
                {
                    "opId": op_claim,
                    "action": "claim",
                    "botId": "bot-n1",
                    "connectorId": "conn-n1",
                    "generation": 1,
                    "createdAt": at - 1_000
                },
                {
                    "opId": op_verify,
                    "action": "verify",
                    "botId": "bot-n1",
                    "connectorId": "conn-n1",
                    "generation": 1,
                    "createdAt": at - 1_000
                },
                {
                    "opId": op_verified,
                    "action": "verified",
                    "botId": "",
                    "connectorId": "",
                    "generation": 0,
                    "createdAt": 0,
                    "after": ""
                }
            ])]),
        );

        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
            .await
            .unwrap();
        // Untrusted wid must NEVER be pulled or acked.
        assert_eq!(*mock_state.pull_wids.lock().await, vec![legacy]);
        let acked = mock_state.acked.lock().await.clone();
        assert_eq!(acked.len(), 1);
        assert_eq!(acked[0].0, legacy);
        assert_eq!(acked[0].1.len(), 3);
        assert_eq!(acked[0].1[0]["ok"], true);
        assert_eq!(acked[0].1[0]["verified"], false);
        assert_eq!(acked[0].1[1]["ok"], true);
        assert_eq!(acked[0].1[1]["verified"], true);
        assert!(acked[0].1[1].as_object().unwrap().contains_key("expiresAt"));
        assert!(acked[0].1[1]["expiresAt"].is_null());
        assert_eq!(acked[0].1[2]["ok"], true);
        assert_eq!(acked[0].1[2]["items"], json!([["bot-n1", "conn-n1"]]));
        assert_eq!(acked[0].1[2]["hasMore"], false);

        // 4) Corrupt reply proof (wrong domain) is rejected without polling/mutating PG.
        mock_state.corrupt_proof.store(true, SeqCst);
        mock_state
            .event_queue
            .lock()
            .await
            .push_back((6, vec![legacy]));
        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
            .await
            .unwrap();
        assert_eq!(mock_state.pull_wids.lock().await.len(), 1);
        mock_state.corrupt_proof.store(false, SeqCst);

        // 5) Real NodeAccounts quarantine(hold=true) rejects bare {ok:true} and
        // releases ONLY once N returns a signed legacy-wecom-reply stop-proof.
        let issuer_url = "http://127.0.0.1:1";
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO control.users(wid,id,display_name,status,created_at)
                   VALUES(app.current_wid(),'local-owner','Owner','active',1);
                 INSERT INTO control.external_identities(wid,id,user_id,protocol,issuer,subject,status,created_at)
                   VALUES(app.current_wid(),'ext-1','local-owner','native-v1','{issuer_url}','primary-sub','active',1);
                 INSERT INTO control.identity_provider(wid,id,type,base_url,display_name,external_identity_id,connected,version)
                   VALUES(app.current_wid(),1,'nex-user','{issuer_url}','Test','ext-1',true,1);
                 INSERT INTO control.identity(wid,issuer,subject,target_wid,verified_at,version)
                   VALUES(app.current_wid(),'{issuer_url}','legacy-e2e-sub','{legacy}',clock_timestamp(),1);"
            ),
        )
        .await;
        let del = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.start_identity_effect(&del.to_string(), "delete", &legacy.to_string())
            .await
            .unwrap();
        tx.finish_identity_effect(&del.to_string(), "unknown")
            .await
            .unwrap();
        tx.confirm_deleted(del, legacy, "confirmed-e2e")
            .await
            .unwrap();
        tx.commit().await.unwrap();

        // Bare {ok:true} MUST NOT release the registry!
        mock_state.bare_quarantine.store(true, SeqCst);
        run_wecom_job(&public, &ctx, &fence, jobs::Phase::Tick)
            .await
            .unwrap();
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_has_registry_rows(legacy)
                .await
                .unwrap()
        );

        // Signed stop-proof MUST confirm and release the registry!
        mock_state.bare_quarantine.store(false, SeqCst);
        // Reset backoff by creating a fresh readiness with Ready state or wait:
        // direct confirm_legacy_stop + release verifies the full real HTTP stop-proof.
        gw.confirm_legacy_stop(legacy, del, &call()).await.unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_eq!(tx.wecom_release_deleted_account(legacy, del).await.unwrap(), 1);
        tx.commit().await.unwrap();
        assert!(
            !store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_has_registry_rows(legacy)
                .await
                .unwrap()
        );

        node_task.abort();
    })
    .await;
}

#[tokio::test]
async fn legacy_wecom_bridge_revalidates_before_every_ack_chunk_and_blocks_stale_permits() {
    use crate::domains::identity::{
        Backend, Bindings, Endpoint, Gateway, Network, ProtectionLog, ProviderClient,
    };
    use axum::{Json, Router, body::Bytes, http::HeaderMap};
    use core_domain::domains::{
        identity::{Key, Proof, Vault},
        wecom::{
            ACK_PATH, BridgeAction, BridgeOp, EVENTS_PATH, PULL_PATH, Registration, WINDOW, now,
            sign_legacy_reply,
        },
    };
    use core_store::domains::identity::protection::{Action, Protection};
    use core_wire::{
        domains::identity::{ENVELOPE, SIGNATURE},
        internal::RouteEnvelope,
    };
    use std::collections::{BTreeMap, BTreeSet, VecDeque};
    use std::sync::atomic::{AtomicU8, Ordering::SeqCst};

    // Hook mode invoked by mock N right after accepting Chunk 1's ACK,
    // immediately before G sends Chunk 2's ACK.
    const HOOK_NONE: u8 = 0;
    const HOOK_ROTATE_AND_EXPIRE: u8 = 1;
    const HOOK_ISOLATE_PROTECTION: u8 = 2;
    const HOOK_STEAL_LEASE: u8 = 3;

    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = crate::domains::identity::job_context(db.wid, 1, &call())
            .await
            .unwrap();
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let legacy1 = Uuid::new_v4();
        let legacy2 = Uuid::new_v4();
        for (idx, wid) in [legacy1, legacy2].into_iter().enumerate() {
            sqlx::query(
                "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
                 VALUES($1,$2,$2,'core')",
            )
            .bind(wid)
            .bind(format!("legacy-reval-{idx}"))
            .execute(&db.admin)
            .await
            .unwrap();
        }

        // Seed 20 long verified bots per legacy account so 15 `verified` ops exceed 64,000B
        // and deterministically split ACK into 2 chunks.
        let mk_padded_regs = |prefix: &str| -> Vec<Registration> {
            (0..20)
                .map(|i| Registration {
                    bot: format!("{prefix}-b-{}-{i:02}", "x".repeat(110)),
                    connector: format!("{prefix}-c-{}-{i:02}", "y".repeat(80)),
                    created_at: 1,
                    verified: true,
                })
                .collect()
        };

        let dir = TempDir::new();
        let protection = ProtectionLog::pending(&dir.0, db.cut, db.wid, true).unwrap();
        protection.activate(&store).await.unwrap();

        let g_to_n_key = Key::new(&[0x44; 32]).unwrap();
        let event_queue = Arc::new(tokio::sync::Mutex::new(VecDeque::<(u64, Vec<Uuid>)>::new()));
        let ops_by_wid = Arc::new(tokio::sync::Mutex::new(
            BTreeMap::<Uuid, VecDeque<Value>>::new(),
        ));
        let acked = Arc::new(tokio::sync::Mutex::new(Vec::<(Uuid, Vec<Value>)>::new()));
        let hook_mode = Arc::new(AtomicU8::new(HOOK_NONE));

        let srv_events = event_queue.clone();
        let srv_ops = ops_by_wid.clone();
        let srv_acked = acked.clone();
        let srv_hook = hook_mode.clone();
        let srv_key = g_to_n_key.clone();
        let srv_store = store.clone();
        let srv_ctx = ctx.clone();
        let srv_fence = fence.clone();
        let srv_prot = protection.clone();
        let db = Arc::new(db);
        let srv_db = db.clone();

        let app = Router::new().fallback(
            move |uri: axum::http::Uri, h: HeaderMap, data: Bytes| {
                let events_q = srv_events.clone();
                let ops_map = srv_ops.clone();
                let acked_v = srv_acked.clone();
                let hook = srv_hook.clone();
                let key = srv_key.clone();
                let st = srv_store.clone();
                let c = srv_ctx.clone();
                let f = srv_fence.clone();
                let prot = srv_prot.clone();
                let fixture = srv_db.clone();
                async move {
                    let path = uri.path();
                    let proof = Proof::decode(
                        h[ENVELOPE].to_str().unwrap(),
                        h[SIGNATURE].to_str().unwrap(),
                    )
                    .unwrap();
                    let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
                    let req: Value = serde_json::from_slice(&data).unwrap();
                    let sign = |body: String| {
                        let p = sign_legacy_reply(&key, &env, &body);
                        Json(json!({"proof": p, "body": body}))
                    };
                    match path {
                        EVENTS_PATH => {
                            let (seq, wids) = events_q
                                .lock()
                                .await
                                .pop_front()
                                .unwrap_or((0, vec![]));
                            let wids: Vec<String> =
                                wids.into_iter().map(|w| w.to_string()).collect();
                            sign(json!({"seq": seq, "wids": wids}).to_string())
                        }
                        PULL_PATH => {
                            let ops = ops_map
                                .lock()
                                .await
                                .get_mut(&env.wid)
                                .and_then(VecDeque::pop_front)
                                .unwrap_or_else(|| json!([]));
                            sign(json!({"ops": ops, "more": false}).to_string())
                        }
                        ACK_PATH => {
                            let results = req["results"].as_array().unwrap().clone();
                            acked_v.lock().await.push((env.wid, results));
                            // Fire one-shot concurrent mutation right between Chunk 1 and Chunk 2.
                            match hook.swap(HOOK_NONE, SeqCst) {
                                HOOK_ROTATE_AND_EXPIRE => {
                                    let mut tx = st.write(&c, &f).await.unwrap();
                                    let rot = BridgeOp {
                                        op_id: Uuid::new_v4(),
                                        action: BridgeAction::Claim,
                                        bot_id: "bot-chunk-rot".into(),
                                        connector_id: "conn-chunk-rot".into(),
                                        generation: 2,
                                        created_at: now(),
                                        after: None,
                                    };
                                    assert!(tx.wecom_bridge_write(env.wid, rot).await.unwrap().is_ok());
                                    tx.commit().await.unwrap();
                                    fixture
                                        .seed(
                                            &st,
                                            &c,
                                            &f,
                                            "UPDATE control.wecom_registry SET expires_at=1
                                             WHERE wid=app.current_wid() AND wecom_bot_id='bot-chunk-exp'
                                               AND generation=1 AND expires_at IS NOT NULL",
                                        )
                                        .await;
                                }
                                HOOK_ISOLATE_PROTECTION => {
                                    let mut tx = st.write(&c, &f).await.unwrap();
                                    tx.protect_changes(
                                        &prot,
                                        &format!("iso:{}", Uuid::new_v4()),
                                        vec![Protection::new(
                                            Action::Isolate,
                                            env.wid.to_string(),
                                            1,
                                        )],
                                    )
                                    .await
                                    .unwrap();
                                    tx.commit().await.unwrap();
                                }
                                HOOK_STEAL_LEASE => {
                                    sqlx::query(
                                        "UPDATE control.authority
                                         SET owner_boot=gen_random_uuid(), epoch=epoch+1
                                         WHERE wid=$1",
                                    )
                                    .bind(fixture.wid)
                                    .execute(&fixture.admin)
                                    .await
                                    .unwrap();
                                }
                                _ => {}
                            }
                            sign(json!({"ok": true}).to_string())
                        }
                        other => panic!("unexpected path {other}"),
                    }
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let node_addr = listener.local_addr().unwrap();
        let node_task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dummy_addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let network = Network::new(
            primary,
            1,
            [legacy1, legacy2].into(),
            Backend::new(Endpoint::Loopback(dummy_addr), Key::new(&[1; 32]).unwrap(), 4).unwrap(),
            Backend::new(Endpoint::Loopback(node_addr), g_to_n_key, 4).unwrap(),
            Key::new(&[3; 32]).unwrap(),
            &[],
        )
        .unwrap();
        let real_legacy = Arc::new(network.accounts());
        let gw = Arc::new(
            Gateway::new(
                store.clone(),
                ctx.clone(),
                network,
                ProviderClient::loopback(dummy_addr, None).unwrap(),
                Vault::new(&[9; 32], None).unwrap(),
                ("core", "https://example.org"),
                Bindings {
                    legacy: real_legacy,
                    protection: protection.clone(),
                    index_key: Key::new(&[4; 32]).unwrap(),
                    devices: Arc::new(FakeDeps),
                    events: Arc::new(FakeDeps),
                },
            )
            .unwrap()
            .with_wecom_readiness(WecomReadiness::pending()),
        );
        let (public, _) = gw.clone().install(CancellationToken::new());
        let public = public
            .with_wecom_cutover(Cutover {
                expected: BTreeSet::from([primary, legacy1, legacy2]),
                inventory: Inventory {
                    cut_id: db.cut,
                    cut_epoch: 1,
                    accounts: BTreeMap::from([
                        (primary, vec![]),
                        (legacy1, mk_padded_regs("l1")),
                        (legacy2, mk_padded_regs("l2")),
                    ]),
                },
            })
            .unwrap();
        run_wecom_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();
        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();

        let at = now();
        // 1) Intra-batch: `claim -> verify` preserves historical claim(verified=false)
        //    and verify(verified=true); then `[dial, held, release]` on same connector/gen
        //    MUST downgrade `dial` & `held` to `stale` while keeping `release` `ok: true`.
        event_queue.lock().await.push_back((1, vec![legacy1]));
        ops_by_wid.lock().await.insert(
            legacy1,
            VecDeque::from([
                json!([
                    {
                        "opId": Uuid::new_v4(),
                        "action": "claim",
                        "botId": "bot-dhr",
                        "connectorId": "conn-dhr",
                        "generation": 1,
                        "createdAt": at - 1_000
                    },
                    {
                        "opId": Uuid::new_v4(),
                        "action": "verify",
                        "botId": "bot-dhr",
                        "connectorId": "conn-dhr",
                        "generation": 1,
                        "createdAt": at - 1_000
                    }
                ]),
                json!([
                    {
                        "opId": Uuid::new_v4(),
                        "action": "dial",
                        "botId": "bot-dhr",
                        "connectorId": "conn-dhr",
                        "generation": 1,
                        "createdAt": at - 1_000
                    },
                    {
                        "opId": Uuid::new_v4(),
                        "action": "held",
                        "botId": "bot-dhr",
                        "connectorId": "conn-dhr",
                        "generation": 1,
                        "createdAt": at - 1_000
                    },
                    {
                        "opId": Uuid::new_v4(),
                        "action": "release",
                        "botId": "bot-dhr",
                        "connectorId": "conn-dhr",
                        "generation": 1,
                        "createdAt": at - 1_000
                    }
                ]),
            ]),
        );
        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
            .await
            .unwrap();
        {
            let chunks = std::mem::take(&mut *acked.lock().await);
            assert_eq!(chunks.len(), 1);
            assert_eq!(chunks[0].1[0]["ok"], true);
            assert_eq!(chunks[0].1[0]["verified"], false);
            assert_eq!(chunks[0].1[1]["ok"], true);
            assert_eq!(chunks[0].1[1]["verified"], true);
        }
        event_queue.lock().await.push_back((2, vec![legacy1]));
        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
            .await
            .unwrap();
        {
            let chunks = std::mem::take(&mut *acked.lock().await);
            assert_eq!(chunks.len(), 1);
            assert_eq!(chunks[0].1[0]["ok"], false);
            assert_eq!(chunks[0].1[0]["error"], "stale");
            assert_eq!(chunks[0].1[1]["ok"], false);
            assert_eq!(chunks[0].1[1]["error"], "stale");
            assert_eq!(chunks[0].1[2]["ok"], true);
        }

        // Helper to build a 2-chunk batch: 15 padded `verified` ops followed by trailing ops.
        let build_two_chunk_ops = |tail: Vec<Value>| -> Value {
            let mut ops: Vec<Value> = (0..15)
                .map(|_| {
                    json!({
                        "opId": Uuid::new_v4(),
                        "action": "verified",
                        "botId": "",
                        "connectorId": "",
                        "generation": 0,
                        "createdAt": 0,
                        "after": ""
                    })
                })
                .collect();
            ops.extend(tail);
            Value::Array(ops)
        };

        // 2) Inter-chunk rotation + expiry: seed verified `bot-chunk-rot` (gen=1),
        //    then pull 2-chunk batch whose Chunk 2 has `dial(bot-chunk-rot, gen=1)` and
        //    provisional `claim(bot-chunk-exp, gen=1)`. Hook rotates `conn-chunk-rot` to
        //    gen=2 and expires `bot-chunk-exp` right after Chunk 1 ACK -> Chunk 2 MUST
        //    downgrade `dial` to `stale` and `claim` to `expired`.
        {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let c1 = BridgeOp {
                op_id: Uuid::new_v4(),
                action: BridgeAction::Claim,
                bot_id: "bot-chunk-rot".into(),
                connector_id: "conn-chunk-rot".into(),
                generation: 1,
                created_at: at - 1_000,
                after: None,
            };
            let v1 = BridgeOp {
                op_id: Uuid::new_v4(),
                action: BridgeAction::Verify,
                bot_id: "bot-chunk-rot".into(),
                connector_id: "conn-chunk-rot".into(),
                generation: 1,
                created_at: at - 1_000,
                after: None,
            };
            assert!(tx.wecom_bridge_write(legacy1, c1).await.unwrap().is_ok());
            assert!(tx.wecom_bridge_write(legacy1, v1).await.unwrap().is_ok());
            tx.commit().await.unwrap();
        }
        hook_mode.store(HOOK_ROTATE_AND_EXPIRE, SeqCst);
        event_queue.lock().await.push_back((3, vec![legacy1]));
        ops_by_wid.lock().await.insert(
            legacy1,
            VecDeque::from([build_two_chunk_ops(vec![
                json!({
                    "opId": Uuid::new_v4(),
                    "action": "dial",
                    "botId": "bot-chunk-rot",
                    "connectorId": "conn-chunk-rot",
                    "generation": 1,
                    "createdAt": at - 1_000
                }),
                json!({
                    "opId": Uuid::new_v4(),
                    "action": "claim",
                    "botId": "bot-chunk-exp",
                    "connectorId": "conn-chunk-exp",
                    "generation": 1,
                    "createdAt": at - WINDOW + 60_000
                }),
            ])]),
        );
        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
            .await
            .unwrap();
        {
            let chunks = std::mem::take(&mut *acked.lock().await);
            assert!(chunks.len() >= 2, "expected multi-chunk ACK");
            let last = &chunks.last().unwrap().1;
            let dial_res = last.iter().find(|r| r["action"] == "dial").unwrap();
            let claim_res = last.iter().find(|r| r["action"] == "claim").unwrap();
            assert_eq!(dial_res["ok"], false);
            assert_eq!(dial_res["error"], "stale");
            assert_eq!(claim_res["ok"], false);
            assert_eq!(claim_res["error"], "expired");
        }

        // 3) Inter-chunk ProtectionLog isolation on legacy1 -> Chunk 2 MUST NOT be sent.
        hook_mode.store(HOOK_ISOLATE_PROTECTION, SeqCst);
        event_queue.lock().await.push_back((4, vec![legacy1]));
        ops_by_wid.lock().await.insert(
            legacy1,
            VecDeque::from([build_two_chunk_ops(vec![json!({
                "opId": Uuid::new_v4(),
                "action": "dial",
                "botId": "bot-chunk-rot",
                "connectorId": "conn-chunk-rot",
                "generation": 2,
                "createdAt": at
            })])]),
        );
        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
            .await
            .unwrap();
        {
            let chunks = std::mem::take(&mut *acked.lock().await);
            assert_eq!(
                chunks.len(),
                1,
                "Chunk 2 must be aborted when ProtectionLog isolates legacy1 between chunks"
            );
            assert!(chunks[0].1.iter().all(|r| r["action"] == "verified"));
        }

        // 4) Inter-chunk edge write lease loss on legacy2 -> Chunk 2 MUST NOT be sent
        //    and run_bridge_job MUST surface Err(CoreError::StaleFence).
        hook_mode.store(HOOK_STEAL_LEASE, SeqCst);
        event_queue.lock().await.push_back((5, vec![legacy2]));
        ops_by_wid.lock().await.insert(
            legacy2,
            VecDeque::from([build_two_chunk_ops(vec![json!({
                "opId": Uuid::new_v4(),
                "action": "available",
                "botId": "bot-l2-new",
                "connectorId": "conn-l2-new",
                "generation": 1,
                "createdAt": at
            })])]),
        );
        let res = run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick).await;
        assert_eq!(res, Err(CoreError::StaleFence));
        {
            let chunks = std::mem::take(&mut *acked.lock().await);
            assert_eq!(
                chunks.len(),
                1,
                "Chunk 2 must never be sent after edge write lease takeover"
            );
        }

        node_task.abort();
    })
    .await;
}

#[tokio::test]
async fn legacy_wecom_bridge_scheduler_handles_busy_backoff_backlog_refresh_events_failure_and_rollback()
 {
    use crate::domains::identity::{
        Backend, Bindings, Endpoint, Gateway, Network, ProtectionLog, ProviderClient,
    };
    use axum::{
        Json, Router,
        body::Bytes,
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
    };
    use core_domain::domains::{
        identity::{Key, Proof, Vault},
        wecom::{ACK_PATH, EVENTS_PATH, PULL_PATH, Registration, now, sign_legacy_reply},
    };
    use core_wire::{
        domains::identity::{ENVELOPE, SIGNATURE},
        internal::RouteEnvelope,
    };
    use std::collections::{BTreeMap, BTreeSet, VecDeque};
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = crate::domains::identity::job_context(db.wid, 1, &call())
            .await
            .unwrap();
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let legacy_busy = Uuid::new_v4();
        let legacy_backlog = Uuid::new_v4();
        let legacy_late = Uuid::new_v4();
        for (idx, wid) in [legacy_busy, legacy_backlog, legacy_late]
            .into_iter()
            .enumerate()
        {
            sqlx::query(
                "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
                 VALUES($1,$2,$2,'core')",
            )
            .bind(wid)
            .bind(format!("legacy-sched-{idx}"))
            .execute(&db.admin)
            .await
            .unwrap();
        }

        let g_to_n_key = Key::new(&[0x55; 32]).unwrap();
        let event_queue = Arc::new(tokio::sync::Mutex::new(VecDeque::<(u64, Vec<Uuid>)>::new()));
        let event_reqs = Arc::new(tokio::sync::Mutex::new(Vec::<(u64, u64)>::new()));
        let fail_events = Arc::new(AtomicBool::new(false));
        let pull_replies = Arc::new(tokio::sync::Mutex::new(
            BTreeMap::<Uuid, VecDeque<(Value, bool)>>::new(),
        ));
        let pulled_order = Arc::new(tokio::sync::Mutex::new(Vec::<Uuid>::new()));
        let acked = Arc::new(tokio::sync::Mutex::new(Vec::<(Uuid, Vec<Value>)>::new()));

        let srv_events = event_queue.clone();
        let srv_reqs = event_reqs.clone();
        let srv_fail = fail_events.clone();
        let srv_pulls = pull_replies.clone();
        let srv_order = pulled_order.clone();
        let srv_acked = acked.clone();
        let srv_key = g_to_n_key.clone();

        let app = Router::new().fallback(
            move |uri: axum::http::Uri, h: HeaderMap, data: Bytes| {
                let events_q = srv_events.clone();
                let reqs_v = srv_reqs.clone();
                let fail_ev = srv_fail.clone();
                let pulls_m = srv_pulls.clone();
                let order_v = srv_order.clone();
                let acked_v = srv_acked.clone();
                let key = srv_key.clone();
                async move {
                    let path = uri.path();
                    let proof = Proof::decode(
                        h[ENVELOPE].to_str().unwrap(),
                        h[SIGNATURE].to_str().unwrap(),
                    )
                    .unwrap();
                    let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
                    let req: Value = serde_json::from_slice(&data).unwrap();
                    let sign = |body: String| {
                        let p = sign_legacy_reply(&key, &env, &body);
                        (StatusCode::OK, Json(json!({"proof": p, "body": body}))).into_response()
                    };
                    match path {
                        EVENTS_PATH => {
                            let after_seq = req["afterSeq"].as_u64().unwrap();
                            let wait_ms = req["waitMs"].as_u64().unwrap();
                            reqs_v.lock().await.push((after_seq, wait_ms));
                            if fail_ev.load(SeqCst) {
                                return (StatusCode::SERVICE_UNAVAILABLE, "unavailable")
                                    .into_response();
                            }
                            let (seq, wids) = events_q
                                .lock()
                                .await
                                .pop_front()
                                .unwrap_or((after_seq, vec![]));
                            let wids: Vec<String> =
                                wids.into_iter().map(|w| w.to_string()).collect();
                            sign(json!({"seq": seq, "wids": wids}).to_string())
                        }
                        PULL_PATH => {
                            order_v.lock().await.push(env.wid);
                            let (ops, more) = pulls_m
                                .lock()
                                .await
                                .get_mut(&env.wid)
                                .and_then(VecDeque::pop_front)
                                .unwrap_or_else(|| (json!([]), false));
                            sign(json!({"ops": ops, "more": more}).to_string())
                        }
                        ACK_PATH => {
                            let results = req["results"].as_array().unwrap().clone();
                            acked_v.lock().await.push((env.wid, results));
                            sign(json!({"ok": true}).to_string())
                        }
                        other => panic!("unexpected path {other}"),
                    }
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let node_addr = listener.local_addr().unwrap();
        let node_task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let at = now();
        let dir = TempDir::new();
        let protection = ProtectionLog::pending(&dir.0, db.cut, db.wid, true).unwrap();
        protection.activate(&store).await.unwrap();
        let dummy_addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let network = Network::new(
            primary,
            1,
            [legacy_busy, legacy_backlog, legacy_late].into(),
            Backend::new(Endpoint::Loopback(dummy_addr), Key::new(&[1; 32]).unwrap(), 4).unwrap(),
            Backend::new(Endpoint::Loopback(node_addr), g_to_n_key, 4).unwrap(),
            Key::new(&[3; 32]).unwrap(),
            &[],
        )
        .unwrap();
        let real_legacy = Arc::new(network.accounts());
        let gw = Arc::new(
            Gateway::new(
                store.clone(),
                ctx.clone(),
                network,
                ProviderClient::loopback(dummy_addr, None).unwrap(),
                Vault::new(&[9; 32], None).unwrap(),
                ("core", "https://example.org"),
                Bindings {
                    legacy: real_legacy,
                    protection,
                    index_key: Key::new(&[4; 32]).unwrap(),
                    devices: Arc::new(FakeDeps),
                    events: Arc::new(FakeDeps),
                },
            )
            .unwrap()
            .with_wecom_readiness(WecomReadiness::pending()),
        );
        let (public, _) = gw.clone().install(CancellationToken::new());
        let public = public
            .with_wecom_cutover(Cutover {
                expected: BTreeSet::from([primary, legacy_busy, legacy_backlog, legacy_late]),
                inventory: Inventory {
                    cut_id: db.cut,
                    cut_epoch: 1,
                    accounts: BTreeMap::from([
                        (primary, vec![]),
                        (
                            legacy_busy,
                            vec![Registration {
                                bot: "bot-busy-prov".into(),
                                connector: "conn-busy-prov".into(),
                                created_at: at - 1_000,
                                verified: false,
                            }],
                        ),
                        (legacy_backlog, vec![]),
                        (legacy_late, vec![]),
                    ]),
                },
            })
            .unwrap();
        run_wecom_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();
        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();

        // 1) Provisional `held` -> `AckError::Busy` with `more=true` MUST back off
        //    `legacy_busy` per-wid (NOT hot-spin) and let the next tick proceed to events.
        event_queue.lock().await.push_back((10, vec![legacy_busy]));
        pull_replies.lock().await.insert(
            legacy_busy,
            VecDeque::from([(
                json!([{
                    "opId": Uuid::new_v4(),
                    "action": "held",
                    "botId": "bot-busy-prov",
                    "connectorId": "conn-busy-prov",
                    "generation": 1,
                    "createdAt": at - 1_000
                }]),
                true,
            )]),
        );
        let wake_after_busy = run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
            .await
            .unwrap()
            .unwrap();
        assert!(
            wake_after_busy > tokio::time::Instant::now(),
            "busy outcome must not return immediate hot-loop wake"
        );
        {
            let chunks = std::mem::take(&mut *acked.lock().await);
            assert_eq!(chunks.len(), 1);
            assert_eq!(chunks[0].1[0]["error"], "busy");
        }
        pulled_order.lock().await.clear();

        // 2) Sustained `more=true` backlog on `legacy_backlog` MUST periodically poll
        //    `events(seq, 0)` non-blockingly so late-arriving `legacy_late` is enqueued
        //    and synced BEFORE `legacy_backlog` finishes its 10-wave backlog.
        let mk_avail = |i: usize| {
            json!([{
                "opId": Uuid::new_v4(),
                "action": "available",
                "botId": format!("bot-bl-{i}"),
                "connectorId": format!("conn-bl-{i}"),
                "generation": 1,
                "createdAt": at
            }])
        };
        let mut bl_pages = VecDeque::new();
        for i in 0..10 {
            bl_pages.push_back((mk_avail(i), i < 9));
        }
        pull_replies.lock().await.insert(legacy_backlog, bl_pages);
        pull_replies.lock().await.insert(
            legacy_late,
            VecDeque::from([(
                json!([{
                    "opId": Uuid::new_v4(),
                    "action": "available",
                    "botId": "bot-late-ok",
                    "connectorId": "conn-late-ok",
                    "generation": 1,
                    "createdAt": at
                }]),
                false,
            )]),
        );
        event_queue
            .lock()
            .await
            .push_back((11, vec![legacy_backlog]));
        event_queue.lock().await.push_back((12, vec![legacy_late]));

        // Run 5 ticks (less than the 10 waves of legacy_backlog): periodic non-blocking
        // refresh MUST discover and pull `legacy_late` by tick 5!
        for _ in 0..5 {
            run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
                .await
                .unwrap();
        }
        assert!(
            pulled_order.lock().await.contains(&legacy_late),
            "late workspace must be discovered and synced during sustained backlog"
        );
        assert!(
            event_reqs
                .lock()
                .await
                .iter()
                .any(|&(seq, wait)| seq == 11 && wait == 0),
            "backlog refresh must issue non-blocking events(seq=11, waitMs=0)"
        );

        // 3) Transient `/events` 503 failure MUST NOT block already-queued due targeted
        //    retries on `legacy_backlog`: tick 9 hits `/events` (gets 503) and STILL
        //    pulls/acks page 8 in the same tick, and tick 10 finishes page 9 while
        //    `/events` remains in independent backoff!
        fail_events.store(true, SeqCst);
        let ev_reqs_before_fail = event_reqs.lock().await.len();
        let backlog_pulls_before = pulled_order
            .lock()
            .await
            .iter()
            .filter(|&&w| w == legacy_backlog)
            .count();
        for _ in 0..5 {
            run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
                .await
                .unwrap();
        }
        assert!(
            event_reqs.lock().await.len() > ev_reqs_before_fail,
            "periodic refresh must have actually exercised failing /events during backlog"
        );
        let backlog_pulls_after = pulled_order
            .lock()
            .await
            .iter()
            .filter(|&&w| w == legacy_backlog)
            .count();
        assert_eq!(
            backlog_pulls_after,
            backlog_pulls_before + 5,
            "already-due targeted work must keep draining even when /events returns 503"
        );
        fail_events.store(false, SeqCst);

        // 4) Sequence rollback (50 -> 3): G resets seq to 0 and immediately polls
        //    `events(afterSeq=0, waitMs=0)` so post-restart events 1..=3 are caught.
        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();
        event_reqs.lock().await.clear();
        event_queue.lock().await.push_back((50, vec![]));
        event_queue.lock().await.push_back((3, vec![]));
        event_queue.lock().await.push_back((3, vec![legacy_late]));
        pull_replies.lock().await.insert(
            legacy_late,
            VecDeque::from([(
                json!([{
                    "opId": Uuid::new_v4(),
                    "action": "available",
                    "botId": "bot-after-rb",
                    "connectorId": "conn-after-rb",
                    "generation": 1,
                    "createdAt": at
                }]),
                false,
            )]),
        );
        pulled_order.lock().await.clear();
        for _ in 0..3 {
            run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
                .await
                .unwrap();
        }
        let reqs = event_reqs.lock().await.clone();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[0], (0, 0));
        assert_eq!(reqs[1].0, 50);
        // After seeing seq=3 < 50, G MUST reset afterSeq to 0 (NOT 3!) with waitMs=0.
        assert_eq!(reqs[2], (0, 0));
        assert_eq!(*pulled_order.lock().await, vec![legacy_late]);

        node_task.abort();
    })
    .await;
}

#[tokio::test]
async fn public_proxy_wecom_readiness_gates_five_routes_and_aliases_without_blocking_non_wecom() {
    use crate::domains::identity::{
        Backend, Bindings, Endpoint, Gateway, Network, ProtectionLog, ProviderClient,
    };
    use core_domain::domains::identity::{Key, Vault};
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    isolated(|db| async move {
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let legacy = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
             VALUES($1,'legacy-proxy','legacy-proxy','core')",
        )
        .bind(legacy)
        .execute(&db.admin)
        .await
        .unwrap();

        // Loopback issuer supporting primary session verification.
        let issuer_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer_addr = issuer_listener.local_addr().unwrap();
        let issuer_url = format!("http://{issuer_addr}");
        let issuer_app = axum::Router::new().route(
            "/v1/nexbot/session",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "user": {
                        "userId": "primary-sub",
                        "displayName": "Owner",
                        "isInternal": false
                    }
                }))
            }),
        );
        let issuer_task =
            tokio::spawn(async move { axum::serve(issuer_listener, issuer_app).await.unwrap() });

        // Counting loopback W and N backends.
        let w_hits = Arc::new(AtomicUsize::new(0));
        let n_hits = Arc::new(AtomicUsize::new(0));
        let make_backend = |hits: Arc<AtomicUsize>| {
            axum::Router::new().fallback(move || {
                let hits = hits.clone();
                async move {
                    hits.fetch_add(1, SeqCst);
                    (axum::http::StatusCode::OK, axum::Json(json!({"ok": true})))
                }
            })
        };
        let w_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let w_addr = w_listener.local_addr().unwrap();
        let w_task = tokio::spawn(axum::serve(w_listener, make_backend(w_hits.clone())).into_future());
        let n_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let n_addr = n_listener.local_addr().unwrap();
        let n_task = tokio::spawn(axum::serve(n_listener, make_backend(n_hits.clone())).into_future());

        // Single PgStore per test (no dual PgStore).
        let store = db.edge_store().await;
        let ctx = crate::domains::identity::job_context(db.wid, 1, &call())
            .await
            .unwrap();
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let dir = TempDir::new();
        let protection = ProtectionLog::pending(&dir.0, db.cut, db.wid, true).unwrap();
        protection.activate(&store).await.unwrap();
        let key = |b: u8| Key::new(&[b; 32]).unwrap();
        let templates = [
            ("GET", "/api/wecom"),
            ("POST", "/api/wecom/save"),
            ("POST", "/api/wecom/bind/start"),
            ("POST", "/api/wecom/toggle"),
            ("POST", "/api/wecom/delete"),
            ("GET", "/api/bots"),
        ];
        let network = Network::new(
            primary,
            1,
            [legacy].into_iter().collect(),
            Backend::new(Endpoint::Loopback(w_addr), key(1), 8).unwrap(),
            Backend::new(Endpoint::Loopback(n_addr), key(2), 8).unwrap(),
            key(3),
            &templates,
        )
        .unwrap();
        let vault = Vault::new(&[9; 32], None).unwrap();
        let gw = Arc::new(
            Gateway::new(
                store.clone(),
                ctx.clone(),
                network,
                ProviderClient::loopback(issuer_addr, Some(b"0123456789abcdef0123456789abcdef"))
                    .unwrap(),
                Vault::new(&[9; 32], None).unwrap(),
                ("core", "https://example.org"),
                Bindings {
                    legacy: Arc::new(ToggleLegacy::new(true)),
                    protection,
                    index_key: key(4),
                    devices: Arc::new(FakeDeps),
                    events: Arc::new(FakeDeps),
                },
            )
            .unwrap()
            .with_wecom_readiness(WecomReadiness::pending()),
        );

        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO control.users(wid,id,display_name,status,created_at)
                   VALUES(app.current_wid(),'local-owner','Owner','active',1);
                 INSERT INTO control.workspaces(wid,id,core_id,singleton,owner_user_id,name,status,created_at,version)
                   VALUES(app.current_wid(),'personal','core',1,'local-owner','Personal','active',1,1);
                 INSERT INTO control.memberships(wid,workspace_id,user_id,status,created_at,version)
                   VALUES(app.current_wid(),'personal','local-owner','active',1,1);
                 INSERT INTO control.external_identities(wid,id,user_id,protocol,issuer,subject,status,created_at)
                   VALUES(app.current_wid(),'ext-1','local-owner','native-v1','{issuer_url}','primary-sub','active',1);
                 INSERT INTO control.identity_provider(wid,id,type,base_url,display_name,external_identity_id,connected,version)
                   VALUES(app.current_wid(),1,'nex-user','{issuer_url}','Test','ext-1',true,1);
                 INSERT INTO control.identity(wid,issuer,subject,target_wid,verified_at,version)
                   VALUES(app.current_wid(),'{issuer_url}','legacy-sub','{legacy}',clock_timestamp(),1);"
            ),
        )
        .await;

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.issue_session(core_store::domains::identity::Issue {
            primary,
            upstream: &core_wire::domains::identity::Upstream {
                cookie: format!("nexbot_{}", "a".repeat(64)),
                subject: "primary-sub".into(),
                csrf: "csrf-primary".into(),
                expires_at: core_domain::domains::identity::now() + 60_000,
                display_name: "Owner".into(),
                email: None,
                is_internal: false,
            },
            issuer: &issuer_url,
            config_version: 1,
            name: "Primary",
            instance: None,
            device: core_domain::domains::identity::DeviceSnapshot {
                online: BTreeSet::new(),
                name: None,
            },
            vault: &vault,
            expires: core_domain::domains::identity::now() + 60_000,
            id: "primary-sid",
            digest: &core_domain::legacy_digest::hash("primary-token"),
        })
        .await
        .unwrap();
        tx.record_legacy(
            &core_store::domains::identity::Locator {
                wid: legacy,
                session: core_domain::access::Session {
                    id: "legacy-sid".into(),
                    version: 1,
                },
                issuer: issuer_url,
                subject: "legacy-sub".into(),
            },
            &core_domain::domains::identity::sha(b"legacy-token"),
            core_domain::domains::identity::now() + 60_000,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let (public, _) = gw.clone().install(CancellationToken::new());
        let assets = crate::domains::public_assets::Assets::new(
            None,
            "https://example.org",
            true,
            true,
            crate::domains::public_assets::Downloads::new(None).unwrap(),
        )
        .unwrap();
        let manifest = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: BTreeMap::from([(primary, vec![]), (legacy, vec![])]),
        };
        let public = public
            .with_service(assets)
            .with_wecom_cutover(Cutover {
                expected: BTreeSet::from([primary, legacy]),
                inventory: manifest,
            })
            .unwrap();
        let router = crate::router(public.clone());

        let send = |method: &str, path: &str, cookie: Option<&str>, auth: Option<&str>| {
            let mut builder = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("host", "example.org")
                .header("origin", "https://example.org")
                .header("content-type", "application/json");
            if let Some(c) = cookie {
                builder = builder.header("cookie", format!("nex={c}"));
            }
            if let Some(a) = auth {
                builder = builder.header("authorization", format!("Bearer {a}"));
            }
            let body = if method == "POST" {
                Body::from("{}")
            } else {
                Body::empty()
            };
            let req = builder.body(body).unwrap();
            let router = router.clone();
            async move { router.oneshot(req).await.unwrap().status().as_u16() }
        };

        // 1) While Pending (and Failed): all 5 WeCom routes + aliases return 503 with ZERO forwarding
        //    for both W (primary) and N (legacy).
        for failed_phase in [false, true] {
            if failed_phase {
                gw.wecom_readiness().mark_failed();
            }
            let w_before_gate = w_hits.load(SeqCst);
            let n_before_gate = n_hits.load(SeqCst);
            for token in ["primary-token", "legacy-token"] {
                for (method, path) in [
                    ("GET", "/api/wecom"),
                    ("GET", "/api/wecom/"),
                    ("GET", "/api/WeCom"),
                    ("GET", "/api/%77ecom"),
                    ("POST", "/api/wecom/save"),
                    ("POST", "/api/wecom/save/"),
                    ("POST", "/api/wecom%2fsave"),
                    ("POST", "/api/wecom/%73ave"),
                    ("POST", "/api/wecom/bind/start"),
                    ("POST", "/api/wecom/bind%2fstart"),
                    ("POST", "/api/wecom/toggle"),
                    ("POST", "/api/wecom/delete"),
                ] {
                    assert_eq!(
                        send(method, path, Some(token), None).await,
                        503,
                        "expected 503 for {method} {path} (failed={failed_phase}, token={token})"
                    );
                }
            }
            assert_eq!(
                w_hits.load(SeqCst),
                w_before_gate,
                "must not forward WeCom to W before ready"
            );
            assert_eq!(
                n_hits.load(SeqCst),
                n_before_gate,
                "must not forward WeCom to N before ready"
            );

            // Unauthenticated, malformed, and Stock token requests keep their stricter rejections (NOT 503!).
            assert_eq!(send("GET", "/api/wecom", None, None).await, 401);
            assert_eq!(
                send("GET", "/api/wecom/../bots", Some("primary-token"), None).await,
                400
            );
            assert_eq!(
                send("GET", "/api/wecom//save", Some("primary-token"), None).await,
                400
            );
            assert_eq!(
                send("GET", "/api/wecom/%2e%2e/save", Some("primary-token"), None).await,
                400
            );
            assert_eq!(
                send("GET", "/api/wecom/%5csave", Some("primary-token"), None).await,
                400
            );
            let stock_status = send("GET", "/api/wecom", None, Some("stock_invalid_token")).await;
            assert!(
                matches!(stock_status, 401 | 403),
                "stock token must keep stricter auth rejection, got {stock_status}"
            );

            // Non-WeCom routes remain completely unblocked (200).
            assert_eq!(send("GET", "/api/client/identity", None, None).await, 200);
            assert_eq!(
                send("GET", "/api/bots", Some("primary-token"), None).await,
                200
            );
            assert_eq!(
                send("GET", "/api/bots", Some("legacy-token"), None).await,
                200
            );
        }

        // Reset to Pending, run Recover -> Ready -> all 5 WeCom routes forward normally (200).
        gw.wecom_readiness().state.store(READINESS_PENDING, SeqCst);
        run_wecom_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();
        let w_before = w_hits.load(SeqCst);
        let n_before = n_hits.load(SeqCst);
        for (method, path) in [
            ("GET", "/api/wecom"),
            ("POST", "/api/wecom/save"),
            ("POST", "/api/wecom/bind/start"),
            ("POST", "/api/wecom/toggle"),
            ("POST", "/api/wecom/delete"),
        ] {
            assert_eq!(send(method, path, Some("primary-token"), None).await, 200);
            assert_eq!(send(method, path, Some("legacy-token"), None).await, 200);
        }
        assert_eq!(w_hits.load(SeqCst), w_before + 5);
        assert_eq!(n_hits.load(SeqCst), n_before + 5);

        w_task.abort();
        n_task.abort();
        issuer_task.abort();
    })
    .await;
}

#[tokio::test]
async fn realtime_release_respects_readiness_shutdown_and_fence_without_skipping_d02_hold_after_delete()
{
    use crate::domains::identity::{
        Backend, Bindings, Endpoint, Gateway, Network, ProtectionLog, ProviderClient,
    };
    use core_domain::domains::identity::{Key, Vault};
    use core_domain::domains::wecom::Registration;
    use std::collections::{BTreeMap, BTreeSet};

    isolated(|db| async move {
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let legacy_del = Uuid::new_v4();
        let legacy_rec = Uuid::new_v4();
        let legacy_stop = Uuid::new_v4();
        for (wid, k) in [
            (legacy_del, "leg-del"),
            (legacy_rec, "leg-rec"),
            (legacy_stop, "leg-stop"),
        ] {
            sqlx::query(
                "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
                 VALUES($1,$2,$2,'core')",
            )
            .bind(wid)
            .bind(k)
            .execute(&db.admin)
            .await
            .unwrap();
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer_addr = listener.local_addr().unwrap();
        let issuer_url = format!("http://{issuer_addr}");
        let issuer_app = axum::Router::new()
            .route(
                "/v1/nexbot/session",
                axum::routing::get(|| async {
                    axum::Json(json!({
                        "user": {
                            "userId": "legacy-sub-2",
                            "displayName": "Legacy2",
                            "isInternal": false
                        }
                    }))
                }),
            )
            .route(
                "/v1/nexbot/account/delete",
                post(|| async { (axum::http::StatusCode::ACCEPTED, axum::Json(json!({}))) }),
            );
        let issuer_task =
            tokio::spawn(async move { axum::serve(listener, issuer_app).await.unwrap() });

        let toggle = Arc::new(ToggleLegacy::new(true));
        let store = db.edge_store().await;
        let ctx = crate::domains::identity::job_context(db.wid, 1, &call())
            .await
            .unwrap();
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let dir = TempDir::new();
        let protection = ProtectionLog::pending(&dir.0, db.cut, db.wid, true).unwrap();
        protection.activate(&store).await.unwrap();
        let dummy_addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let key = |b: u8| Key::new(&[b; 32]).unwrap();
        let network = Network::new(
            primary,
            1,
            [legacy_del, legacy_rec, legacy_stop].into_iter().collect(),
            Backend::new(Endpoint::Loopback(dummy_addr), key(1), 4).unwrap(),
            Backend::new(Endpoint::Loopback(dummy_addr), key(2), 4).unwrap(),
            key(3),
            &[],
        )
        .unwrap();
        let gw = Arc::new(
            Gateway::new(
                store.clone(),
                ctx.clone(),
                network,
                ProviderClient::loopback(issuer_addr, Some(b"0123456789abcdef0123456789abcdef"))
                    .unwrap(),
                Vault::new(&[9; 32], None).unwrap(),
                ("core", "https://example.org"),
                Bindings {
                    legacy: toggle.clone(),
                    protection,
                    index_key: key(4),
                    devices: Arc::new(FakeDeps),
                    events: Arc::new(FakeDeps),
                },
            )
            .unwrap()
            .with_wecom_readiness(WecomReadiness::pending()),
        );

        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO control.users(wid,id,display_name,status,created_at)
                   VALUES(app.current_wid(),'local-owner','Owner','active',1);
                 INSERT INTO control.external_identities(wid,id,user_id,protocol,issuer,subject,status,created_at)
                   VALUES(app.current_wid(),'ext-1','local-owner','native-v1','{issuer_url}','primary-sub','active',1);
                 INSERT INTO control.identity_provider(wid,id,type,base_url,display_name,external_identity_id,connected,version)
                   VALUES(app.current_wid(),1,'nex-user','{issuer_url}','Test','ext-1',true,1);
                 INSERT INTO control.identity(wid,issuer,subject,target_wid,verified_at,version)
                   VALUES(app.current_wid(),'{issuer_url}','legacy-sub-2','{legacy_del}',clock_timestamp(),1),
                         (app.current_wid(),'{issuer_url}','legacy-rec-sub','{legacy_rec}',clock_timestamp(),1),
                         (app.current_wid(),'{issuer_url}','legacy-stop-sub','{legacy_stop}',clock_timestamp(),1);"
            ),
        )
        .await;

        let manifest = Inventory {
            cut_id: db.cut,
            cut_epoch: 1,
            accounts: BTreeMap::from([
                (primary, vec![]),
                (
                    legacy_del,
                    vec![Registration {
                        bot: "bot-d02-del".into(),
                        connector: "conn-d02-del".into(),
                        created_at: 1,
                        verified: true,
                    }],
                ),
                (
                    legacy_rec,
                    vec![Registration {
                        bot: "bot-d20-rec".into(),
                        connector: "conn-d20-rec".into(),
                        created_at: 2,
                        verified: true,
                    }],
                ),
                (
                    legacy_stop,
                    vec![Registration {
                        bot: "bot-d20-stop".into(),
                        connector: "conn-d20-stop".into(),
                        created_at: 3,
                        verified: true,
                    }],
                ),
            ]),
        };
        // Pre-seed registry rows directly as if cutover is already in PG while readiness is Pending.
        let expected = BTreeSet::from([primary, legacy_del, legacy_rec, legacy_stop]);
        store
            .write(&ctx, &fence)
            .await
            .unwrap()
            .install_wecom_inventory(&expected, &manifest)
            .await
            .unwrap();

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.record_legacy(
            &core_store::domains::identity::Locator {
                wid: legacy_del,
                session: core_domain::access::Session {
                    id: "del-sid".into(),
                    version: 1,
                },
                issuer: issuer_url.clone(),
                subject: "legacy-sub-2".into(),
            },
            &core_domain::domains::identity::sha(b"del-pending-token"),
            core_domain::domains::identity::now() + 60_000,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let shutdown = CancellationToken::new();
        let (public, _) = gw.clone().install(shutdown.clone());
        let assets = crate::domains::public_assets::Assets::new(
            None,
            "https://example.org",
            true,
            true,
            crate::domains::public_assets::Downloads::new(None).unwrap(),
        )
        .unwrap();
        let public = public
            .with_service(assets)
            .with_wecom_cutover(Cutover {
                expected,
                inventory: manifest.clone(),
            })
            .unwrap();
        let router = crate::router(public.clone());

        // 1) D02 vs D20 while WecomReadiness is Pending:
        //    POST /api/account/delete MUST STILL execute D02 hold_after_delete (quarantine hold=true)
        //    and commit 202, while SKIPPING D20 real-time WeCom release (leaving row for Recover/Tick).
        let req = Request::post("/api/account/delete")
            .header("content-type", "application/json")
            .header("host", "example.org")
            .header("origin", "https://example.org")
            .header("cookie", "nex=del-pending-token")
            .body(Body::from(json!({"confirm":"DELETE"}).to_string()))
            .unwrap();
        let resp = router.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), 202);
        assert!(
            toggle
                .quarantines
                .lock()
                .await
                .iter()
                .any(|(w, _, hold)| *w == legacy_del && *hold),
            "D02 hold_after_delete MUST run even while WeCom readiness is Pending"
        );
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_has_registry_rows(legacy_del)
                .await
                .unwrap(),
            "D20 real-time release MUST be skipped while Pending"
        );

        // 2) D20 reconcile_deleted while Pending commits deletion & tombstone (Ok),
        //    skips extra D20 confirm_legacy_stop and release.
        let before_step2 = toggle.quarantines.lock().await.len();
        let del_rec = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.start_identity_effect(&del_rec.to_string(), "delete", &legacy_rec.to_string())
            .await
            .unwrap();
        tx.finish_identity_effect(&del_rec.to_string(), "unknown")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        gw.reconcile_deleted(legacy_rec, del_rec, "ev-rec", &call())
            .await
            .unwrap();
        assert!(
            toggle.quarantines.lock().await[before_step2..].is_empty(),
            "D20 extra stop confirm must be skipped while Pending"
        );
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_has_registry_rows(legacy_rec)
                .await
                .unwrap()
        );

        // 3) Phase::Recover marks Ready and drains the two earlier deleted accounts
        //    (`legacy_del`, `legacy_rec`). Then cancelling the installed process `shutdown`
        //    MUST skip D20 real-time extra confirm/release for `legacy_stop` without
        //    breaking the committed reconcile_deleted.
        let before_recover = toggle.quarantines.lock().await.len();
        run_wecom_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();
        {
            let q = toggle.quarantines.lock().await;
            let recover_delta = &q[before_recover..];
            assert!(
                recover_delta
                    .iter()
                    .any(|(w, _, hold)| *w == legacy_del && *hold),
                "Phase::Recover must confirm stop and drain legacy_del"
            );
            assert!(
                recover_delta
                    .iter()
                    .any(|(w, del, hold)| *w == legacy_rec && *del == del_rec && *hold),
                "Phase::Recover must confirm stop and drain legacy_rec"
            );
            assert!(
                !recover_delta.iter().any(|(w, _, _)| *w == legacy_stop),
                "legacy_stop is not deleted yet and must not be quarantined in Recover"
            );
        }
        for w in [legacy_del, legacy_rec] {
            assert!(
                !store
                    .read(&ctx)
                    .await
                    .unwrap()
                    .wecom_has_registry_rows(w)
                    .await
                    .unwrap(),
                "Phase::Recover must have released {w}"
            );
        }
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_has_registry_rows(legacy_stop)
                .await
                .unwrap()
        );

        let del_stop = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.start_identity_effect(&del_stop.to_string(), "delete", &legacy_stop.to_string())
            .await
            .unwrap();
        tx.finish_identity_effect(&del_stop.to_string(), "unknown")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let before_shutdown_rec = toggle.quarantines.lock().await.len();
        shutdown.cancel();
        gw.reconcile_deleted(legacy_stop, del_stop, "ev-stop", &call())
            .await
            .unwrap();
        assert!(
            toggle.quarantines.lock().await[before_shutdown_rec..].is_empty(),
            "shutdown-cancelled process must emit ZERO extra D20 quarantine calls for legacy_stop"
        );
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .wecom_has_registry_rows(legacy_stop)
                .await
                .unwrap(),
            "legacy_stop row must stay pending until restart recovery"
        );

        // 4) Real process restart: fresh boot, fresh independent Permit.revoked,
        //    new WriteFence on the same cut, fresh shutdown token, and fresh Gateway.
        //    `Phase::Recover` reconciles and releases the shutdown-skipped `legacy_stop`.
        let store2 = db.fresh_edge_store().await;
        let fence2 = ctx.claim(&store2, &call()).await.unwrap();
        assert_ne!(fence2.owner_boot(), fence.owner_boot());
        assert!(fence2.epoch() > fence.epoch());
        let dir2 = TempDir::new();
        let protection2 = ProtectionLog::pending(&dir2.0, db.cut, db.wid, true).unwrap();
        protection2.activate(&store2).await.unwrap();
        let shutdown2 = CancellationToken::new();
        let gw2 = Arc::new(
            Gateway::new(
                store2.clone(),
                ctx.clone(),
                Network::new(
                    primary,
                    1,
                    [legacy_del, legacy_rec, legacy_stop].into_iter().collect(),
                    Backend::new(Endpoint::Loopback(dummy_addr), key(1), 4).unwrap(),
                    Backend::new(Endpoint::Loopback(dummy_addr), key(2), 4).unwrap(),
                    key(3),
                    &[],
                )
                .unwrap(),
                ProviderClient::loopback(issuer_addr, Some(b"0123456789abcdef0123456789abcdef"))
                    .unwrap(),
                Vault::new(&[9; 32], None).unwrap(),
                ("core", "https://example.org"),
                Bindings {
                    legacy: toggle.clone(),
                    protection: protection2,
                    index_key: key(4),
                    devices: Arc::new(FakeDeps),
                    events: Arc::new(FakeDeps),
                },
            )
            .unwrap()
            .with_wecom_readiness(WecomReadiness::pending()),
        );
        let (public2, _) = gw2.clone().install(shutdown2.clone());
        let public2 = public2
            .with_wecom_cutover(Cutover {
                expected: BTreeSet::from([primary, legacy_del, legacy_rec, legacy_stop]),
                inventory: manifest,
            })
            .unwrap();
        let before_restart = toggle.quarantines.lock().await.len();
        run_wecom_job(&public2, &ctx, &fence2, jobs::Phase::Recover)
            .await
            .unwrap();
        {
            let q = toggle.quarantines.lock().await;
            let restart_delta = &q[before_restart..];
            assert!(
                restart_delta
                    .iter()
                    .any(|(w, del, hold)| *w == legacy_stop && *del == del_stop && *hold),
                "restart Phase::Recover must confirm stop for shutdown-skipped legacy_stop"
            );
            assert!(
                !restart_delta
                    .iter()
                    .any(|(w, _, _)| *w == legacy_del || *w == legacy_rec),
                "already-released accounts must not be re-quarantined after restart"
            );
        }
        for w in [legacy_del, legacy_rec, legacy_stop] {
            assert!(
                !store2
                    .read(&ctx)
                    .await
                    .unwrap()
                    .wecom_has_registry_rows(w)
                    .await
                    .unwrap(),
                "all deleted accounts must be released after restart recovery ({w})"
            );
        }

        // 5) Stolen write lease (StaleFence) on LIVE non-shutdown, Ready `gw2`:
        //    real-time release MUST reach authority validation (NOT early-exit on shutdown),
        //    revoke `store2`, make ZERO quarantine RPC to N, and NOT trigger cold-start claim.
        let legacy_stale = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
             VALUES($1,'leg-stale','leg-stale','core')",
        )
        .bind(legacy_stale)
        .execute(&db.admin)
        .await
        .unwrap();
        db.seed(
            &store2,
            &ctx,
            &fence2,
            &format!(
                "INSERT INTO control.wecom_registry(wid,wecom_bot_id,target_wid,connector_id,expires_at)
                   VALUES(app.current_wid(),'bot-d20-stale','{legacy_stale}','conn-d20-stale',NULL);"
            ),
        )
        .await;
        sqlx::query(
            "UPDATE control.authority SET owner_boot=gen_random_uuid(), epoch=epoch+1 WHERE wid=$1",
        )
        .bind(db.wid)
        .execute(&db.admin)
        .await
        .unwrap();
        let stolen_epoch: i64 =
            sqlx::query_scalar("SELECT epoch FROM control.authority WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert!(!shutdown2.is_cancelled());
        assert!(gw2.wecom_readiness().check().is_ok());
        assert!(!store2.revoked().is_cancelled());
        let before_stale = toggle.quarantines.lock().await.len();
        gw2.release_wecom_after_delete_for_test(legacy_stale, Uuid::new_v4(), &fence2)
            .await;
        assert!(
            store2.revoked().is_cancelled(),
            "stolen lease on live Ready gw2 must fail authority validation and revoke store2"
        );
        assert!(
            toggle.quarantines.lock().await[before_stale..].is_empty(),
            "stolen lease must make ZERO quarantine RPCs"
        );
        let epoch_after: i64 =
            sqlx::query_scalar("SELECT epoch FROM control.authority WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(
            epoch_after, stolen_epoch,
            "real-time release must NOT trigger a cold-start lease claim"
        );
        let stale_rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.wecom_registry WHERE wid=$1 AND target_wid=$2",
        )
        .bind(db.wid)
        .bind(legacy_stale)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(stale_rows, 1);

        issuer_task.abort();
    })
    .await;
}

#[tokio::test]
async fn drain_deleted_pending_aborts_immediately_on_stale_fence_without_backoff_or_stop_swallow() {
    use crate::domains::identity::{
        Backend, Bindings, Endpoint, Gateway, Network, ProtectionLog, ProviderClient,
    };
    use core_domain::domains::identity::{Key, Vault};
    use core_domain::domains::wecom::Registration;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

    struct StaleTriggerLegacy {
        first_target: Uuid,
        admin: sqlx::PgPool,
        edge_wid: Uuid,
        calls: Mutex<Vec<Uuid>>,
        in_flight_cancelled: AtomicUsize,
        triggered: AtomicBool,
    }
    impl core_domain::domains::identity::LegacyAccounts for StaleTriggerLegacy {
        fn logout<'a>(
            &'a self,
            _: Uuid,
            _: &'a core_domain::access::Session,
            _: &'a Call,
        ) -> core_domain::domains::identity::Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn prepare_refresh<'a>(
            &'a self,
            _: Uuid,
            _: &'a core_domain::access::Session,
            _: &'a str,
            _: &'a Call,
        ) -> core_domain::domains::identity::Pending<'a, core_wire::domains::identity::Login> {
            Box::pin(async { Err(CoreError::Forbidden) })
        }
        fn confirm_refresh<'a>(
            &'a self,
            _: Uuid,
            _: &'a core_domain::access::Session,
            _: &'a str,
            _: &'a Call,
        ) -> core_domain::domains::identity::Pending<'a, ()> {
            Box::pin(async { Err(CoreError::Forbidden) })
        }
        fn quarantine<'a>(
            &'a self,
            wid: Uuid,
            _: Uuid,
            _: bool,
            call: &'a Call,
        ) -> core_domain::domains::identity::Pending<'a, ()> {
            Box::pin(async move {
                self.calls.lock().await.push(wid);
                if wid == self.first_target && !self.triggered.swap(true, SeqCst) {
                    // Steal authority epoch and return StaleFence immediately.
                    sqlx::query(
                        "UPDATE control.authority SET owner_boot=gen_random_uuid(), epoch=epoch+1 WHERE wid=$1",
                    )
                    .bind(self.edge_wid)
                    .execute(&self.admin)
                    .await
                    .unwrap();
                    return Err(CoreError::StaleFence);
                }
                // Other in-flight targets wait on cancellation so we prove immediate abort.
                tokio::select! {
                    () = call.cancel.cancelled() => {
                        self.in_flight_cancelled.fetch_add(1, SeqCst);
                        Err(CoreError::Busy)
                    }
                    () = tokio::time::sleep(Duration::from_secs(2)) => Ok(()),
                }
            })
        }
        fn enroll<'a>(
            &'a self,
            _: Uuid,
            _: &'a str,
            _: &'a str,
            _: &'a Call,
        ) -> core_domain::domains::identity::Pending<'a, ()> {
            Box::pin(async { Ok(()) })
        }
        fn accept<'a>(
            &'a self,
            _: core_domain::domains::identity::LegacyGrant<'a>,
            _: &'a Call,
        ) -> core_domain::domains::identity::Pending<'a, core_wire::domains::identity::Login> {
            Box::pin(async { Err(CoreError::Forbidden) })
        }
        fn prepare_revoke<'a>(
            &'a self,
            _: Uuid,
            _: &'a core_domain::access::Session,
            _: &'a str,
            _: &'a str,
            _: &'a Call,
        ) -> core_domain::domains::identity::Pending<'a, ()> {
            Box::pin(async { Err(CoreError::Forbidden) })
        }
        fn prepare_delete<'a>(
            &'a self,
            _: Uuid,
            _: Uuid,
            _: &'a core_domain::access::Session,
            _: &'a str,
            _: &'a Call,
        ) -> core_domain::domains::identity::Pending<'a, core_wire::domains::identity::Upstream> {
            Box::pin(async { Err(CoreError::Forbidden) })
        }
    }

    isolated(|db| async move {
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let mut targets: Vec<Uuid> = (0..10).map(|_| Uuid::new_v4()).collect();
        targets.sort();
        for (i, w) in targets.iter().enumerate() {
            sqlx::query(
                "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
                 VALUES($1,$2,$2,'core')",
            )
            .bind(*w)
            .bind(format!("stale-drain-{i}"))
            .execute(&db.admin)
            .await
            .unwrap();
        }
        let store = db.edge_store().await;
        let ctx = crate::domains::identity::job_context(db.wid, 1, &call())
            .await
            .unwrap();
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let dir = TempDir::new();
        let protection = ProtectionLog::pending(&dir.0, db.cut, db.wid, true).unwrap();
        protection.activate(&store).await.unwrap();
        let dummy_addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let key = |b: u8| Key::new(&[b; 32]).unwrap();
        let stale_port = Arc::new(StaleTriggerLegacy {
            first_target: targets[0],
            admin: db.admin.clone(),
            edge_wid: db.wid,
            calls: Mutex::new(Vec::new()),
            in_flight_cancelled: AtomicUsize::new(0),
            triggered: AtomicBool::new(false),
        });
        let network = Network::new(
            primary,
            1,
            targets.iter().copied().collect(),
            Backend::new(Endpoint::Loopback(dummy_addr), key(1), 4).unwrap(),
            Backend::new(Endpoint::Loopback(dummy_addr), key(2), 4).unwrap(),
            key(3),
            &[],
        )
        .unwrap();
        let readiness = WecomReadiness::pending();
        let gw = Arc::new(
            Gateway::new(
                store.clone(),
                ctx.clone(),
                network,
                ProviderClient::loopback(dummy_addr, None).unwrap(),
                Vault::new(&[9; 32], None).unwrap(),
                ("core", "https://example.org"),
                Bindings {
                    legacy: stale_port.clone(),
                    protection,
                    index_key: key(4),
                    devices: Arc::new(FakeDeps),
                    events: Arc::new(FakeDeps),
                },
            )
            .unwrap()
            .with_wecom_readiness(readiness.clone()),
        );

        let mut accounts = BTreeMap::from([(primary, vec![])]);
        let mut expected = BTreeSet::from([primary]);
        for (i, w) in targets.iter().enumerate() {
            expected.insert(*w);
            accounts.insert(
                *w,
                vec![Registration {
                    bot: format!("bot-sd-{i}"),
                    connector: format!("conn-sd-{i}"),
                    created_at: 1,
                    verified: true,
                }],
            );
        }
        store
            .write(&ctx, &fence)
            .await
            .unwrap()
            .install_wecom_inventory(
                &expected,
                &Inventory {
                    cut_id: db.cut,
                    cut_epoch: 1,
                    accounts,
                },
            )
            .await
            .unwrap();
        readiness.mark_ready();

        // Mark all 10 targets confirmed deleted (`delete='done'`, revoked, tombstone).
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO control.users(wid,id,display_name,status,created_at)
               VALUES(app.current_wid(),'local-owner','Owner','active',1);
             INSERT INTO control.external_identities(wid,id,user_id,protocol,issuer,subject,status,created_at)
               VALUES(app.current_wid(),'ext-1','local-owner','native-v1','http://127.0.0.1:1','primary-sub','active',1);
             INSERT INTO control.identity_provider(wid,id,type,base_url,display_name,external_identity_id,connected,version)
               VALUES(app.current_wid(),1,'nex-user','http://127.0.0.1:1','Test','ext-1',true,1);",
        )
        .await;
        for (i, w) in targets.iter().enumerate() {
            let sub = format!("sd-sub-{i}");
            db.seed(
                &store,
                &ctx,
                &fence,
                &format!(
                    "INSERT INTO control.identity(wid,issuer,subject,target_wid,verified_at,version)
                       VALUES(app.current_wid(),'http://127.0.0.1:1','{sub}','{w}',clock_timestamp(),1);"
                ),
            )
            .await;
            let del = Uuid::new_v4();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.start_identity_effect(&del.to_string(), "delete", &w.to_string())
                .await
                .unwrap();
            tx.finish_identity_effect(&del.to_string(), "unknown")
                .await
                .unwrap();
            tx.confirm_deleted(del, *w, "confirmed-sd").await.unwrap();
            tx.commit().await.unwrap();
        }

        let cursor_state = Arc::new(Mutex::new(DeletionCursor::default()));
        let stop = CancellationToken::new();
        let started = Instant::now();
        let err = drain_deleted_pending(
            &store,
            &ctx,
            &fence,
            &stop,
            &gw,
            Some(&readiness),
            &cursor_state,
        )
        .await
        .unwrap_err();
        assert_eq!(err, CoreError::StaleFence);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "must abort immediately on StaleFence without waiting for 2s in-flight peers"
        );
        assert!(
            store.revoked().is_cancelled(),
            "StaleFence must revoke store immediately"
        );
        let called = stale_port.calls.lock().await.clone();
        assert!(
            called.len() <= DELETED_CONCURRENCY,
            "must NOT launch new outbound RPCs past the initial concurrency window, called={}",
            called.len()
        );
        assert!(
            stale_port.in_flight_cancelled.load(SeqCst) <= DELETED_CONCURRENCY
        );
        assert!(
            !cursor_state.lock().await.backoff.contains_key(&targets[0]),
            "StaleFence MUST NOT be recorded as a single-target backoff"
        );

        // Even if `stop` is also cancelled when `revoked` is cancelled, StaleFence MUST NOT be swallowed!
        stop.cancel();
        let err_with_stop = drain_deleted_pending(
            &store,
            &ctx,
            &fence,
            &stop,
            &gw,
            Some(&readiness),
            &cursor_state,
        )
        .await
        .unwrap_err();
        assert_eq!(err_with_stop, CoreError::StaleFence);
    })
    .await;
}

#[tokio::test]
async fn legacy_wecom_bridge_overflow_fair_rotation_discovers_tail_without_clearing_busy_head() {
    use crate::domains::identity::{
        Backend, Bindings, Endpoint, Gateway, Network, ProtectionLog, ProviderClient,
    };
    use axum::{
        Json, Router,
        body::Bytes,
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
    };
    use core_domain::domains::{
        identity::{Key, Proof, Vault, hex, sha},
        wecom::{
            ACK_PATH, EVENTS_PATH, MAX_EVENTS_WIDS, PULL_PATH, Registration, now,
            sign_legacy_reply,
        },
    };
    use core_wire::{
        domains::identity::{ENVELOPE, SIGNATURE},
        internal::{RouteEnvelope, RouteTarget, Target},
    };
    use std::collections::{BTreeMap, BTreeSet};

    // Mock N implementing the agreed wire contract:
    // - `seq` is the global event high-watermark, NOT proof a full page was read past.
    // - `dirty` holds deduplicated dirty legacy wids; `cursor` fairly round-robins across
    //   all dirty wids without resetting on `afterSeq=0` and without waiting for drain.
    // - A wid leaves `dirty` ONLY when G returns an `ok: true` ACK for it (head 64 are
    //   never manually cleared).
    struct RotatingNode {
        seq: u64,
        dirty: Vec<Uuid>,
        cursor: usize,
        drop_events: bool,
        probe_empty_seq: Option<u64>,
        rollback_empty_once: bool,
        event_reqs: Vec<(u64, u64)>,
        busy_wids: BTreeMap<Uuid, usize>,
        retry_wids: BTreeSet<Uuid>,
        acked_ok: BTreeSet<Uuid>,
        acked_busy: BTreeSet<Uuid>,
        retry_pulls: BTreeSet<Uuid>,
        round: u64,
        created_at: i64,
    }

    impl RotatingNode {
        fn mark_dirty(&mut self, wid: Uuid) {
            self.seq += 1;
            if !self.dirty.contains(&wid) {
                self.dirty.push(wid);
            }
        }

        fn clear_dirty(&mut self, wid: Uuid) {
            if let Some(pos) = self.dirty.iter().position(|&w| w == wid) {
                self.dirty.remove(pos);
                if self.dirty.is_empty() {
                    self.cursor = 0;
                } else if pos < self.cursor {
                    self.cursor -= 1;
                } else {
                    self.cursor %= self.dirty.len();
                }
            }
        }

        fn next_events_page(&mut self) -> (u64, Vec<Uuid>) {
            if self.dirty.is_empty() {
                return (self.seq, vec![]);
            }
            let count = self.dirty.len().min(MAX_EVENTS_WIDS);
            let start = self.cursor % self.dirty.len();
            let mut page = Vec::with_capacity(count);
            for i in 0..count {
                page.push(self.dirty[(start + i) % self.dirty.len()]);
            }
            self.cursor = (start + count) % self.dirty.len();
            (self.seq, page)
        }
    }

    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = crate::domains::identity::job_context(db.wid, 1, &call())
            .await
            .unwrap();
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();

        // 130 legacy workspaces:
        // - w0..w31  (32): provisional `held` -> AckError::Busy -> SyncOutcome::Busy (zero Done)
        // - w32..w63 (32): HTTP 503 on `/pull` -> SyncOutcome::Retry (zero Done)
        // - w64..w128 (65): healthy tail wids (`available` -> ok:true -> SyncOutcome::Done)
        // - w129 (1): late-arriving #130 healthy wid
        let wids: Vec<Uuid> = (0..130).map(|_| Uuid::new_v4()).collect();
        let keys: Vec<String> = (0..130).map(|i| format!("legacy-rot-{i:03}")).collect();
        sqlx::query(
            "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
             SELECT u.wid, u.k, u.k, 'core'
             FROM unnest($1::uuid[], $2::text[]) AS u(wid, k)",
        )
        .bind(&wids)
        .bind(&keys)
        .execute(&db.admin)
        .await
        .unwrap();

        let at = now();
        let busy_wids: BTreeMap<Uuid, usize> = wids[..32]
            .iter()
            .copied()
            .enumerate()
            .map(|(i, w)| (w, i))
            .collect();
        let retry_wids: BTreeSet<Uuid> = wids[32..64].iter().copied().collect();
        let head_64: BTreeSet<Uuid> = wids[..64].iter().copied().collect();
        let tail_65: BTreeSet<Uuid> = wids[64..129].iter().copied().collect();
        let late_130 = wids[129];

        let g_to_n_key = Key::new(&[0x66; 32]).unwrap();
        let node = Arc::new(tokio::sync::Mutex::new(RotatingNode {
            seq: 0,
            dirty: Vec::new(),
            cursor: 0,
            drop_events: false,
            probe_empty_seq: None,
            rollback_empty_once: false,
            event_reqs: Vec::new(),
            busy_wids: busy_wids.clone(),
            retry_wids: retry_wids.clone(),
            acked_ok: BTreeSet::new(),
            acked_busy: BTreeSet::new(),
            retry_pulls: BTreeSet::new(),
            round: 1,
            created_at: at - 1_000,
        }));

        let srv_node = node.clone();
        let srv_key = g_to_n_key.clone();
        let app = Router::new().fallback(
            move |uri: axum::http::Uri, h: HeaderMap, data: Bytes| {
                let n = srv_node.clone();
                let key = srv_key.clone();
                async move {
                    let path = uri.path();
                    let proof = Proof::decode(
                        h[ENVELOPE].to_str().unwrap(),
                        h[SIGNATURE].to_str().unwrap(),
                    )
                    .unwrap();
                    let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
                    key.verify(
                        proof.signed(),
                        &env,
                        RouteTarget {
                            wid: env.wid,
                            target: Target::Legacy,
                        },
                        1,
                        path,
                    )
                    .unwrap();
                    assert_eq!(env.route, format!("POST {path}"));
                    assert!(
                        env.nonce.contains(&format!("~body~{}", hex(&sha(&data)))),
                        "request body digest must match signed envelope nonce"
                    );
                    let req: Value = serde_json::from_slice(&data).unwrap();
                    let sign = |body: String| {
                        let p = sign_legacy_reply(&key, &env, &body);
                        (StatusCode::OK, Json(json!({"proof": p, "body": body}))).into_response()
                    };
                    match path {
                        EVENTS_PATH => {
                            let after_seq = req["afterSeq"].as_u64().unwrap();
                            let wait_ms = req["waitMs"].as_u64().unwrap();
                            let mut st = n.lock().await;
                            st.event_reqs.push((after_seq, wait_ms));
                            if st.drop_events {
                                return (StatusCode::SERVICE_UNAVAILABLE, "dropped")
                                    .into_response();
                            }
                            if let Some(probe_seq) = st.probe_empty_seq.take() {
                                return sign(json!({"seq": probe_seq, "wids": []}).to_string());
                            }
                            if after_seq > st.seq && st.rollback_empty_once {
                                st.rollback_empty_once = false;
                                let seq = st.seq;
                                return sign(json!({"seq": seq, "wids": []}).to_string());
                            }
                            let (seq, page) = st.next_events_page();
                            let page_str: Vec<String> =
                                page.into_iter().map(|w| w.to_string()).collect();
                            sign(json!({"seq": seq, "wids": page_str}).to_string())
                        }
                        PULL_PATH => {
                            let mut st = n.lock().await;
                            if st.retry_wids.contains(&env.wid) {
                                st.retry_pulls.insert(env.wid);
                                return (StatusCode::SERVICE_UNAVAILABLE, "retry-head")
                                    .into_response();
                            }
                            if let Some(&idx) = st.busy_wids.get(&env.wid) {
                                let created_at = st.created_at;
                                let ops = json!([{
                                    "opId": Uuid::new_v4(),
                                    "action": "held",
                                    "botId": format!("bot-rot-busy-{idx:02}"),
                                    "connectorId": format!("conn-rot-busy-{idx:02}"),
                                    "generation": 1,
                                    "createdAt": created_at
                                }]);
                                return sign(json!({"ops": ops, "more": false}).to_string());
                            }
                            let round = st.round;
                            let created_at = st.created_at;
                            let ops = json!([{
                                "opId": Uuid::new_v4(),
                                "action": "available",
                                "botId": format!("bot-rot-ok-{}-{round}", env.wid),
                                "connectorId": format!("conn-rot-ok-{}-{round}", env.wid),
                                "generation": 1,
                                "createdAt": created_at
                            }]);
                            sign(json!({"ops": ops, "more": false}).to_string())
                        }
                        ACK_PATH => {
                            let results = req["results"].as_array().unwrap();
                            let mut st = n.lock().await;
                            if results.iter().all(|r| r["ok"] == true) {
                                st.acked_ok.insert(env.wid);
                                st.clear_dirty(env.wid);
                            } else if results.iter().any(|r| r["error"] == "busy") {
                                st.acked_busy.insert(env.wid);
                            }
                            sign(json!({"ok": true}).to_string())
                        }
                        other => panic!("unexpected path {other}"),
                    }
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let node_addr = listener.local_addr().unwrap();
        let node_task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = TempDir::new();
        let protection = ProtectionLog::pending(&dir.0, db.cut, db.wid, true).unwrap();
        protection.activate(&store).await.unwrap();
        let dummy_addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let network = Network::new(
            primary,
            1,
            wids.iter().copied().collect(),
            Backend::new(Endpoint::Loopback(dummy_addr), Key::new(&[1; 32]).unwrap(), 4).unwrap(),
            Backend::new(Endpoint::Loopback(node_addr), g_to_n_key, 4).unwrap(),
            Key::new(&[3; 32]).unwrap(),
            &[],
        )
        .unwrap();
        let real_legacy = Arc::new(network.accounts());
        let gw = Arc::new(
            Gateway::new(
                store.clone(),
                ctx.clone(),
                network,
                ProviderClient::loopback(dummy_addr, None).unwrap(),
                Vault::new(&[9; 32], None).unwrap(),
                ("core", "https://example.org"),
                Bindings {
                    legacy: real_legacy,
                    protection,
                    index_key: Key::new(&[4; 32]).unwrap(),
                    devices: Arc::new(FakeDeps),
                    events: Arc::new(FakeDeps),
                },
            )
            .unwrap()
            .with_wecom_readiness(WecomReadiness::pending()),
        );
        let (public, _) = gw.clone().install(CancellationToken::new());
        let mut expected = BTreeSet::from([primary]);
        let mut accounts = BTreeMap::from([(primary, vec![])]);
        for (i, &w) in wids.iter().enumerate() {
            expected.insert(w);
            let regs = if i < 32 {
                vec![Registration {
                    bot: format!("bot-rot-busy-{i:02}"),
                    connector: format!("conn-rot-busy-{i:02}"),
                    created_at: at - 1_000,
                    verified: false,
                }]
            } else {
                vec![]
            };
            accounts.insert(w, regs);
        }
        let public = public
            .with_wecom_cutover(Cutover {
                expected,
                inventory: Inventory {
                    cut_id: db.cut,
                    cut_epoch: 1,
                    accounts,
                },
            })
            .unwrap();
        run_wecom_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();
        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();

        // 1) 65 dirty wids: w0..w63 stay permanently Busy/Retry (ZERO Done, never manually
        //    cleared); w64 MUST be discovered and synced Done without jumping seq to 65.
        {
            let mut st = node.lock().await;
            for &w in &wids[..65] {
                st.mark_dirty(w);
            }
            assert_eq!(st.dirty.len(), 65);
        }
        for _ in 0..40 {
            let wake = run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
                .await
                .unwrap()
                .unwrap();
            if node.lock().await.acked_ok.contains(&wids[64]) {
                break;
            }
            if wake > tokio::time::Instant::now() {
                tokio::time::sleep_until(wake).await;
            }
        }
        {
            let st = node.lock().await;
            assert!(st.acked_ok.contains(&wids[64]), "wid #65 must sync Done");
            assert!(
                !st.acked_busy.is_empty() && !st.retry_pulls.is_empty(),
                "head 64 must exercise both Busy and Retry paths"
            );
            assert_eq!(st.dirty.len(), 64, "head 64 must never be cleared");
            assert!(st.dirty.iter().all(|w| head_64.contains(w)));
            assert!(
                st.event_reqs.iter().all(|&(after_seq, _)| after_seq == 0),
                "overflow must never skip unread pages by jumping afterSeq to high-watermark"
            );
        }

        // 2) 129 dirty wids: head 64 remain permanently Busy/Retry (ZERO Done);
        //    ALL 65 tail wids (w64..w128, > 2 full pages) MUST be discovered and synced Done.
        {
            let mut st = node.lock().await;
            st.acked_ok.clear();
            st.event_reqs.clear();
            st.round += 1;
            for &w in &wids[64..129] {
                st.mark_dirty(w);
            }
            assert_eq!(st.dirty.len(), 129);
        }
        for _ in 0..80 {
            let wake = run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
                .await
                .unwrap()
                .unwrap();
            if node.lock().await.acked_ok.len() == tail_65.len() {
                break;
            }
            if wake > tokio::time::Instant::now() {
                tokio::time::sleep_until(wake).await;
            }
        }
        {
            let st = node.lock().await;
            assert_eq!(st.acked_ok, tail_65, "all 65 tail wids (#65..#129) must sync Done");
            assert_eq!(st.dirty.len(), 64, "head 64 remain dirty with zero Done");
            assert!(st.dirty.iter().all(|w| head_64.contains(w)));
            assert!(st.event_reqs.iter().all(|&(after_seq, _)| after_seq == 0));
        }

        // 3) Late-arriving #130 while all 64 head wids are backed off:
        //    verify idle overflow stays throttled (wake > now) and still discovers #130.
        let mut throttled_wake = None;
        for _ in 0..32 {
            let wake = run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
                .await
                .unwrap()
                .unwrap();
            if wake > tokio::time::Instant::now() + Duration::from_millis(50) {
                throttled_wake = Some(wake);
                break;
            }
        }
        let mut wake = throttled_wake
            .expect("all-backed-off overflow must stay throttled rather than hot-spinning");
        {
            let mut st = node.lock().await;
            st.acked_ok.clear();
            st.event_reqs.clear();
            st.mark_dirty(late_130);
            assert_eq!(st.dirty.len(), 65);
        }
        for _ in 0..10 {
            if wake > tokio::time::Instant::now() {
                tokio::time::sleep_until(wake).await;
            }
            wake = run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
                .await
                .unwrap()
                .unwrap();
            if node.lock().await.acked_ok.contains(&late_130) {
                break;
            }
        }
        {
            let st = node.lock().await;
            assert!(st.acked_ok.contains(&late_130), "late #130 must sync Done");
            assert_eq!(st.dirty.len(), 64);
            assert!(st.event_reqs.iter().all(|&(after_seq, _)| after_seq == 0));
        }

        // 4) Rollback + Overflow (`seq: 200 -> 65` with 65 dirty wids, head 64 Busy/Retry):
        //    cover both (a) direct full-page rollback+overflow and (b) empty rollback
        //    response followed by immediate `events(0, 0)` into overflow.
        for empty_first in [false, true] {
            run_bridge_job(&public, &ctx, &fence, jobs::Phase::Recover)
                .await
                .unwrap();
            {
                let mut st = node.lock().await;
                st.probe_empty_seq = Some(200);
                st.acked_ok.clear();
                st.event_reqs.clear();
            }
            run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
                .await
                .unwrap();
            {
                let mut st = node.lock().await;
                st.seq = 65;
                st.cursor = 0;
                st.round += 1;
                st.rollback_empty_once = empty_first;
                st.dirty = wids[..65].to_vec();
                st.event_reqs.clear();
            }
            for _ in 0..45 {
                let wake = run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
                    .await
                    .unwrap()
                    .unwrap();
                if node.lock().await.acked_ok.contains(&wids[64]) {
                    break;
                }
                if wake > tokio::time::Instant::now() {
                    tokio::time::sleep_until(wake).await;
                }
            }
            let st = node.lock().await;
            assert!(
                st.acked_ok.contains(&wids[64]),
                "rollback+overflow (empty_first={empty_first}) must reach wid #65"
            );
            assert_eq!(
                st.event_reqs[0].0, 200,
                "first poll after probe must send old seq=200"
            );
            assert!(
                st.event_reqs[1..]
                    .iter()
                    .all(|&(after_seq, _)| after_seq == 0),
                "after rollback+overflow (empty_first={empty_first}), follow-up polls must reset afterSeq to 0, never 65"
            );
            assert_eq!(st.dirty.len(), 64);
        }

        // 5) Dropped `/events` response (HTTP 503) followed by G restart (`Phase::Recover`):
        //    must back off without skipping unread pages, and recover ALL 65 tail wids
        //    after restart while head 64 remain permanently Busy/Retry.
        {
            let mut st = node.lock().await;
            st.acked_ok.clear();
            st.event_reqs.clear();
            st.round += 1;
            for &w in &wids[64..129] {
                st.mark_dirty(w);
            }
            st.drop_events = true;
        }
        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();
        let drop_wake = run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
            .await
            .unwrap()
            .unwrap();
        assert!(
            drop_wake > tokio::time::Instant::now(),
            "dropped /events response must enter bounded backoff"
        );
        assert!(node.lock().await.acked_ok.is_empty());

        // Simulate G restart while N recovers from dropped /events.
        node.lock().await.drop_events = false;
        node.lock().await.event_reqs.clear();
        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();
        for _ in 0..80 {
            let wake = run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
                .await
                .unwrap()
                .unwrap();
            if node.lock().await.acked_ok.len() == tail_65.len() {
                break;
            }
            if wake > tokio::time::Instant::now() {
                tokio::time::sleep_until(wake).await;
            }
        }
        {
            let st = node.lock().await;
            assert_eq!(
                st.acked_ok, tail_65,
                "restart after dropped /events must recover all 65 tail wids without skipping"
            );
            assert_eq!(st.dirty.len(), 64);
            assert!(st.event_reqs.iter().all(|&(after_seq, _)| after_seq == 0));
        }

        node_task.abort();
    })
    .await;
}

#[tokio::test]
async fn legacy_wecom_bridge_same_wave_stale_fence_revokes_aborts_peers_preserves_unknown_and_isolates_busy()
 {
    use crate::domains::identity::{
        Backend, Bindings, Endpoint, Gateway, Network, ProtectionLog, ProviderClient,
    };
    use axum::{
        Json, Router,
        body::Bytes,
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
    };
    use core_domain::domains::{
        identity::{Key, Proof, Vault, hex, sha},
        wecom::{
            ACK_PATH, BridgeAction, BridgeOp, EVENTS_PATH, PULL_PATH, Registration, now,
            sign_legacy_reply,
        },
    };
    use core_wire::{
        domains::identity::{ENVELOPE, SIGNATURE},
        internal::{RouteEnvelope, RouteTarget, Target},
    };
    use std::collections::{BTreeMap, BTreeSet, VecDeque};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use tokio::sync::{Notify, watch};

    isolated(|db| async move {
        let store = db.edge_store().await;
        let ctx = crate::domains::identity::job_context(db.wid, 1, &call())
            .await
            .unwrap();
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let primary: Uuid =
            sqlx::query_scalar("SELECT wid FROM control.workspace WHERE wid<>$1 LIMIT 1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap();
        let w1 = Uuid::new_v4();
        let w2 = Uuid::new_v4();
        let w3 = Uuid::new_v4();
        let w4 = Uuid::new_v4();
        for (i, w) in [w1, w2, w3, w4].into_iter().enumerate() {
            sqlx::query(
                "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
                 VALUES($1,$2,$2,'core')",
            )
            .bind(w)
            .bind(format!("legacy-wave-stale-{i}"))
            .execute(&db.admin)
            .await
            .unwrap();
        }

        let at = now();
        let g_to_n_key = Key::new(&[0x77; 32]).unwrap();
        let event_queue = Arc::new(tokio::sync::Mutex::new(VecDeque::<(u64, Vec<Uuid>)>::new()));
        let pull_ops = Arc::new(tokio::sync::Mutex::new(
            BTreeMap::<Uuid, VecDeque<Value>>::new(),
        ));
        let acked = Arc::new(tokio::sync::Mutex::new(Vec::<(Uuid, Vec<Value>)>::new()));
        let stale_phase = Arc::new(AtomicBool::new(false));
        let (peers_tx, peers_rx) = watch::channel(0usize);
        let peers_tx = Arc::new(peers_tx);
        let (w2_tx, w2_rx) = watch::channel(false);
        let w2_tx = Arc::new(w2_tx);
        let pull_after_revoke = Arc::new(AtomicUsize::new(0));
        let events_calls = Arc::new(AtomicUsize::new(0));

        let srv_events = event_queue.clone();
        let srv_pulls = pull_ops.clone();
        let srv_acked = acked.clone();
        let srv_stale = stale_phase.clone();
        let srv_peers_tx = peers_tx.clone();
        let srv_peers_rx = peers_rx.clone();
        let srv_w2_tx = w2_tx.clone();
        let srv_w2_rx = w2_rx.clone();
        let srv_pull_after = pull_after_revoke.clone();
        let srv_events_calls = events_calls.clone();
        let srv_key = g_to_n_key.clone();
        let srv_admin = db.admin.clone();
        let edge_wid = db.wid;

        let app = Router::new().fallback(
            move |uri: axum::http::Uri, h: HeaderMap, data: Bytes| {
                let events_q = srv_events.clone();
                let pulls_m = srv_pulls.clone();
                let acked_v = srv_acked.clone();
                let stale_mode = srv_stale.clone();
                let peers_s = srv_peers_tx.clone();
                let mut peers_r = srv_peers_rx.clone();
                let w2_s = srv_w2_tx.clone();
                let mut w2_r = srv_w2_rx.clone();
                let pull_after = srv_pull_after.clone();
                let ev_calls = srv_events_calls.clone();
                let key = srv_key.clone();
                let admin = srv_admin.clone();
                async move {
                    let path = uri.path();
                    let proof = Proof::decode(
                        h[ENVELOPE].to_str().unwrap(),
                        h[SIGNATURE].to_str().unwrap(),
                    )
                    .unwrap();
                    let env: RouteEnvelope = serde_json::from_slice(proof.signed().raw).unwrap();
                    key.verify(
                        proof.signed(),
                        &env,
                        RouteTarget {
                            wid: env.wid,
                            target: Target::Legacy,
                        },
                        1,
                        path,
                    )
                    .unwrap();
                    assert_eq!(env.route, format!("POST {path}"));
                    assert!(env.nonce.contains(&format!("~body~{}", hex(&sha(&data)))));
                    let req: Value = serde_json::from_slice(&data).unwrap();
                    let sign = |body: String| {
                        let p = sign_legacy_reply(&key, &env, &body);
                        (StatusCode::OK, Json(json!({"proof": p, "body": body}))).into_response()
                    };
                    match path {
                        EVENTS_PATH => {
                            ev_calls.fetch_add(1, SeqCst);
                            let (seq, wids) = events_q
                                .lock()
                                .await
                                .pop_front()
                                .unwrap_or((0, vec![]));
                            let wids: Vec<String> =
                                wids.into_iter().map(|w| w.to_string()).collect();
                            sign(json!({"seq": seq, "wids": wids}).to_string())
                        }
                        PULL_PATH => {
                            let ops = pulls_m
                                .lock()
                                .await
                                .get_mut(&env.wid)
                                .and_then(VecDeque::pop_front)
                                .unwrap_or_else(|| json!([]));
                            if stale_mode.load(SeqCst) {
                                if env.wid == w3 || env.wid == w4 {
                                    // Hold peers w3/w4 inside `/pull` so we prove `revoked`
                                    // cancels in-flight pulls immediately without letting
                                    // them proceed to write or ACK.
                                    peers_s.send_modify(|n| *n += 1);
                                    tokio::time::sleep(Duration::from_secs(5)).await;
                                    pull_after.fetch_add(1, SeqCst);
                                } else if env.wid == w1 {
                                    // Wait until w2 has committed and entered `/ack`, and
                                    // peers w3/w4 are in-flight in `/pull`.
                                    let _ = w2_r.wait_for(|&seen| seen).await;
                                    let _ = peers_r.wait_for(|&cnt| cnt >= 2).await;
                                    // Hold a brief FOR UPDATE lock on w1's verified row from
                                    // admin, bump `control.authority` epoch (causing PG write
                                    // guard P7001 inside w1's write path), then commit.
                                    let lock_ready = Arc::new(Notify::new());
                                    let lock_sig = lock_ready.clone();
                                    let admin2 = admin.clone();
                                    tokio::spawn(async move {
                                        let mut tx = admin2.begin().await.unwrap();
                                        let _: Option<i32> = sqlx::query_scalar(
                                            "SELECT 1 FROM control.wecom_registry
                                             WHERE wid=$1 AND wecom_bot_id='bot-w1-p7001'
                                             FOR UPDATE",
                                        )
                                        .bind(edge_wid)
                                        .fetch_optional(&mut *tx)
                                        .await
                                        .unwrap();
                                        lock_sig.notify_one();
                                        tokio::time::sleep(Duration::from_millis(30)).await;
                                        sqlx::query(
                                            "UPDATE control.authority
                                             SET owner_boot=gen_random_uuid(), epoch=epoch+1
                                             WHERE wid=$1",
                                        )
                                        .bind(edge_wid)
                                        .execute(&mut *tx)
                                        .await
                                        .unwrap();
                                        tx.commit().await.unwrap();
                                    });
                                    lock_ready.notified().await;
                                }
                            }
                            sign(json!({"ops": ops, "more": false}).to_string())
                        }
                        ACK_PATH => {
                            let results = req["results"].as_array().unwrap().clone();
                            acked_v.lock().await.push((env.wid, results));
                            if stale_mode.load(SeqCst) && env.wid == w2 {
                                // w2's op committed in PG and its ACK reached N; hold the
                                // HTTP response so revoking cancels w2's in-flight ACK
                                // (producing an unknown-outcome sent op on G).
                                let _ = w2_s.send(true);
                                tokio::time::sleep(Duration::from_secs(5)).await;
                            }
                            sign(json!({"ok": true}).to_string())
                        }
                        other => panic!("unexpected path {other}"),
                    }
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let node_addr = listener.local_addr().unwrap();
        let node_task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = TempDir::new();
        let protection = ProtectionLog::pending(&dir.0, db.cut, db.wid, true).unwrap();
        protection.activate(&store).await.unwrap();
        let dummy_addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
        let network = Network::new(
            primary,
            1,
            [w1, w2, w3, w4].into(),
            Backend::new(Endpoint::Loopback(dummy_addr), Key::new(&[1; 32]).unwrap(), 4).unwrap(),
            Backend::new(Endpoint::Loopback(node_addr), g_to_n_key.clone(), 4).unwrap(),
            Key::new(&[3; 32]).unwrap(),
            &[],
        )
        .unwrap();
        let real_legacy = Arc::new(network.accounts());
        let gw = Arc::new(
            Gateway::new(
                store.clone(),
                ctx.clone(),
                network,
                ProviderClient::loopback(dummy_addr, None).unwrap(),
                Vault::new(&[9; 32], None).unwrap(),
                ("core", "https://example.org"),
                Bindings {
                    legacy: real_legacy,
                    protection: protection.clone(),
                    index_key: Key::new(&[4; 32]).unwrap(),
                    devices: Arc::new(FakeDeps),
                    events: Arc::new(FakeDeps),
                },
            )
            .unwrap()
            .with_wecom_readiness(WecomReadiness::pending()),
        );
        let (public, _) = gw.clone().install(CancellationToken::new());
        let public = public
            .with_wecom_cutover(Cutover {
                expected: BTreeSet::from([primary, w1, w2, w3, w4]),
                inventory: Inventory {
                    cut_id: db.cut,
                    cut_epoch: 1,
                    accounts: BTreeMap::from([
                        (primary, vec![]),
                        (
                            w1,
                            vec![
                                Registration {
                                    bot: "bot-w1-busy".into(),
                                    connector: "conn-w1-busy".into(),
                                    created_at: at - 1_000,
                                    verified: false,
                                },
                                Registration {
                                    bot: "bot-w1-p7001".into(),
                                    connector: "conn-w1-p7001".into(),
                                    created_at: 1,
                                    verified: true,
                                },
                            ],
                        ),
                        (w2, vec![]),
                        (w3, vec![]),
                        (w4, vec![]),
                    ]),
                },
            })
            .unwrap();
        run_wecom_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();
        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();

        // Part A: Single-workspace Busy on w1 in a 4-workspace wave MUST NOT revoke the
        // store or abort peers w2, w3, w4.
        event_queue
            .lock()
            .await
            .push_back((1, vec![w1, w2, w3, w4]));
        {
            let mut m = pull_ops.lock().await;
            m.insert(
                w1,
                VecDeque::from([json!([{
                    "opId": Uuid::new_v4(),
                    "action": "held",
                    "botId": "bot-w1-busy",
                    "connectorId": "conn-w1-busy",
                    "generation": 1,
                    "createdAt": at - 1_000
                }])]),
            );
            for (w, tag) in [(w2, "w2"), (w3, "w3"), (w4, "w4")] {
                m.insert(
                    w,
                    VecDeque::from([json!([{
                        "opId": Uuid::new_v4(),
                        "action": "claim",
                        "botId": format!("bot-a-{tag}"),
                        "connectorId": format!("conn-a-{tag}"),
                        "generation": 1,
                        "createdAt": at - 1_000
                    }])]),
                );
            }
        }
        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick)
            .await
            .unwrap();
        assert!(
            !store.revoked().is_cancelled(),
            "single-workspace Busy MUST NOT trigger global revocation"
        );
        {
            let chunks = std::mem::take(&mut *acked.lock().await);
            assert_eq!(chunks.len(), 4, "all 4 workspaces in wave must complete");
            let w1_ack = chunks.iter().find(|(w, _)| *w == w1).unwrap();
            assert_eq!(w1_ack.1[0]["error"], "busy");
            for peer in [w2, w3, w4] {
                let peer_ack = chunks.iter().find(|(w, _)| *w == peer).unwrap();
                assert_eq!(peer_ack.1[0]["ok"], true);
            }
        }

        // Part B: Same-wave 4-workspace StaleFence (P7001 write guard on w1):
        // - w2 commits `op_w2_unk` and its ACK is in-flight (unknown outcome on G).
        // - w3, w4 are in-flight in `/pull`.
        // - w1 hits P7001 (`StaleFence`), immediately calls `store.revoke()`, cancels
        //   in-flight pull/ack via linked `revoked`, aborts the wave in < 2s, sends ZERO
        //   ACKs for w1/w3/w4, and exits `Err(CoreError::StaleFence)` with store revoked.
        run_bridge_job(&public, &ctx, &fence, jobs::Phase::Recover)
            .await
            .unwrap();
        let op_w1_stale = Uuid::new_v4();
        let op_w2_unk = Uuid::new_v4();
        let w2_created_at = at - 5_000;
        stale_phase.store(true, SeqCst);
        event_queue
            .lock()
            .await
            .push_back((2, vec![w1, w2, w3, w4]));
        {
            let mut m = pull_ops.lock().await;
            m.insert(
                w1,
                VecDeque::from([json!([{
                    "opId": op_w1_stale,
                    "action": "claim",
                    "botId": "bot-w1-p7001",
                    "connectorId": "conn-w1-p7001",
                    "generation": 1,
                    "createdAt": at - 1_000
                }])]),
            );
            m.insert(
                w2,
                VecDeque::from([json!([{
                    "opId": op_w2_unk,
                    "action": "claim",
                    "botId": "bot-w2-unk",
                    "connectorId": "conn-w2-unk",
                    "generation": 1,
                    "createdAt": w2_created_at
                }])]),
            );
            for (w, tag) in [(w3, "w3"), (w4, "w4")] {
                m.insert(
                    w,
                    VecDeque::from([json!([{
                        "opId": Uuid::new_v4(),
                        "action": "claim",
                        "botId": format!("bot-b-{tag}"),
                        "connectorId": format!("conn-b-{tag}"),
                        "generation": 1,
                        "createdAt": at - 1_000
                    }])]),
                );
            }
        }
        let started = tokio::time::Instant::now();
        let res = run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick).await;
        assert_eq!(res, Err(CoreError::StaleFence));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "same-wave StaleFence must abort in-flight peers immediately instead of waiting 5s"
        );
        assert!(
            store.revoked().is_cancelled(),
            "StaleFence MUST call store.revoke() so http/jobs exits instead of backing off"
        );
        assert_eq!(
            pull_after_revoke.load(SeqCst),
            0,
            "peer pulls must be aborted by linked revoked cancellation"
        );
        {
            let chunks = std::mem::take(&mut *acked.lock().await);
            assert!(
                chunks.iter().all(|(w, _)| *w == w2),
                "w1, w3, w4 must send ZERO ACKs after lease loss; got {:?}",
                chunks.iter().map(|(w, _)| *w).collect::<Vec<_>>()
            );
        }

        // Subsequent tick after revocation makes ZERO outbound `/events` calls.
        let ev_before = events_calls.load(SeqCst);
        let res_after = run_bridge_job(&public, &ctx, &fence, jobs::Phase::Tick).await;
        assert_eq!(res_after, Err(CoreError::StaleFence));
        assert_eq!(events_calls.load(SeqCst), ev_before);

        // Verify w1's P7001 write left zero receipt, while w2's unknown-outcome committed
        // op is recorded once and replaying the same opId under a new leader returns the
        // exact original receipt without duplicating or extending the lease!
        let w1_receipts: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.wecom_op_receipt WHERE wid=$1 AND op_id=$2",
        )
        .bind(db.wid)
        .bind(op_w1_stale)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(w1_receipts, 0, "P7001-rejected write must commit no receipt");

        let orig_exp: Option<i64> = sqlx::query_scalar(
            "SELECT expires_at FROM control.wecom_registry
             WHERE wid=$1 AND wecom_bot_id='bot-w2-unk'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        let orig_exp = orig_exp.expect("w2 committed provisional lease before ACK abort");

        // Fresh leader takes over with an independent Permit.revoked, new boot, and
        // higher authority epoch; old store/fence stays revoked and rejected, while
        // replaying w2's unknown-sent `op_w2_unk` returns the original immutable receipt!
        let store2 = db.fresh_edge_store().await;
        let fence2 = ctx.claim(&store2, &call()).await.unwrap();
        assert!(!store2.revoked().is_cancelled());
        assert!(store.revoked().is_cancelled());
        assert_ne!(fence2.owner_boot(), fence.owner_boot());
        assert!(fence2.epoch() > fence.epoch());
        assert_eq!(
            store.write(&ctx, &fence).await.err(),
            Some(CoreError::StaleFence),
            "old leader store/fence must stay rejected after authority takeover"
        );
        let replay_op = BridgeOp {
            op_id: op_w2_unk,
            action: BridgeAction::Claim,
            bot_id: "bot-w2-unk".into(),
            connector_id: "conn-w2-unk".into(),
            generation: 1,
            created_at: w2_created_at,
            after: None,
        };
        let mut tx2 = store2.write(&ctx, &fence2).await.unwrap();
        let replayed = tx2.wecom_bridge_write(w2, replay_op).await.unwrap();
        tx2.commit().await.unwrap();
        assert!(replayed.is_ok());
        assert_eq!(
            replayed.payload,
            core_domain::domains::wecom::AckPayload::Lease {
                verified: false,
                expires_at: Some(orig_exp),
            },
            "replaying an unknown-sent op must return original immutable receipt without extending"
        );
        let after_exp: Option<i64> = sqlx::query_scalar(
            "SELECT expires_at FROM control.wecom_registry
             WHERE wid=$1 AND wecom_bot_id='bot-w2-unk'",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(after_exp, Some(orig_exp));

        // Part C: Even when `store2.validate()` returns StaleFence purely via local fence
        // mismatch (passing old `fence` against live `store2` without PgStore::checked revoking),
        // `run_bridge_job` MUST immediately call `store2.revoke()`, emit ZERO `/events` RPCs,
        // and reject subsequent ticks even with `fence2`.
        let dir2 = TempDir::new();
        let protection2 = ProtectionLog::pending(&dir2.0, db.cut, db.wid, true).unwrap();
        protection2.activate(&store2).await.unwrap();
        let network2 = Network::new(
            primary,
            1,
            [w1, w2, w3, w4].into(),
            Backend::new(Endpoint::Loopback(dummy_addr), Key::new(&[1; 32]).unwrap(), 4).unwrap(),
            Backend::new(Endpoint::Loopback(node_addr), g_to_n_key, 4).unwrap(),
            Key::new(&[3; 32]).unwrap(),
            &[],
        )
        .unwrap();
        let real_legacy2 = Arc::new(network2.accounts());
        let readiness2 = WecomReadiness::pending();
        readiness2.mark_ready();
        let gw2 = Arc::new(
            Gateway::new(
                store2.clone(),
                ctx.clone(),
                network2,
                ProviderClient::loopback(dummy_addr, None).unwrap(),
                Vault::new(&[9; 32], None).unwrap(),
                ("core", "https://example.org"),
                Bindings {
                    legacy: real_legacy2,
                    protection: protection2,
                    index_key: Key::new(&[4; 32]).unwrap(),
                    devices: Arc::new(FakeDeps),
                    events: Arc::new(FakeDeps),
                },
            )
            .unwrap()
            .with_wecom_readiness(readiness2),
        );
        let (public2, _) = gw2.install(CancellationToken::new());
        run_bridge_job(&public2, &ctx, &fence2, jobs::Phase::Recover)
            .await
            .unwrap();
        assert!(!store2.revoked().is_cancelled());
        let ev_before_mismatch = events_calls.load(SeqCst);
        let mismatch_res = run_bridge_job(&public2, &ctx, &fence, jobs::Phase::Tick).await;
        assert_eq!(mismatch_res, Err(CoreError::StaleFence));
        assert!(
            store2.revoked().is_cancelled(),
            "local StaleFence in run_bridge_tick must still revoke store2"
        );
        assert_eq!(
            events_calls.load(SeqCst),
            ev_before_mismatch,
            "must send ZERO /events requests after local StaleFence"
        );
        assert_eq!(
            run_bridge_job(&public2, &ctx, &fence2, jobs::Phase::Tick).await,
            Err(CoreError::StaleFence)
        );
        assert_eq!(events_calls.load(SeqCst), ev_before_mismatch);

        node_task.abort();
    })
    .await;
}

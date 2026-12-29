//! Unified Mode account deletion closed-loop tests (Batch 3B).
//! Exercises real Multi-W admin `activate`/`deactivate`, PG transactions,
//! ProtectionLog sealing, passthrough WS teardown, and unknown-outcome reconciliation.
use super::*;
use axum::{Extension, extract::WebSocketUpgrade, http::StatusCode, response::IntoResponse};
use core_service::compose::{Application, fixture_routers};
use futures_util::{SinkExt, StreamExt};
use std::{
    sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    time::Duration,
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};

struct DeleteHarness {
    g: Arc<Gateway>,
    public: Router,
    public_addr: SocketAddr,
    ws_admin: WorkspaceAdminClient,
    ws_admin_addr: SocketAddr,
    ws_admin_down: Arc<AtomicBool>,
    ws_activate_failures: Arc<AtomicUsize>,
    ws_deactivate_calls: Arc<AtomicUsize>,
    node_calls: Arc<AtomicUsize>,
    provider_delete_status: Arc<AtomicUsize>,
    provider_delete_calls: Arc<AtomicUsize>,
    primary: Uuid,
    other: Uuid,
    sibling: Uuid,
    servers: Vec<JoinHandle<()>>,
}

impl Drop for DeleteHarness {
    fn drop(&mut self) {
        for handle in &self.servers {
            handle.abort();
        }
    }
}

fn ws_app(wid: Uuid, stop: CancellationToken) -> Application {
    let state = wh::AppState::locked(stop);
    let router = Router::new().route(
        "/api/thing/{id}",
        get(move || async move { Json(json!({"wid": wid})) }),
    );
    Application {
        state: Arc::new(state),
        router,
    }
}

fn passthrough_node(calls: Arc<AtomicUsize>) -> Router {
    let echo = get(|socket: WebSocketUpgrade| async move {
        socket.on_upgrade(|mut ws| async move {
            while let Some(Ok(msg)) = ws.recv().await {
                if ws.send(msg).await.is_err() {
                    break;
                }
            }
        })
    });
    let ws_calls = calls.clone();
    let dcp_echo = get(move |socket: WebSocketUpgrade| {
        ws_calls.fetch_add(1, SeqCst);
        async move {
            socket.on_upgrade(|mut ws| async move {
                while let Some(Ok(msg)) = ws.recv().await {
                    if ws.send(msg).await.is_err() {
                        break;
                    }
                }
            })
        }
    });
    Router::new()
        .route("/dcp/v1/connect", dcp_echo)
        .route("/api/cli-agents/stream", echo)
        .fallback(move || {
            calls.fetch_add(1, SeqCst);
            async { Json(json!({"node": true})) }
        })
}

async fn setup_delete_harness(db: &Database) -> DeleteHarness {
    let (issuer_listener, issuer_addr) = socket().await;
    let (ws_business_listener, ws_business_addr) = socket().await;
    let (ws_admin_listener, ws_admin_addr) = socket().await;
    let (node_listener, node_addr) = socket().await;
    let (public_listener, public_addr) = socket().await;

    let primary: Uuid =
        sqlx::query_scalar("SELECT wid FROM control.workspace WHERE legacy_key='two'")
            .fetch_one(&db.admin)
            .await
            .unwrap();
    let other = Uuid::new_v4();
    let sibling = Uuid::new_v4();
    for (wid, key_name) in [(other, "unified-other"), (sibling, "unified-sibling")] {
        sqlx::query(
            "INSERT INTO control.workspace(wid,legacy_key,legacy_core_id,public_core_id)
             VALUES($1,$2,$2,'core')",
        )
        .bind(wid)
        .bind(key_name)
        .execute(&db.admin)
        .await
        .unwrap();
    }

    let allowed = [primary, other, sibling];
    let (business_router, raw_admin_router) =
        fixture_routers(key(1), key(2), key(6), move |wid, epoch, stop| {
            if epoch != 1 || !allowed.contains(&wid) {
                return Err(CoreError::Forbidden);
            }
            Ok(ws_app(wid, stop))
        })
        .unwrap();

    let ws_admin_down = Arc::new(AtomicBool::new(false));
    let ws_activate_failures = Arc::new(AtomicUsize::new(0));
    let ws_deactivate_calls = Arc::new(AtomicUsize::new(0));
    let node_calls = Arc::new(AtomicUsize::new(0));
    let down_flag = ws_admin_down.clone();
    let act_failures = ws_activate_failures.clone();
    let deact_counter = ws_deactivate_calls.clone();
    let gated_admin_router = Router::new().fallback(move |req: Request| {
        let down = down_flag.clone();
        let act_fail = act_failures.clone();
        let counter = deact_counter.clone();
        let inner = raw_admin_router.clone();
        async move {
            if req.uri().path().ends_with("/deactivate") {
                counter.fetch_add(1, SeqCst);
            }
            if req.uri().path().ends_with("/activate")
                && act_fail
                    .fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1))
                    .is_ok()
            {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            if down.load(SeqCst) {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            inner.oneshot(req).await.unwrap()
        }
    });

    let provider_delete_status = Arc::new(AtomicUsize::new(202));
    let provider_delete_calls = Arc::new(AtomicUsize::new(0));
    let del_status = provider_delete_status.clone();
    let del_calls = provider_delete_calls.clone();
    let issuer_router =
        Router::new()
            .route(
                "/v1/nexbot/session",
                get(|h: HeaderMap| async move {
                    let cookie = h["cookie"].to_str().unwrap_or_default();
                    let subject = if cookie.ends_with('4') {
                        "new"
                    } else if cookie.ends_with('5') {
                        "sibling"
                    } else {
                        "one"
                    };
                    Json(json!({
                        "user": {
                            "userId": subject,
                            "displayName": "Fixture",
                            "isInternal": true
                        }
                    }))
                }),
            )
            .route(
                provider::DELETE,
                post(
                    |Extension((status, calls)): Extension<(
                        Arc<AtomicUsize>,
                        Arc<AtomicUsize>,
                    )>| async move {
                        calls.fetch_add(1, SeqCst);
                        let code = status.load(SeqCst) as u16;
                        let body = if code == 202 {
                            json!({"status": "deleting"})
                        } else if code == 403 {
                            json!({"error": "admin_cannot_delete"})
                        } else {
                            json!({"error": "unavailable"})
                        };
                        (StatusCode::from_u16(code).unwrap(), Json(body))
                    },
                ),
            )
            .layer(Extension((del_status, del_calls)));

    let mut provider = ProviderClient::new(Some(&[9; 32])).unwrap();
    provider.base = format!("http://{issuer_addr}");
    let vault = Vault::new(&[4; 32], None).unwrap();
    let store = db.edge_store().await;
    let ctx = job_context(db.wid, 1, &call()).await.unwrap();
    let fence = ctx.claim(&store, &call()).await.unwrap();
    let base = &provider.base;
    db.seed(
        &store,
        &ctx,
        &fence,
        &format!(
            "INSERT INTO control.users VALUES('{0}','local-owner','owner','active',1,1,NULL,'dev@example.org');
             INSERT INTO control.workspaces VALUES('{0}','personal','old-core',1,'local-owner','test','active',1,1);
             INSERT INTO control.memberships VALUES('{0}','personal','local-owner','active',1,1);
             INSERT INTO control.external_identities VALUES('{0}','ext','local-owner','native-v1','{base}','one','active',1,NULL);
             INSERT INTO control.identity_provider VALUES('{0}',1,'nex-user','{base}','Test','ext',TRUE,1);",
            db.wid
        ),
    )
    .await;

    let network = Network::new(
        primary,
        1,
        Default::default(),
        Backend::new(Endpoint::Loopback(ws_business_addr), key(1), 16).unwrap(),
        Backend::new(Endpoint::Loopback(node_addr), key(2), 16).unwrap(),
        key(3),
        &[("GET", "/api/thing/{id}")],
    )
    .unwrap();
    let ws_admin = WorkspaceAdminClient::new(ws_admin_addr, key(6), 1).unwrap();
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
                protection: ProtectionLog::memory(db.cut, db.wid),
                index_key: key(5),
            },
        )
        .unwrap()
        .with_passthrough(PassthroughBackend::new(node_addr).unwrap())
        .unwrap()
        .with_workspace_admin(ws_admin.clone())
        .with_account_bridge(|wid| Ok(Arc::new(AccountDevices(wid))))
        .ingress(&["localhost:8800".into()], None, None)
        .unwrap(),
    );
    let (pub_state, _int_state) = g.clone().install(CancellationToken::new());
    let assets = crate::domains::public_assets::Assets::new(
        None,
        "https://example.org",
        true,
        true,
        crate::domains::public_assets::Downloads::new(None).unwrap(),
    )
    .unwrap();
    let public = crate::router(pub_state.with_service(assets));

    let servers = vec![
        serve(issuer_listener, issuer_router),
        serve(ws_business_listener, business_router),
        serve(ws_admin_listener, gated_admin_router),
        serve(node_listener, passthrough_node(node_calls.clone())),
        serve(public_listener, public.clone()),
    ];

    let mut tx = g.write(&call()).await.unwrap();
    for (wid, subject, email) in [
        (primary, "one", "dev@example.org"),
        (other, "new", "new@example.org"),
        (sibling, "sibling", "sibling@example.org"),
    ] {
        tx.upsert_account_route(&UpsertAccountRoute {
            issuer: &g.provider.base,
            subject,
            account_wid: wid,
            state: AccountRouteState::Active,
            email_sha256: Some(&hash(email)),
        })
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();

    for wid in [primary, other, sibling] {
        ws_admin.activate(wid, &call()).await.unwrap();
    }

    DeleteHarness {
        g,
        public,
        public_addr,
        ws_admin,
        ws_admin_addr,
        ws_admin_down,
        ws_activate_failures,
        ws_deactivate_calls,
        node_calls,
        provider_delete_status,
        provider_delete_calls,
        primary,
        other,
        sibling,
        servers,
    }
}

async fn issue_session(
    g: &Gateway,
    wid: Uuid,
    subject: &str,
    cookie_digit: &str,
    session_id: &str,
    token: &str,
) {
    let upstream = Upstream {
        cookie: format!("nexbot_{}", cookie_digit.repeat(64)),
        csrf: "csrf".into(),
        display_name: "Fixture".into(),
        email: None,
        subject: subject.into(),
        expires_at: now() + MONTH * 2,
        is_internal: true,
    };
    let mut tx = g.write(&call()).await.unwrap();
    tx.issue_account_session(
        wid,
        IssueAccountSession {
            issuer: &g.provider.base,
            upstream: &upstream,
            vault: &g.vault,
            session_id,
            token_hash: &hash(token),
            workspace_id: "personal",
            user_id: "local-owner",
            external_identity_id: subject,
            expires_at: now() + MONTH,
            client: Some(AccountClient {
                name: "browser",
                last_seen_at: now(),
                client_instance_hash: None,
            }),
        },
    )
    .await
    .unwrap();
    g.commit_login(tx, &hash(token)).await.unwrap();
}

async fn seed_resource(g: &Gateway, wid: Uuid, kind: &str, value: &str) {
    let mut tx = g.write(&call()).await.unwrap();
    let digest = g.resource_digest(kind, value).unwrap();
    let bytes: Vec<u8> = (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&digest[i..i + 2], 16).unwrap())
        .collect();
    tx.upsert_account_resource_route(wid, kind, &bytes, "owner", now() + MONTH)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn workspace_admin_client_signs_activate_deactivate_list_and_rejects_bad_auth() {
    isolated(|db| async move {
        let h = setup_delete_harness(&db).await;
        // Constructor validation.
        assert!(matches!(
            WorkspaceAdminClient::new("192.0.2.1:9000".parse().unwrap(), key(6), 1),
            Err(CoreError::Invalid)
        ));
        assert!(matches!(
            WorkspaceAdminClient::new("127.0.0.1:0".parse().unwrap(), key(6), 1),
            Err(CoreError::Invalid)
        ));
        assert!(matches!(
            WorkspaceAdminClient::new(h.public_addr, key(6), 0),
            Err(CoreError::Invalid)
        ));

        let listed = h.ws_admin.list(&call()).await.unwrap();
        assert_eq!(listed.len(), 3);
        assert!(listed.iter().all(|s| s.ready && s.epoch == 1));

        // Deactivate is idempotent and only removes the target slot.
        h.ws_admin.deactivate(h.other, &call()).await.unwrap();
        h.ws_admin.deactivate(h.other, &call()).await.unwrap();
        let after = h.ws_admin.list(&call()).await.unwrap();
        assert_eq!(after.len(), 2);
        assert!(after.iter().all(|s| s.wid != h.other));

        // Reactivate restores the slot.
        h.ws_admin.activate(h.other, &call()).await.unwrap();
        assert_eq!(h.ws_admin.list(&call()).await.unwrap().len(), 3);

        // Wrong key and wrong epoch fail closed.
        let wrong_key = WorkspaceAdminClient::new(h.ws_admin_addr, key(7), 1).unwrap();
        assert_eq!(
            wrong_key.deactivate(h.other, &call()).await,
            Err(CoreError::Unauthorized)
        );
        let wrong_epoch = WorkspaceAdminClient::new(h.ws_admin_addr, key(6), 2).unwrap();
        assert_eq!(
            wrong_epoch.deactivate(h.other, &call()).await,
            Err(CoreError::Conflict)
        );
    })
    .await
}

#[tokio::test]
async fn unified_delete_full_closed_loop_isolates_siblings_and_disconnects_ws() {
    isolated(|db| async move {
        let h = setup_delete_harness(&db).await;

        // Open passthrough WS streams BEFORE issuing migrated credentials so they
        // land in PassthroughBackend's stream registry, then verify deletion
        // disconnects only `other`'s browser & device streams.
        let open_ws = |path: &str, header_name: &'static str, header_val: &str| {
            let url = format!("ws://{}{path}", h.public_addr);
            let mut r = url.into_client_request().unwrap();
            r.headers_mut()
                .insert(header_name, header_val.parse().unwrap());
            connect_async(r)
        };
        let (mut other_browser_ws, _) =
            open_ws("/api/cli-agents/stream", "cookie", "nex=other-sess-1")
                .await
                .unwrap();
        let (mut other_device_ws, _) =
            open_ws("/dcp/v1/connect", "authorization", "Bearer dev-other")
                .await
                .unwrap();
        let (mut sibling_device_ws, _) =
            open_ws("/dcp/v1/connect", "authorization", "Bearer dev-sibling")
                .await
                .unwrap();

        issue_session(&h.g, h.primary, "one", "1", "p-1", "primary-tok").await;
        issue_session(&h.g, h.other, "new", "4", "o-1", "other-sess-1").await;
        issue_session(&h.g, h.other, "new", "4", "o-2", "other-sess-2").await;
        issue_session(&h.g, h.sibling, "sibling", "5", "s-1", "sibling-tok").await;

        // Stage a pending refresh receipt for `other-sess-2`.
        let (_, refreshed) = run(
            &h.public,
            req("/api/auth/refresh", "other-sess-2", Some(json!({}))),
            200,
        )
        .await;
        let pending_replacement = refreshed["token"].as_str().unwrap().to_owned();

        // Register resources for `other` and `sibling`.
        seed_resource(&h.g, h.other, "device", "dev-other").await;
        seed_resource(&h.g, h.other, "device_pair", "ABCD-1234").await;
        seed_resource(&h.g, h.other, "ext", "nbext_other").await;
        seed_resource(&h.g, h.sibling, "device", "dev-sibling").await;

        // Subscribe live dictation permits for `other` and `primary`.
        let pool = core_domain::domains::dictation::Permits::default();
        let _other_sub = h.g.subscribe_fixture(&pool, h.other, "o-1", "other-sess-1");
        let _primary_sub = h.g.subscribe_fixture(&pool, h.primary, "p-1", "primary-tok");
        let other_slot = pool.acquire(h.other, "o-1", Uuid::new_v4(), 2).unwrap();
        other_slot.activate().unwrap();
        let primary_slot = pool.acquire(h.primary, "p-1", Uuid::new_v4(), 2).unwrap();
        primary_slot.activate().unwrap();

        // 1. Primary account cannot be deleted (403); neither W nor provider called.
        run(
            &h.public,
            req(
                "/api/account/delete",
                "primary-tok",
                Some(json!({"confirm": "NO"})),
            ),
            400,
        )
        .await;
        let (_, primary_refused) = run(
            &h.public,
            req(
                "/api/account/delete",
                "primary-tok",
                Some(json!({"confirm": "DELETE"})),
            ),
            403,
        )
        .await;
        assert!(primary_refused["error"].as_str().unwrap().contains("主账号"));
        assert_eq!(h.ws_deactivate_calls.load(SeqCst), 0);
        assert_eq!(h.provider_delete_calls.load(SeqCst), 0);

        // 2. Non-primary account full deletion succeeds (202 + clear cookie).
        let (headers, body) = run(
            &h.public,
            req(
                "/api/account/delete",
                "other-sess-1",
                Some(json!({"confirm": "DELETE"})),
            ),
            202,
        )
        .await;
        assert_eq!(body["status"], "deleting");
        let set_cookie = headers["set-cookie"].to_str().unwrap();
        assert!(set_cookie.starts_with("nex=;") && set_cookie.contains("Max-Age=0"));
        assert_eq!(h.ws_deactivate_calls.load(SeqCst), 1);
        assert_eq!(h.provider_delete_calls.load(SeqCst), 1);

        // 3. Multi-W slot for `other` is removed; primary & sibling slots stay ready.
        let slots = h.ws_admin.list(&call()).await.unwrap();
        assert_eq!(slots.len(), 2);
        assert!(slots.iter().any(|s| s.wid == h.primary && s.ready));
        assert!(slots.iter().any(|s| s.wid == h.sibling && s.ready));
        assert!(slots.iter().all(|s| s.wid != h.other));

        // 4. PG state: route disabled, sessions & receipts & resources revoked,
        //    deleted_subjects & feishu_cleanup written, identity_effect recorded.
        let mut read = h.g.read().await.unwrap();
        assert_eq!(
            read.account_route_by_wid(h.other)
                .await
                .unwrap()
                .unwrap()
                .state,
            AccountRouteState::Disabled
        );
        assert_eq!(
            read.account_route_by_wid(h.primary)
                .await
                .unwrap()
                .unwrap()
                .state,
            AccountRouteState::Active
        );
        assert_eq!(
            read.account_route_by_wid(h.sibling)
                .await
                .unwrap()
                .unwrap()
                .state,
            AccountRouteState::Active
        );
        assert!(
            read.account_subject_deleted(&h.g.provider.base, "new")
                .await
                .unwrap()
        );
        assert!(read.revoked_digest(&hash("other-sess-1")).await.unwrap());
        assert!(read.revoked_digest(&hash("other-sess-2")).await.unwrap());
        assert!(
            read.revoked_digest(&hash(&pending_replacement))
                .await
                .unwrap()
        );
        assert!(
            read.refresh_receipt(&hash(&pending_replacement), true)
                .await
                .unwrap()
                .is_none()
        );
        for (kind, value) in [
            ("device", "dev-other"),
            ("device_pair", "ABCD-1234"),
            ("ext", "nbext_other"),
        ] {
            let digest = h.g.resource_digest(kind, value).unwrap();
            assert!(
                read.lookup_account_resource(kind, &digest)
                    .await
                    .unwrap()
                    .is_none(),
                "resource {kind} should be revoked"
            );
        }
        let sibling_dev = h.g.resource_digest("device", "dev-sibling").unwrap();
        assert!(
            read.lookup_account_resource("device", &sibling_dev)
                .await
                .unwrap()
                .is_some()
        );
        drop(read);

        let (del_done, revoked_events, feishu_queued): (i64, i64, bool) = sqlx::query_as(
            "SELECT
               (SELECT count(*) FROM control.identity_effect WHERE kind='delete' AND ref=$1 AND state='done'),
               (SELECT count(*) FROM control.identity_effect WHERE kind='revoked' AND starts_with(id, 'account:'||$1||':')),
               EXISTS(SELECT FROM control.feishu_cleanup WHERE subject='new')",
        )
        .bind(h.other.to_string())
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(del_done, 1);
        assert_eq!(revoked_events, 2);
        assert!(feishu_queued);

        // 5. ProtectionLog blocks `other` wid and all its revoked credentials.
        assert!(h.g.bindings.protection.check(&h.other.to_string()).is_err());
        assert!(h.g.bindings.protection.check(&hash("other-sess-1")).is_err());
        assert!(h.g.bindings.protection.check(&hash("other-sess-2")).is_err());
        assert!(
            h.g.bindings
                .protection
                .check(&hash(&pending_replacement))
                .is_err()
        );
        assert!(
            h.g.bindings
                .protection
                .check(&h.primary.to_string())
                .is_ok()
        );
        assert!(
            h.g.bindings
                .protection
                .check(&h.sibling.to_string())
                .is_ok()
        );

        // 6. All old tokens (cookies & pending refresh replacement) are rejected.
        for tok in ["other-sess-1", "other-sess-2", pending_replacement.as_str()] {
            run(&h.public, req("/api/thing/42", tok, None), 401).await;
        }
        // Re-login attempt for deleted email is rejected (403 Disabled).
        run(
            &h.public,
            req(
                "/api/auth/start",
                "",
                Some(json!({"account": "new@example.org"})),
            ),
            403,
        )
        .await;

        // 7. Live WS & speech for `other` disconnected; `primary` & `sibling` stay alive!
        assert!(other_slot.cancelled.is_cancelled());
        assert!(!primary_slot.cancelled.is_cancelled());
        for ws in [&mut other_browser_ws, &mut other_device_ws] {
            assert!(!matches!(
                tokio::time::timeout(Duration::from_secs(3), ws.next())
                    .await
                    .unwrap(),
                Some(Ok(Message::Text(_)))
            ));
        }
        let ping = Message::Text("still-alive".into());
        sibling_device_ws.send(ping.clone()).await.unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(3), sibling_device_ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
            ping
        );

        // 8. Primary and sibling HTTP routes still work.
        assert_eq!(
            run(&h.public, req("/api/thing/42", "primary-tok", None), 200)
                .await
                .1["wid"],
            json!(h.primary)
        );
        assert_eq!(
            run(&h.public, req("/api/thing/42", "sibling-tok", None), 200)
                .await
                .1["wid"],
            json!(h.sibling)
        );
    })
    .await
}

#[tokio::test]
async fn unified_delete_fails_closed_when_w_deactivate_unavailable_and_retries_cleanly() {
    isolated(|db| async move {
        let h = setup_delete_harness(&db).await;
        issue_session(&h.g, h.other, "new", "4", "o-1", "other-tok").await;

        // Simulate Multi-W admin unavailable.
        h.ws_admin_down.store(true, SeqCst);
        run(
            &h.public,
            req(
                "/api/account/delete",
                "other-tok",
                Some(json!({"confirm": "DELETE"})),
            ),
            503,
        )
        .await;

        // Fail-closed: upstream was NEVER called, no tombstone written, route restored to active.
        assert_eq!(h.ws_deactivate_calls.load(SeqCst), 1);
        assert_eq!(h.provider_delete_calls.load(SeqCst), 0);
        let mut read = h.g.read().await.unwrap();
        assert_eq!(
            read.account_route_by_wid(h.other)
                .await
                .unwrap()
                .unwrap()
                .state,
            AccountRouteState::Active
        );
        assert!(
            !read
                .account_subject_deleted(&h.g.provider.base, "new")
                .await
                .unwrap()
        );
        drop(read);
        let aborted: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.identity_effect
             WHERE kind='delete' AND ref=$1 AND state='failed' AND resolution='not_dispatched')",
        )
        .bind(h.other.to_string())
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(aborted);

        // Bring Multi-W admin back and retry with the SAME cookie -> succeeds cleanly.
        h.ws_admin_down.store(false, SeqCst);
        run(
            &h.public,
            req(
                "/api/account/delete",
                "other-tok",
                Some(json!({"confirm": "DELETE"})),
            ),
            202,
        )
        .await;
        assert_eq!(h.ws_deactivate_calls.load(SeqCst), 2);
        assert_eq!(h.provider_delete_calls.load(SeqCst), 1);
        assert!(
            h.g.read()
                .await
                .unwrap()
                .account_subject_deleted(&h.g.provider.base, "new")
                .await
                .unwrap()
        );
        run(&h.public, req("/api/thing/42", "other-tok", None), 401).await;
    })
    .await
}

struct StaticReceipt(bool);
impl DeletionChecks for StaticReceipt {
    fn lookup<'a>(
        &'a self,
        target: Uuid,
        operation: Uuid,
        _: &'a Call,
    ) -> Pending<'a, Option<DeletionReceipt>> {
        let deleted = self.0;
        Box::pin(async move {
            Ok(Some(DeletionReceipt {
                target,
                operation,
                deleted,
                reference: format!("receipt-{deleted}"),
            }))
        })
    }
}

#[tokio::test]
async fn unified_delete_provider_rejection_restores_and_unknown_reconciles() {
    isolated(|db| async move {
        let h = setup_delete_harness(&db).await;
        issue_session(&h.g, h.other, "new", "4", "o-1", "other-tok").await;
        seed_resource(&h.g, h.other, "device", "dev-other").await;

        // 1. Provider definitively rejects (403 admin_cannot_delete) -> W reactivated, route active.
        h.provider_delete_status.store(403, SeqCst);
        run(
            &h.public,
            req(
                "/api/account/delete",
                "other-tok",
                Some(json!({"confirm": "DELETE"})),
            ),
            403,
        )
        .await;
        assert_eq!(h.provider_delete_calls.load(SeqCst), 1);
        assert_eq!(
            run(&h.public, req("/api/thing/42", "other-tok", None), 200)
                .await
                .1["wid"],
            json!(h.other)
        );
        assert!(
            !h.g.read()
                .await
                .unwrap()
                .account_subject_deleted(&h.g.provider.base, "new")
                .await
                .unwrap()
        );

        // 2. Provider returns 503 (uncertain outcome) -> enters `unknown` reconciliation,
        //    route stays `draining` (503), W stays deactivated, never resends.
        h.provider_delete_status.store(503, SeqCst);
        run(
            &h.public,
            req(
                "/api/account/delete",
                "other-tok",
                Some(json!({"confirm": "DELETE"})),
            ),
            503,
        )
        .await;
        assert_eq!(h.provider_delete_calls.load(SeqCst), 2);
        // Subsequent request is blocked while draining (503) and does NOT resend provider.delete.
        run(
            &h.public,
            req(
                "/api/account/delete",
                "other-tok",
                Some(json!({"confirm": "DELETE"})),
            ),
            503,
        )
        .await;
        assert_eq!(h.provider_delete_calls.load(SeqCst), 2);
        assert!(
            h.ws_admin
                .list(&call())
                .await
                .unwrap()
                .iter()
                .all(|s| s.wid != h.other)
        );

        // Reconcile NOT deleted -> W reactivated, account active again.
        h.g.check_deletion(&StaticReceipt(false), &call())
            .await
            .unwrap();
        assert_eq!(
            run(&h.public, req("/api/thing/42", "other-tok", None), 200)
                .await
                .1["wid"],
            json!(h.other)
        );

        // 3. Another unknown 503 -> reconcile DELETED -> tombstoned, disabled, revoked!
        run(
            &h.public,
            req(
                "/api/account/delete",
                "other-tok",
                Some(json!({"confirm": "DELETE"})),
            ),
            503,
        )
        .await;
        assert_eq!(h.provider_delete_calls.load(SeqCst), 3);
        h.g.check_deletion(&StaticReceipt(true), &call())
            .await
            .unwrap();

        let mut read = h.g.read().await.unwrap();
        assert_eq!(
            read.account_route_by_wid(h.other)
                .await
                .unwrap()
                .unwrap()
                .state,
            AccountRouteState::Disabled
        );
        assert!(
            read.account_subject_deleted(&h.g.provider.base, "new")
                .await
                .unwrap()
        );
        let dev_digest = h.g.resource_digest("device", "dev-other").unwrap();
        assert!(
            read.lookup_account_resource("device", &dev_digest)
                .await
                .unwrap()
                .is_none()
        );
        drop(read);
        assert!(h.g.bindings.protection.check(&h.other.to_string()).is_err());
        run(&h.public, req("/api/thing/42", "other-tok", None), 401).await;
    })
    .await
}

#[tokio::test]
async fn unified_delete_rejected_retries_w_activation_via_maintenance_until_active() {
    isolated(|db| async move {
        let h = setup_delete_harness(&db).await;
        issue_session(&h.g, h.other, "new", "4", "o-1", "other-tok").await;

        // Provider rejects (403) while W's old PG lease temporarily rejects
        // the first two `activate` attempts (immediate + 1st maintenance tick).
        h.provider_delete_status.store(403, SeqCst);
        h.ws_activate_failures.store(2, SeqCst);
        run(
            &h.public,
            req(
                "/api/account/delete",
                "other-tok",
                Some(json!({"confirm": "DELETE"})),
            ),
            403,
        )
        .await;

        // Account stays safely draining with a durable `account_restore` effect.
        assert_eq!(
            h.g.read()
                .await
                .unwrap()
                .account_route_by_wid(h.other)
                .await
                .unwrap()
                .unwrap()
                .state,
            AccountRouteState::Draining
        );
        let ready: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.identity_effect
             WHERE kind='account_restore' AND ref=$1 AND state='ready')",
        )
        .bind(h.other.to_string())
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(ready);

        // 1st maintenance retry still sees old lease (503) -> stays `ready` & `draining`.
        assert!(h.g.process_account_restore(&call()).await.is_err());
        assert_eq!(
            h.g.read()
                .await
                .unwrap()
                .account_route_by_wid(h.other)
                .await
                .unwrap()
                .unwrap()
                .state,
            AccountRouteState::Draining
        );

        // Advance `due_ms` to simulate backoff elapsing -> 2nd maintenance retry succeeds.
        let fence = h.g.ctx.claim(&h.g.store, &call()).await.unwrap();
        db.seed(
            &h.g.store,
            &h.g.ctx,
            &fence,
            "UPDATE control.identity_effect SET due_ms=0 WHERE kind='account_restore'",
        )
        .await;
        assert_eq!(h.g.process_account_restore(&call()).await.unwrap(), true);
        assert_eq!(h.g.process_account_restore(&call()).await.unwrap(), false);

        // Route restored to `active`, W slot ready again, session works!
        assert_eq!(
            h.g.read()
                .await
                .unwrap()
                .account_route_by_wid(h.other)
                .await
                .unwrap()
                .unwrap()
                .state,
            AccountRouteState::Active
        );
        let restored: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.identity_effect
             WHERE kind='account_restore' AND ref=$1 AND state='done' AND resolution='restored')",
        )
        .bind(h.other.to_string())
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(restored);
        assert!(
            h.ws_admin
                .list(&call())
                .await
                .unwrap()
                .iter()
                .any(|s| s.wid == h.other && s.ready)
        );
        assert_eq!(
            run(&h.public, req("/api/thing/42", "other-tok", None), 200)
                .await
                .1["wid"],
            json!(h.other)
        );
    })
    .await
}

#[tokio::test]
async fn unified_delete_revoked_resources_never_passthrough_to_node() {
    isolated(|db| async move {
        let h = setup_delete_harness(&db).await;
        issue_session(&h.g, h.other, "new", "4", "o-1", "other-tok").await;
        let monitor = Uuid::new_v4().to_string();
        let scan = "0123456789abcdefABCDEF";
        seed_resource(&h.g, h.other, "device", "dev-other").await;
        seed_resource(&h.g, h.other, "device_pair", "ABCD-5678").await;
        seed_resource(&h.g, h.other, "ext", "nbext_other").await;
        seed_resource(&h.g, h.other, "signal", "nbsig_other").await;
        seed_resource(&h.g, h.other, "feishu_scan", scan).await;
        seed_resource(&h.g, h.other, "github", &monitor).await;

        run(
            &h.public,
            req(
                "/api/account/delete",
                "other-tok",
                Some(json!({"confirm": "DELETE"})),
            ),
            202,
        )
        .await;
        h.node_calls.store(0, SeqCst);

        // Every revoked resource of the deleted account must be rejected locally
        // at G and must NEVER fall through to passthrough Node.
        let device_req = |uri: &str, token: &str| {
            let mut r = req(uri, "", None);
            r.headers_mut().remove(header::COOKIE);
            r.headers_mut().insert(
                header::AUTHORIZATION,
                format!("Bearer {token}").parse().unwrap(),
            );
            r
        };
        run(
            &h.public,
            device_req("/api/devices/hold-status", "dev-other"),
            401,
        )
        .await;
        run(&h.public, device_req("/dcp/v1/connect", "dev-other"), 401).await;
        run(
            &h.public,
            device_req("/api/ext/v1/messages", "nbext_other"),
            401,
        )
        .await;
        let mut sig_req = req("/api/ext/v1/signal", "", None);
        sig_req.headers_mut().remove(header::COOKIE);
        sig_req
            .headers_mut()
            .insert("x-nexbot-signal-key", "nbsig_other".parse().unwrap());
        run(&h.public, sig_req, 401).await;
        let mut scan_req = req(&format!("/feishu/s/{scan}"), "", None);
        scan_req.headers_mut().remove(header::COOKIE);
        run(&h.public, scan_req, 410).await;
        run(
            &h.public,
            req(&format!("/hooks/github/{monitor}"), "", Some(json!({}))),
            404,
        )
        .await;
        run(
            &h.public,
            req("/api/devices/claim", "", Some(json!({"code": "ABCD-5678"}))),
            404,
        )
        .await;
        assert_eq!(h.node_calls.load(SeqCst), 0);

        // Unmigrated device credential still relays to passthrough Node as before.
        let (_, relayed) = run(
            &h.public,
            device_req("/api/devices/hold-status", "never-migrated-dev"),
            200,
        )
        .await;
        assert_eq!(relayed["node"], true);
        assert_eq!(h.node_calls.load(SeqCst), 1);
    })
    .await
}

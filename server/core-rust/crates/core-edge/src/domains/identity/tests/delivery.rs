use super::*;
use core_domain::domains::{connectors::RouteChange, devices::Identity};
use core_service::domains::identity::{DeviceIdentity, Publisher};
use std::{sync::atomic::AtomicBool, time::Duration};

#[derive(Default)]
struct Receiver {
    offline: AtomicBool,
    calls: AtomicUsize,
    received: Mutex<Vec<String>>,
}
impl Receiver {
    async fn accept(&self, reference: &str) -> Result<()> {
        self.calls.fetch_add(1, SeqCst);
        if self.offline.load(SeqCst) {
            return Err(CoreError::Busy);
        }
        if reference == "invalid" {
            return Err(CoreError::InputMismatch);
        }
        self.received.lock().await.push(reference.into());
        Ok(())
    }
}
impl IdentityChanges for Receiver {
    fn deliver<'a>(&'a self, change: &'a Change, _: &'a Call) -> Pending<'a, ()> {
        Box::pin(self.accept(&change.reference))
    }
}
impl CallbackSink for Receiver {
    fn publish<'a>(
        &'a self,
        _: Uuid,
        _: u64,
        route: &'a CallbackRoute,
        _: &'a Call,
    ) -> Pending<'a, ()> {
        Box::pin(self.accept(&route.principal))
    }
}

pub(super) async fn edge_tick(f: &Fixture, recover: bool) {
    edge_tick_with_stop(f, recover, CancellationToken::new()).await;
}

async fn edge_tick_with_stop(f: &Fixture, recover: bool, stop: CancellationToken) {
    use http::jobs::{Phase, Run};
    let run = Run {
        state: f.g.clone().install(stop.clone()).0,
        context: f.g.ctx.clone(),
        fence: f.g.ctx.claim(&f.g.store, &call()).await.unwrap(),
        stop,
        phase: if recover { Phase::Recover } else { Phase::Tick },
    };
    (JOBS[0].run)(run).await.unwrap();
}

mod grants;
mod revocation;
mod shutdown;

async fn workspace_tick(
    f: &Fixture,
    ctx: &WorkspaceContext,
    sink: Arc<dyn CallbackSink>,
    recover: bool,
) {
    use wh::jobs::{Phase, Run};
    let stop = CancellationToken::new();
    let state = wh::AppState::new(
        stop.clone(),
        wh::Config {
            core_id: "primary".into(),
            now: std::time::SystemTime::now,
        },
        f.auth.store.clone(),
        f.auth.clone(),
    )
    .with_service(Publisher(sink));
    let run = Run {
        state,
        context: ctx.clone(),
        fence: ctx.claim(&f.auth.store, &call()).await.unwrap(),
        stop,
        phase: if recover { Phase::Recover } else { Phase::Tick },
    };
    (core_service::domains::identity::JOBS[0].run)(run)
        .await
        .unwrap();
}

#[tokio::test]
async fn outage_beyond_all_backoffs_drains_each_peer_in_original_order() {
    isolated(|db| async move {
        let w = Arc::new(Receiver::default());
        let n = Arc::new(Receiver::default());
        let callbacks = Arc::new(Receiver::default());
        let peer = n.clone();
        let node = Router::new().route(
            "/internal/legacy/logout",
            post(move |h: HeaderMap| {
                let peer = peer.clone();
                async move {
                    let proof = Proof::decode(
                        h[ENVELOPE].to_str().unwrap(),
                        h[SIGNATURE].to_str().unwrap(),
                    )
                    .unwrap();
                    let env: core_wire::internal::RouteEnvelope =
                        serde_json::from_slice(proof.signed().raw).unwrap();
                    peer.accept(env.session_id.as_deref().unwrap())
                        .await
                        .map(|_| Json(json!({"ok":true})))
                        .map_err(|_| axum::http::StatusCode::SERVICE_UNAVAILABLE)
                }
            }),
        );
        let f = fixture_with_receivers(&db, w.clone(), Some(node)).await;
        let legacy = *f.g.network.legacy.iter().next().unwrap();
        let ctx = core_store::test_support::workspace(f.auth.wid, 1).0;
        let fence = ctx.claim(&db.other, &call()).await.unwrap();
        let mut tx = f.g.write(&call()).await.unwrap();
        let mut directory = db.other.write(&ctx, &fence).await.unwrap();
        let order = ["z", "a", "m"];
        for id in order {
            tx.queue_identity("profile", id).await.unwrap();
            tx.queue_identity("legacy_logout", &json!([legacy, id, 1]).to_string())
                .await
                .unwrap();
            directory
                .queue_callback(RouteChange::Monitor(id, true))
                .await
                .unwrap();
        }
        tx.queue_identity("isolate", &legacy.to_string())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        directory.commit().await.unwrap();
        for peer in [&w, &n, &callbacks] {
            peer.offline.store(true, SeqCst);
        }
        // Cross all ten old deadlines without waiting 17 minutes. A clock
        // jump advances Tokio timers only. Verify the persisted wall-clock
        // deadlines remain zero as well, without clearing any queue state.
        for round in 0..12 {
            edge_tick(&f, round == 0).await;
            workspace_tick(&f, &ctx, callbacks.clone(), round == 0).await;
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(1 << round)).await;
            tokio::time::resume();
        }
        for peer in [&w, &n, &callbacks] {
            assert_eq!(peer.calls.load(SeqCst), 12);
            assert!(peer.received.lock().await.is_empty());
            peer.offline.store(false, SeqCst);
        }
        let n_ready: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM control.identity_effect
            WHERE state='ready' AND NOT paused AND attempts=0 AND due_ms=0",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(n_ready, 6);
        let done: String =
            sqlx::query_scalar("SELECT state FROM control.identity_effect WHERE kind='isolate'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(done, "done");
        let n_pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.identity_callbacks
            WHERE pending AND failures=0 AND due_ms=0",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(n_pending, 3);
        edge_tick(&f, false).await;
        workspace_tick(&f, &ctx, callbacks.clone(), false).await;
        assert_eq!(*w.received.lock().await, order);
        assert_eq!(*n.received.lock().await, order);
        assert_eq!(
            *callbacks.received.lock().await,
            order.map(|id| format!("github.hook:{id}"))
        );
        let remaining: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM control.identity_effect WHERE state<>'done')
            OR EXISTS(SELECT FROM app.identity_callbacks WHERE pending)",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(!remaining);
    })
    .await
}

#[tokio::test]
async fn deleted_isolated_offline_and_paused_legacy_queues_do_not_block_other_workspaces() {
    use axum::http::StatusCode;
    let run = |db: Database| async move {
        let receiver = Arc::new(Receiver::default());
        receiver.offline.store(true, SeqCst);
        let peer = receiver.clone();
        let node = Router::new().fallback(
            move |uri: axum::http::Uri, h: HeaderMap, Json(data): Json<Value>| {
                let peer = peer.clone();
                async move {
                    let proof = Proof::decode(
                        h[ENVELOPE].to_str().unwrap(),
                        h[SIGNATURE].to_str().unwrap(),
                    )
                    .unwrap();
                    let env: core_wire::internal::RouteEnvelope =
                        serde_json::from_slice(proof.signed().raw).unwrap();
                    let id = env.session_id.unwrap_or_else(|| "hold".into());
                    if id == "offline" && peer.offline.load(SeqCst) {
                        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
                    }
                    if id == "rejected" {
                        return (
                            StatusCode::UNPROCESSABLE_ENTITY,
                            Json(json!({"rejected":env.request_id,"reason":"invalid"})),
                        );
                    }
                    peer.received.lock().await.push(id);
                    if uri.path() == "/internal/legacy/quarantine" && data["hold"] == true {
                        (
                            StatusCode::OK,
                            Json(signed_quarantine_hold(
                                &h,
                                data["deletionId"].as_str().unwrap(),
                            )),
                        )
                    } else {
                        (StatusCode::OK, Json(json!({"ok":true})))
                    }
                }
            },
        );
        let f = fixture_with_receivers(&db, Arc::new(Dependencies), Some(node)).await;
        let held = *f.g.network.legacy.iter().next().unwrap();
        let [offline, deleted, paused, healthy, stuck] = std::array::from_fn(|_| Uuid::new_v4());
        f.g.network
            .enrolled
            .write()
            .unwrap()
            .extend([offline, deleted, paused, healthy, stuck]);
        let deletion = Uuid::new_v4();
        let mut tx = f.g.write(&call()).await.unwrap();
        for (target, id, state) in [
            (held, deletion, "unknown"),
            (deleted, Uuid::new_v4(), "done"),
            (stuck, Uuid::new_v4(), "unknown"),
        ] {
            tx.start_identity_effect(&id.to_string(), "delete", &target.to_string())
                .await
                .unwrap();
            tx.finish_identity_effect(&id.to_string(), state)
                .await
                .unwrap();
        }
        for (target, id) in [
            (deleted, "deleted"),
            (held, "held"),
            (offline, "offline"),
            (offline, "after-offline"),
            (paused, "rejected"),
            (paused, "after-rejection"),
            (stuck, "stuck"),
            (healthy, "b1"),
            (healthy, "b2"),
        ] {
            tx.queue_identity("legacy_logout", &json!([target, id, 1]).to_string())
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        db.seed(
            &f.g.store,
            &f.g.ctx,
            &fence,
            "UPDATE control.identity_effect SET attempts=9,rejection='invalid'
            WHERE kind='legacy_logout' AND ref LIKE '%rejected%'",
        )
        .await;
        db.seed(
            &f.g.store,
            &f.g.ctx,
            &fence,
            "UPDATE control.identity_effect SET attempts=10,rejection='invalid',paused=true
            WHERE kind='legacy_logout' AND ref LIKE '%stuck%'",
        )
        .await;
        edge_tick(&f, false).await;
        // Both uncertain deletions reach the backend, although an older logout
        // for the same workspace is waiting for them or was paused for good.
        assert_eq!(
            *receiver.received.lock().await,
            ["b1", "b2", "hold", "hold"]
        );
        let retired: String = sqlx::query_scalar(
            "SELECT resolution FROM control.identity_effect WHERE legacy_target=$1",
        )
        .bind(deleted)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(retired, "target_deleted");
        let head:bool=sqlx::query_scalar("SELECT paused FROM control.identity_effect WHERE legacy_target=$1 ORDER BY queue_no LIMIT 1")
            .bind(paused).fetch_one(&db.admin).await.unwrap();
        assert!(head);
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.release_isolation(deletion, held, "fixture")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        receiver.offline.store(false, SeqCst);
        edge_tick(&f, true).await;
        assert_eq!(
            *receiver.received.lock().await,
            [
                "b1",
                "b2",
                "hold",
                "hold",
                "held",
                "offline",
                "after-offline"
            ]
        );
    };
    isolated(run).await
}

#[tokio::test]
async fn signed_refusals_pause_only_the_rejected_items_and_survive_recovery() {
    isolated(|db| async move {
        let receiver = Arc::new(Receiver::default());
        let f = fixture_with_receivers(&db, receiver.clone(), None).await;
        let ctx = core_store::test_support::workspace(f.auth.wid, 1).0;
        let fence = ctx.claim(&db.other, &call()).await.unwrap();
        let edge = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        let mut tx = f.g.write(&call()).await.unwrap();
        let mut directory = db.other.write(&ctx, &fence).await.unwrap();
        for id in ["invalid", "healthy"] {
            tx.queue_identity("profile", id).await.unwrap();
            directory
                .queue_callback(RouteChange::Monitor(id, true))
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        directory.commit().await.unwrap();
        let corrupt = "UPDATE app.identity_callbacks SET principal='invalid'
            WHERE principal='github.hook:invalid'";
        db.seed(&db.other, &ctx, &fence, corrupt).await;
        for round in 0..11 {
            // Only move the rejection deadlines. The last tick simulates
            // restarting both senders, which must preserve classified pauses.
            db.seed(
                &f.g.store,
                &f.g.ctx,
                &edge,
                "UPDATE control.identity_effect SET due_ms=0",
            )
            .await;
            db.seed(
                &db.other,
                &ctx,
                &fence,
                "UPDATE app.identity_callbacks SET due_ms=0",
            )
            .await;
            edge_tick(&f, round == 10).await;
            workspace_tick(&f, &ctx, f.auth.clone(), round == 10).await;
        }
        assert_eq!(receiver.calls.load(SeqCst), 11);
        assert_eq!(*receiver.received.lock().await, ["healthy"]);
        assert!(
            f.g.lookup_resource("github", &hash("healthy"))
                .await
                .is_ok()
        );
        let reasons = "SELECT e.rejection,c.rejection
            FROM control.identity_effect e CROSS JOIN app.identity_callbacks c
            WHERE e.paused AND e.attempts=10 AND c.pending AND c.failures=10";
        let paused: (String, String) = sqlx::query_as(reasons).fetch_one(&db.admin).await.unwrap();
        assert_eq!(paused, ("mismatch".into(), "invalid".into()));
        // Old, unclassified pauses were charged even on downtime.
        db.seed(
            &f.g.store,
            &f.g.ctx,
            &edge,
            "UPDATE control.identity_effect SET rejection=NULL,ref='recovered' WHERE paused",
        )
        .await;
        let old = "UPDATE app.identity_callbacks SET rejection=NULL,
            principal='github.hook:invalid' WHERE pending";
        db.seed(&db.other, &ctx, &fence, old).await;
        edge_tick(&f, true).await;
        workspace_tick(&f, &ctx, f.auth.clone(), true).await;
        assert_eq!(*receiver.received.lock().await, ["healthy", "recovered"]);
        assert!(
            f.g.lookup_resource("github", &hash("invalid"))
                .await
                .is_ok()
        );
    })
    .await
}

#[tokio::test]
async fn stale_workspace_projection_never_authorizes_an_undelivered_revocation() {
    use wh::RequestAuth;
    isolated(|db| async move {
        let receiver = Arc::new(Receiver::default());
        let f = fixture_with_receivers(&db, receiver.clone(), None).await;
        let signed = || {
            let path = "/api/thing/42";
            let env = envelope(
                f.g.network.main(),
                1,
                Uuid::new_v4(),
                Some(&Session {
                    id: "s".into(),
                    version: 9,
                }),
                "GET /api/thing/{id}".into(),
                path,
            )
            .unwrap();
            let (body, sig) = key(1).sign(&env).unwrap().encode();
            HttpRequest::get(path)
                .header(ENVELOPE, body)
                .header(SIGNATURE, sig)
                .body(Body::empty())
                .unwrap()
        };
        let (parts, _) = signed().into_parts();
        let ctx = f
            .auth
            .authorize(
                core_wire::public::RouteId("/api/thing/{id}"),
                &parts,
                &call(),
            )
            .await
            .unwrap();
        let devices = DeviceIdentity {
            auth: f.auth.clone(),
            local_node: false,
            platform: None,
        };
        assert!(devices.phone_active(&ctx, "s", &call()).await.unwrap());
        let in_flight = signed();
        receiver.offline.store(true, SeqCst);
        run(
            &f.public,
            req("/api/auth/logout", "synthetic", Some(json!({}))),
            200,
        )
        .await;
        edge_tick(&f, false).await;
        assert_eq!(receiver.calls.load(SeqCst), 1);
        assert!(receiver.received.lock().await.is_empty());
        assert_eq!(
            db.other
                .read(&ctx)
                .await
                .unwrap()
                .projected_version("s")
                .await
                .unwrap(),
            Some(9)
        );
        // Both the unconsumed proof and a late operation on an already
        // admitted stream must revalidate at G, regardless of the projection.
        run(&f.workspace, in_flight, 401).await;
        assert_eq!(
            f.auth.recheck(&ctx, &call()).await,
            Err(CoreError::Unauthorized)
        );
        assert_eq!(
            f.auth
                .recheck_request(&ctx, "GET", "/api/thing/42", &call())
                .await,
            Err(CoreError::Unauthorized)
        );
        assert!(!devices.phone_active(&ctx, "s", &call()).await.unwrap());
        receiver.offline.store(false, SeqCst);
        edge_tick(&f, false).await;
        assert_eq!(*receiver.received.lock().await, ["s"]);
    })
    .await
}

#[tokio::test]
async fn handshake_is_bound_to_signed_request_and_live_session_generation() {
    use core_wire::{domains::dictation::PATH, public::RouteId};
    use wh::RequestAuth;
    isolated(|db| async move {
        let f = fixture(&db).await;
        let admit = async |version: u64| {
            let env = envelope(
                f.g.network.main(), 1, Uuid::new_v4(),
                Some(&Session { id: "s".into(), version }),
                format!("GET {PATH}"), PATH,
            ).unwrap();
            let (body, sig) = key(1).sign(&env).unwrap().encode();
            let (parts, _) = HttpRequest::get(PATH)
                .header(ENVELOPE, body)
                .header(SIGNATURE, sig)
                .body(Body::empty())
                .unwrap()
                .into_parts();
            f.auth.authorize(RouteId(PATH), &parts, &call()).await.unwrap()
        };
        let ctx = admit(9).await;
        assert!(f.auth.recheck_request(&ctx, "GET", PATH, &call()).await.unwrap() > now());
        for (method, path) in [("POST", PATH), ("GET", "/api/events"), ("GET", "/api/dictation/stream?x=1")] {
            assert_eq!(f.auth.recheck_request(&ctx, method, path, &call()).await, Err(CoreError::Forbidden));
        }
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        db.seed(&f.g.store, &f.g.ctx, &fence, "UPDATE control.user_sessions SET version=10 WHERE wid=app.current_wid() AND id='s'").await;
        assert_eq!(f.auth.recheck_request(&ctx, "GET", PATH, &call()).await, Err(CoreError::Busy));
        let rotated = admit(10).await;
        assert!(f.auth.recheck_request(&rotated, "GET", PATH, &call()).await.is_ok());
        db.seed(&f.g.store, &f.g.ctx, &fence, "UPDATE control.user_sessions SET expires_at=created_at+1 WHERE wid=app.current_wid() AND id='s'").await;
        assert_eq!(f.auth.recheck_request(&rotated, "GET", PATH, &call()).await, Err(CoreError::Unauthorized));
    }).await;
}

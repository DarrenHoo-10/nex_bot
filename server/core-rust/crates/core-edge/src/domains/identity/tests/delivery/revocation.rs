use super::*;
use core_domain::domains::{
    connectors::{Config, Delivery, SessionCheck},
    vault::VaultKey,
};
use core_service::domains::identity::{SessionCloser, WorkspaceChanges};
use core_store::domains::connectors::Services;
use std::sync::OnceLock;

impl ConnectorEvents for Dependencies {
    fn deliver<'a>(&'a self, _: &'a mut PgWrite, _: Delivery<'a>) -> Pending<'a, Option<String>> {
        Box::pin(async { Err(CoreError::Invalid) })
    }
    fn audit<'a>(&'a self, _: &'a mut PgWrite, _: &'static str, _: &'a str) -> Pending<'a, ()> {
        Box::pin(async { Err(CoreError::Invalid) })
    }
    fn finance_test<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: i64) -> Pending<'a, Value> {
        Box::pin(async { Err(CoreError::Invalid) })
    }
}
impl SessionCloser for Dependencies {
    fn close_session(&self, id: &str) {
        assert_eq!(id, "s");
    }
}

#[derive(Default)]
struct Projector {
    changes: OnceLock<WorkspaceChanges>,
    offline: AtomicBool,
    reject: AtomicBool,
}
impl IdentityChanges for Projector {
    fn deliver<'a>(&'a self, change: &'a Change, call: &'a Call) -> Pending<'a, ()> {
        Box::pin(async move {
            if self.offline.load(SeqCst) {
                return Err(CoreError::Busy);
            }
            if self.reject.load(SeqCst) {
                return Err(CoreError::InputMismatch);
            }
            self.changes.get().unwrap().deliver(change, call).await
        })
    }
}

async fn prepare(
    db: &Database,
    f: &Fixture,
    receiver: &Projector,
) -> (WorkspaceContext, Arc<ConnectorLinks<Dependencies>>) {
    let wid = f.auth.wid;
    run(&f.public, req("/api/thing/42", "synthetic", None), 200).await;
    let ctx = job_context(wid, 1, &call()).await.unwrap();
    let links = Arc::new(ConnectorLinks {
        auth: f.auth.clone(),
        events: Dependencies,
    });
    assert!(
        receiver
            .changes
            .set(WorkspaceChanges {
                store: db.other.clone(),
                context: ctx.clone(),
                devices: Arc::new(Dependencies),
                connectors: links.clone(),
                downstream: Arc::new(Dependencies)
            })
            .is_ok()
    );
    let fence = ctx.claim(&db.other, &call()).await.unwrap();
    db.seed(&db.other,&ctx,&fence,&format!("INSERT INTO app.connector_oauth(wid,id,session_id,session_version,provider,state_hash,redirect,expires_at,status)
        VALUES(app.current_wid(),'pending','s',9,'gmail','{}','',{},'pending')",hash("callback-state"),now()+MONTH)).await;
    let mut tx = db.other.write(&ctx, &fence).await.unwrap();
    assert!(links.session(&mut tx, "s", 9).await.unwrap());
    tx.commit().await.unwrap();
    (ctx, links)
}

#[tokio::test]
async fn connector_projection_reads_use_a_snapshot_and_writes_hold_the_session_row() {
    async fn scenario(db: Database) {
        let receiver = Arc::new(Projector::default());
        let f = fixture_with_receivers(&db, receiver.clone(), None).await;
        let (ctx, links) = prepare(&db, &f, &receiver).await;
        let fence = ctx.claim(&db.other, &call()).await.unwrap();
        let lock = "SELECT id FROM app.user_sessions WHERE wid=$1 AND id='s' FOR UPDATE NOWAIT";
        let mut other = db.admin.begin().await.unwrap();
        sqlx::query(lock)
            .bind(ctx.wid())
            .fetch_one(&mut *other)
            .await
            .unwrap();
        let mut snapshot = db.other.read(&ctx).await.unwrap();
        assert!(links.session(&mut snapshot, "s", 9).await.unwrap());
        assert!(!links.session(&mut snapshot, "s", 8).await.unwrap());
        drop(snapshot);
        other.rollback().await.unwrap();

        let mut write = db.other.write(&ctx, &fence).await.unwrap();
        assert!(links.session(&mut write, "s", 9).await.unwrap());
        assert!(!links.session(&mut write, "s", 8).await.unwrap());
        let conflict = sqlx::query(lock)
            .bind(ctx.wid())
            .fetch_one(&db.admin)
            .await
            .unwrap_err();
        assert_eq!(
            conflict.as_database_error().unwrap().code().as_deref(),
            Some("55P03")
        );
        write.commit().await.unwrap();
        sqlx::query(lock)
            .bind(ctx.wid())
            .fetch_one(&db.admin)
            .await
            .unwrap();
    }
    isolated(scenario).await
}

#[tokio::test]
async fn extended_outage_delivers_revocation_hold_logout_and_disabled_callback() {
    async fn scenario(db: Database) {
        let receiver = Arc::new(Projector::default());
        let node = Arc::new(Receiver::default());
        let peer = node.clone();
        let router = Router::new().fallback(
            move |uri: axum::http::Uri, h: HeaderMap, Json(data): Json<Value>| {
                let peer = peer.clone();
                async move {
                    let path = uri.path();
                    peer.accept(path)
                        .await
                        .map(|_| {
                            if path == "/internal/legacy/quarantine" && data["hold"] == true {
                                Json(signed_quarantine_hold(
                                    &h,
                                    data["deletionId"].as_str().unwrap(),
                                ))
                            } else {
                                Json(json!({"ok":true}))
                            }
                        })
                        .map_err(|_| axum::http::StatusCode::SERVICE_UNAVAILABLE)
                }
            },
        );
        let f = fixture_with_receivers(&db, receiver.clone(), Some(router)).await;
        let (ctx, _) = prepare(&db, &f, &receiver).await;
        let fence = ctx.claim(&db.other, &call()).await.unwrap();
        let mut tx = db.other.write(&ctx, &fence).await.unwrap();
        tx.queue_callback(RouteChange::Monitor("fixture", true))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        workspace_tick(&f, &ctx, f.auth.clone(), false).await;
        assert!(
            f.g.lookup_resource("github", &hash("fixture"))
                .await
                .is_ok()
        );
        let mut tx = db.other.write(&ctx, &fence).await.unwrap();
        tx.queue_callback(RouteChange::Monitor("fixture", false))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let target = *f.g.network.legacy.iter().next().unwrap();
        let second = Uuid::new_v4();
        f.g.network.enrolled.write().unwrap().insert(second);
        let deletion = Uuid::new_v4().to_string();
        let mut tx = f.g.write(&call()).await.unwrap();
        tx.start_identity_effect(&deletion, "delete", &target.to_string())
            .await
            .unwrap();
        tx.finish_identity_effect(&deletion, "unknown")
            .await
            .unwrap();
        tx.queue_identity("legacy_logout", &json!([second, "old", 1]).to_string())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        shutdown::logout(&f).await;
        let callbacks = Arc::new(Receiver::default());
        receiver.offline.store(true, SeqCst);
        node.offline.store(true, SeqCst);
        callbacks.offline.store(true, SeqCst);
        for round in 0..12 {
            edge_tick(&f, round == 0).await;
            workspace_tick(&f, &ctx, callbacks.clone(), round == 0).await;
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(1 << round)).await;
            tokio::time::resume();
        }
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
        receiver.offline.store(false, SeqCst);
        node.offline.store(false, SeqCst);
        edge_tick(&f, false).await;
        workspace_tick(&f, &ctx, f.auth.clone(), false).await;
        assert_eq!(
            db.other
                .read(&ctx)
                .await
                .unwrap()
                .projected_version("s")
                .await
                .unwrap(),
            None
        );
        let status: String =
            sqlx::query_scalar("SELECT status FROM app.connector_oauth WHERE id='pending'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(status, "cancelled");
        assert!(
            f.g.lookup_resource("github", &hash("fixture"))
                .await
                .is_err()
        );
        assert_eq!(
            *node.received.lock().await,
            ["/internal/legacy/logout", "/internal/legacy/quarantine"]
        );
        let done:i64=sqlx::query_scalar("SELECT count(*) FROM control.identity_effect WHERE kind IN ('legacy_logout','legacy_hold','revoked') AND state='done'").fetch_one(&db.admin).await.unwrap();
        assert_eq!(done, 3);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn five_minute_callback_tolerates_slow_g_without_blocking_workspace_writes() {
    use std::time::Duration;
    async fn scenario(db: Database) {
        let receiver = Arc::new(Projector::default());
        let f = fixture_with_receivers(&db, receiver.clone(), None).await;
        let (ctx, links) = prepare(&db, &f, &receiver).await;
        let cb = auth::local(
            ctx.wid(),
            1,
            Uuid::new_v4(),
            Principal::Callback("oauth.gmail".into()),
            None,
            Default::default(),
            &call(),
        )
        .await
        .unwrap();
        let fence = cb.claim(&db.other, &call()).await.unwrap();
        let key = VaultKey::from_root(&[9; 32], None).unwrap();
        let svc = Services {
            port: links.as_ref(),
            key: &key,
            config: &Config {
                origin: "https://example.org".into(),
                google: None,
                github: None,
                allow_private: false,
            },
        };
        // Five minutes into the ten-minute authorization window, the
        // one-minute G status cache must go back to the identity service.
        db.seed(
            &db.other,
            &ctx,
            &fence,
            &format!(
                "UPDATE app.connector_oauth SET expires_at={},verifier='{}' WHERE id='pending'",
                now() + 300_000,
                key.encrypt("test-verifier").unwrap()
            ),
        )
        .await;
        f.g.checked.lock().await.insert(
            "s".into(),
            (
                9,
                now() - 300_000,
                std::time::Instant::now() - Duration::from_secs(300),
            ),
        );
        f.counts.slow_status.store(true, SeqCst);
        let query = [
            ("state".into(), "callback-state".into()),
            ("code".into(), "test".into()),
        ];
        let confirm = async {
            let mut check = db
                .other
                .read(&cb)
                .await
                .unwrap()
                .connector_callback_session("gmail", &query)
                .await
                .unwrap();
            check.recheck(&cb, svc.port).await.unwrap();
            let mut tx = db.other.write(&cb, &fence).await.unwrap();
            let ticket = tx
                .connector_callback(&svc, &check, "gmail", &query)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            assert!(ticket.is_some());
        };
        let other = async {
            tokio::time::timeout(Duration::from_secs(3), f.counts.slow_started.notified())
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(1), async {
                let mut tx = db.other.write(&ctx, &fence).await.unwrap();
                tx.lock_workflow().await.unwrap();
                tx.queue_callback(core_domain::domains::connectors::RouteChange::Monitor(
                    "parallel", true,
                ))
                .await
                .unwrap();
                tx.commit().await.unwrap();
            })
            .await
            .expect("G must not hold the workspace write lock");
        };
        tokio::join!(confirm, other);
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.connector_work WHERE operation='exchange'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(count, 1);
    }
    isolated(scenario).await
}

#[tokio::test]
async fn rejected_revocation_cannot_authorize_oauth_from_a_stale_workspace_projection() {
    async fn scenario(db: Database) {
        let receiver = Arc::new(Projector::default());
        let f = fixture_with_receivers(&db, receiver.clone(), None).await;
        let (ctx, links) = prepare(&db, &f, &receiver).await;
        receiver.reject.store(true, SeqCst);
        shutdown::logout(&f).await;
        let fence = f.g.ctx.claim(&f.g.store, &call()).await.unwrap();
        for _ in 0..10 {
            db.seed(
                &f.g.store,
                &f.g.ctx,
                &fence,
                "UPDATE control.identity_effect SET due_ms=0 WHERE kind='revoked'",
            )
            .await;
            edge_tick(&f, false).await;
        }
        let paused: bool = sqlx::query_scalar(
            "SELECT paused AND attempts=10 FROM control.identity_effect WHERE kind='revoked'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert!(paused);
        assert!(!alive(&f, "synthetic").await);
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
        let cb = auth::local(
            ctx.wid(),
            1,
            Uuid::new_v4(),
            Principal::Callback("oauth.gmail".into()),
            None,
            Default::default(),
            &call(),
        )
        .await
        .unwrap();
        let fence = cb.claim(&db.other, &call()).await.unwrap();
        let svc = Services {
            port: links.as_ref(),
            key: &VaultKey::from_root(&[9; 32], None).unwrap(),
            config: &Config {
                origin: "https://example.org".into(),
                google: None,
                github: None,
                allow_private: false,
            },
        };
        let query = [
            ("state".into(), "callback-state".into()),
            ("code".into(), "test".into()),
        ];
        let mut verified = db
            .other
            .read(&cb)
            .await
            .unwrap()
            .connector_callback_session("gmail", &query)
            .await
            .unwrap();
        verified.recheck(&cb, svc.port).await.unwrap();
        let mut tx = db.other.write(&cb, &fence).await.unwrap();
        assert!(
            tx.connector_callback(&svc, &verified, "gmail", &query)
                .await
                .unwrap()
                .is_none()
        );
        tx.commit().await.unwrap();
        let status: (String, String) =
            sqlx::query_as("SELECT status,error FROM app.connector_oauth WHERE id='pending'")
                .fetch_one(&db.admin)
                .await
                .unwrap();
        assert_eq!(status, ("error".into(), "登录已失效".into()));
        let exchanged: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.connector_work WHERE operation='exchange'",
        )
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(exchanged, 0);
    }
    isolated(scenario).await
}

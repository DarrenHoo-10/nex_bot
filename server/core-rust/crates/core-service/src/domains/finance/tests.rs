use super::*;

#[test]
fn transfer_requires_exact_evidence_or_explicit_targeted_recovery() {
    let valid = json!({"managed":true,"appId":"app","owner":"core","version":3});
    for operation in [
        "channel:app:3:core",
        "channel:other:2:core",
        "channel:app:1:core",
        "channel:app:2:stock",
    ] {
        assert!(!observed(&valid, "app", operation));
    }
    assert!(observed(&valid, "app", "channel:app:2:core"));
    let mut foreign = valid.clone();
    foreign["managed"] = json!(false);
    assert!(!observed(&foreign, "app", "channel:app:2:core"));
    let id = uuid::Uuid::new_v4();
    assert_eq!(
        action(&json!({"retryAttempt":id}), "retryAttempt").unwrap(),
        Some(id)
    );
    assert_eq!(action(&json!({}), "retryAttempt").unwrap(), None);
    assert!(
        action(
            &json!({"closeAttempt":id,"retryAttempt":id}),
            "closeAttempt"
        )
        .is_err()
    );
    assert!(action(&json!({"retryAttempt":true}), "retryAttempt").is_err());
    assert!(!is_unsent(&CoreError::Timeout));
    assert!(is_unsent(&not_sent(CoreError::Timeout)));
}

use core_store::{
    postgres::fixture::{Database, call, isolated},
    test_support::workspace,
};
use std::sync::atomic::{AtomicUsize, Ordering};
#[derive(Default)]
struct MockManaged {
    quiesce_failed: bool,
    transfers: AtomicUsize,
    resumes: AtomicUsize,
}
impl Managed for MockManaged {
    fn ownership<'a>(&'a self, _: &'a str) -> Reply<'a, Value> {
        Box::pin(async move {
            if self.quiesce_failed {
                Ok(json!({"managed":true,"appId":"app","version":1,"owner":"core"}))
            } else {
                Err(CoreError::Timeout)
            }
        })
    }
    fn quiesce<'a>(&'a self, _: &'a str) -> Reply<'a, ()> {
        Box::pin(async move {
            if self.quiesce_failed {
                Err(CoreError::Busy)
            } else {
                Ok(())
            }
        })
    }
    fn resume<'a>(&'a self, _: &'a str) -> Reply<'a, ()> {
        self.resumes.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
    fn transfer<'a>(&'a self, _: &'a str, _: i64, _: &'a str) -> Reply<'a, Value> {
        self.transfers.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(CoreError::Timeout) })
    }
}
#[tokio::test]
async fn quiesce_failure_releases_and_offline_transfer_waits_for_evidence() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let request = json!({"appId":"app","expectedVersion":1,"owner":"paused"});
        let current = json!({"managed":true,"appId":"app","version":1,"owner":"core"});
        let failed = MockManaged {
            quiesce_failed: true,
            ..Default::default()
        };
        assert!(
            apply_transfer(
                &store,
                &ctx,
                &fence,
                &failed,
                "app",
                current.clone(),
                &request
            )
            .await
            .is_err()
        );
        assert_eq!(failed.transfers.load(Ordering::SeqCst), 0);
        assert_eq!(failed.resumes.load(Ordering::SeqCst), 1);
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .finance_pending("channel:app")
                .await
                .unwrap()
                .is_none()
        );
        let port = MockManaged::default();
        {
            assert!(
                apply_transfer(
                    &store,
                    &ctx,
                    &fence,
                    &port,
                    "app",
                    current.clone(),
                    &request
                )
                .await
                .is_err()
            );
        }
        let mut writer = store.write(&ctx, &fence).await.unwrap();
        writer.lock_workflow().await.unwrap();
        let pending = timeout(Duration::from_secs(2), async {
            store
                .read(&ctx)
                .await
                .unwrap()
                .finance_pending("channel:app")
                .await
                .unwrap()
                .unwrap()
        })
        .await
        .unwrap();
        assert!(pending.unknown);
        drop(writer);
        let observed = json!({"managed":true,"appId":"app","version":2,"owner":"paused"});
        assert!(
            apply_transfer(&store, &ctx, &fence, &port, "app", observed, &request)
                .await
                .is_ok()
        );
        assert_eq!(port.transfers.load(Ordering::SeqCst), 1);
        assert_eq!(port.resumes.load(Ordering::SeqCst), 0);
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .finance_pending("channel:app")
                .await
                .unwrap()
                .is_none()
        );
    }
    isolated(scenario).await;
}

#[test]
fn duplicate_history_keys_are_rejected_and_outages_are_not_disconnection() {
    use axum::extract::Query;
    for q in [
        "sessionId=a&sessionId=b",
        "sessionId=a&%73essionId=b",
        "after=1&after=3",
        "before=1&before=2",
    ] {
        let uri = format!("/api/finance/alias?{q}").parse().unwrap();
        assert!(Query::<HistoryQuery>::try_from_uri(&uri).is_err());
    }
    assert_eq!(discovered(Err(CoreError::Forbidden)), Ok(None));
    for error in [
        CoreError::Timeout,
        CoreError::Busy,
        CoreError::RateLimited,
        CoreError::Internal,
    ] {
        assert_eq!(discovered(Err(error.clone())), Err(error));
    }
}

#[tokio::test]
async fn unchanged_authoritative_owner_releases_and_resumes_without_resending() {
    async fn scenario(db: Database) {
        let store = db.store().await;
        let ctx = workspace(db.wid, 1).0;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid())",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let id = tx
            .finance_start("channel:app", "1:paused", None)
            .await
            .unwrap();
        tx.finance_complete(id, "unknown").await.unwrap();
        tx.commit().await.unwrap();
        let port = MockManaged::default();
        let pending = store
            .read(&ctx)
            .await
            .unwrap()
            .finance_pending("channel:app")
            .await
            .unwrap()
            .unwrap();
        assert!(pending.due);
        reconcile(&store, &ctx, &fence, &port, "app", &pending, None)
            .await
            .unwrap();
        let pending = store
            .read(&ctx)
            .await
            .unwrap()
            .finance_pending("channel:app")
            .await
            .unwrap()
            .unwrap();
        assert!(!pending.due && pending.unknown);
        let actual = json!({"managed":true,"appId":"app","owner":"core","version":1});
        reconcile(&store, &ctx, &fence, &port, "app", &pending, Some(&actual))
            .await
            .unwrap();
        assert!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .finance_pending("channel:app")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(port.transfers.load(Ordering::SeqCst), 0);
        assert_eq!(port.resumes.load(Ordering::SeqCst), 1);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        assert_ne!(
            tx.finance_start("channel:app", "1:paused", None)
                .await
                .unwrap(),
            id
        );
    }
    isolated(scenario).await;
}

struct FlakyAssistant(AtomicUsize);
impl Assistant<PgRead, PgWrite> for FlakyAssistant {
    fn projection<'a>(&'a self, _: &'a mut PgRead, _: &'a str) -> Reply<'a, Value> {
        Box::pin(async {
            Ok(json!({"window":10000,"maxOutput":400,
            "entries":(1..=6).map(|id|json!({"id":id.to_string(),"turnStart":true,"logical":true,"text":"test"})).collect::<Vec<_>>()}))
        })
    }
    fn summarize<'a>(&'a self, _: &'a str, _: &'a str, _: Value, _: i64) -> Reply<'a, String> {
        Box::pin(async move {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(CoreError::Timeout)
            } else {
                Ok("summary".into())
            }
        })
    }
    fn compact<'a>(
        &'a self,
        _: &'a mut PgWrite,
        _: &'a str,
        _: &'a str,
        _: &'a str,
        _: &'a str,
    ) -> Reply<'a, String> {
        Box::pin(async { Ok("entry".into()) })
    }
    fn invalidate<'a>(&'a self, _: &'a mut PgWrite, _: &'a str) -> Reply<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}
impl Reports<PgWrite> for FlakyAssistant {
    fn stage<'a>(&'a self, _: &'a mut PgWrite, _: &'a str, _: &'a Value) -> Reply<'a, ()> {
        Box::pin(async { Err(CoreError::MissingService) })
    }
}
impl Identity for FlakyAssistant {
    fn active<'a>(
        &'a self,
        _: uuid::Uuid,
        _: Option<&'a str>,
        _: &'a str,
        _: &'a str,
    ) -> Reply<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn revoke<'a>(&'a self, _: uuid::Uuid, _: &'a str) -> Reply<'a, ()> {
        Box::pin(async { panic!("transient failure must not revoke the session") })
    }
}
#[tokio::test]
async fn transient_refresh_and_summary_failure_do_not_poison_same_input() {
    use axum::{Json, Router, http::StatusCode};
    use core_store::domains::finance::fixture::{Local, context};
    async fn scenario(db: Database) {
        let store = db.store().await;
        let ctx = context(db.wid).await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(&store,&ctx,&fence,"INSERT INTO app.sync_head(wid,boot_id) VALUES(app.current_wid(),gen_random_uuid());
            INSERT INTO app.users VALUES(app.current_wid(),'local-owner','active');
            INSERT INTO app.bots(wid,id,owner_user_id,status) VALUES(app.current_wid(),'b','local-owner','active');").await;
        let socket = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let origin = format!("http://{}", socket.local_addr().unwrap());
        let calls = Arc::new(AtomicUsize::new(0));
        let renewals = calls.clone();
        let grant = || {
            json!({"issuer":"iss","subject":"u","coreId":"core","instanceId":"i","delegationId":"g",
                "expiresAt":now()+60000,"delegationToken":"synthetic","refreshToken":"synthetic"})
        };
        let server = tokio::spawn(async move {
            let routes = Router::new()
                .route(
                    "/api/v1/finance/delegations/verify",
                    post(move || async move { Json(grant()) }),
                )
                .route(
                    "/api/v1/finance/delegations/renew",
                    post(move || {
                        let attempt = renewals.fetch_add(1, Ordering::SeqCst);
                        async move {
                            if attempt == 0 {
                                Err(StatusCode::SERVICE_UNAVAILABLE)
                            } else {
                                Ok(Json(grant()))
                            }
                        }
                    }),
                );
            axum::serve(socket, routes).await.unwrap();
        });
        let model = Arc::new(FlakyAssistant(AtomicUsize::new(0)));
        let api = Arc::new(Finance {
            stock: Stock::new(&origin, "x".repeat(32), "i".into(), "core".into(), None).unwrap(),
            key: WorkspaceCipher::from_root(&[3; 32], None).unwrap(),
            identity: model.clone(),
            assistant: model.clone(),
            chat: Arc::new(Local),
            reports: model.clone(),
            managed: Arc::new(MockManaged::default()),
            renewal: Default::default(),
            history: Default::default(),
            verification: Default::default(),
            report_status: Default::default(),
        });
        let w = Work {
            ctx: &ctx,
            fence: &fence,
            db: &store,
            api,
        };
        let mut tx = w.write().await.unwrap();
        tx.finance_accept(
            Accepted {
                grant: &grant(),
                session: "s",
                origin: &origin,
                tools: &json!([]),
                starts: vec![],
            },
            &w.api.key,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.stock_finance_bindings SET expires_at=1",
        )
        .await;
        let original = w.binding().await.unwrap();
        assert!(matches!(
            w.live().await,
            Err(CoreError::Identity { status: 503, .. })
        ));
        assert_eq!(w.binding().await.unwrap(), original);
        let (first, second) = tokio::join!(w.live(), w.live());
        let b = first.unwrap();
        assert_eq!(b, second.unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let key = scope(&b);
        let h = w.history("b", &key);
        let page=HistoryPage::parse(&json!({"nextCursor":1,"hasMore":false,"messages":[{"id":1,"sessionId":"topic","role":"user","createdAt":1,"content":"sample"}]}),0,1).unwrap();
        let mut tx = w.write().await.unwrap();
        tx.finance_import(&h, &b, 0, &page).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            w.compact(&h, &b, "s", "topic").await,
            Err(CoreError::Timeout)
        );
        let result = w.compact(&h, &b, "s", "topic").await.unwrap();
        assert_eq!(result["compacted"], true);
        assert_eq!(model.0.load(Ordering::SeqCst), 2);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.finance_receipts")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            0
        );
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.stock_finance_bindings SET renewal=NULL;
            INSERT INTO app.stock_public_report_cursors VALUES(app.current_wid(),'i',1)",
        )
        .await;
        assert!(matches!(
            w.feed(Feed::Public).await,
            Err(CoreError::Identity { status: 401, .. })
        ));
        server.abort();
    }
    isolated(scenario).await
}

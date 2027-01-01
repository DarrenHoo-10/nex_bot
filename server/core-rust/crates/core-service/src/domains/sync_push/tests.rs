use super::*;
use core_domain::access::test_support::native_workspace;
#[test]
fn permissions_and_views() {
    let q = Query {
        view: "workspace".into(),
        page: "sessions".into(),
        ..Default::default()
    };
    let s = Selection::new(&q).unwrap();
    assert!(s.approvals && !s.chat && !s.settings && !s.tasks && !s.work);
    assert!(!s.sections(false).contains(&Section::Owner));
    assert!(Registration::parse(&json!({"platform":"android"}), "example").is_err());
    assert_eq!(after("9007199254740992"), None);
}
use axum::{body::Body, http::Request};
use core_store::{
    domains::sync_push::Audience,
    events::Change,
    postgres::fixture::{call, isolated},
    test_support::workspace,
};
use core_wire::domains::sync_push::{Binding, Delta};
use futures_util::StreamExt;
use tower::ServiceExt;
use uuid::Uuid;
struct Sample(WorkspaceContext);
pub(crate) fn fixture_sync(ctx: WorkspaceContext) -> Sync {
    let fixture = Arc::new(Sample(ctx));
    Sync {
        access: fixture.clone(),
        workspace_core_id: "personal".into(),
        streams: Streams::default(),
        projection: fixture,
        push: None,
    }
}
struct ExpiringAccess {
    owner: bool,
    checks: AtomicUsize,
}
impl Access for ExpiringAccess {
    fn verify<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, Client> {
        Box::pin(async move {
            if self.checks.fetch_add(1, Ordering::SeqCst) > 0 {
                return Err(CoreError::Unauthorized);
            }
            Ok(Client {
                owner: self.owner,
                ..client()
            })
        })
    }
}
impl http::RequestAuth for Sample {
    fn authorize<'a>(
        &'a self,
        _: core_wire::public::RouteId,
        _: &'a axum::http::request::Parts,
        _: &'a Call,
    ) -> Pending<'a, WorkspaceContext> {
        Box::pin(async { Ok(self.0.clone()) })
    }
}
fn client() -> Client {
    Client {
        owner: true,
        device_id: Some("fixture".into()),
        workspace_id: "workspace".into(),
        user_id: "fixture".into(),
    }
}
impl Access for Sample {
    fn verify<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, Client> {
        Box::pin(async { Ok(client()) })
    }
}
impl Projection<PgRead> for Sample {
    fn origin_for(&self, host: &str) -> Option<String> {
        (host == "fixture.test").then(|| "https://fixture.test".into())
    }
    fn deleted<'a>(&'a self, _: &'a mut PgRead, bot: &'a str, _: &'a str) -> Pending<'a, bool> {
        Box::pin(async move { Ok(bot == "deleted") })
    }
    fn read<'a>(
        &'a self,
        _: &'a mut PgRead,
        selection: &'a Selection,
        _: &'a Client,
        section: Section,
    ) -> Pending<'a, Value> {
        Box::pin(async move {
            if selection.bot == format!("missing-{section:?}") {
                return Ok(json!({}));
            }
            Ok(match section {
                Section::Chat => {
                    json!({"delegations":[],"plans":[],"jobHistoryBotIds":[],"jobs":[],"memories":[{"title":"fixture","content":"hidden"}]})
                }
                Section::History => json!({"historySeq":99}),
                Section::Journal => json!({"journal":[1]}),
                Section::Tasks => {
                    json!({"tasks":[{"ended_at":null},{"ended_at":1,"origin":"owner","bot_id":"b"}]})
                }
                Section::Roster => json!({"bots":[{"id":selection.bot}]}),
                Section::Models => {
                    json!({"config":null,"connections":[],"modelStatus":{},"modelStatusDefault":{},"modelVisibility":{},"imageModelSelection":{},"usage":[]})
                }
                Section::Overview => {
                    json!({"feishu":{},"wecom":{},"hostDeviceId":null,"approvalRules":[],"onlineDevices":[],"cliAgents":{},"workspaceAdmin":false,"node":{},"dataDir":"","lanEnabled":false})
                }
                Section::Conversations => json!({"conversations":[]}),
                Section::Approvals => json!({"approvals":[{}]}),
                Section::Settings => {
                    json!({"devices":[],"connectors":[],"connectorCatalog":[],"connectorMonitors":[],"directory":[]})
                }
                Section::Work => json!({"routines":[{"bot_id":"b"}],"occurrences":[]}),
                Section::Owner => {
                    json!({"todoSummary":{},"userAvatar":{},"activityItems":[]})
                }
            })
        })
    }
}
#[tokio::test]
async fn stream_resume_and_scope() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let (ctx, _) = workspace(db.wid, 1);
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.unwrap();
        assert!(db.other.read(&ctx).await.is_err());
        db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid,cursor_value) VALUES(app.current_wid(),100000);
 INSERT INTO app.sync_event SELECT app.current_wid(),seq,'state',0 FROM generate_series(1,100000) AS seq").await;
        let mut read = store.read(&ctx).await.unwrap();
        let start = std::time::Instant::now();
        for _ in 0..100 {
            assert_eq!(
                read.sync_head("public", "personal", now_ms())
                    .await
                    .unwrap()
                    .snapshot
                    .cursor,
                100000
            )
        }
        eprintln!(
            "D03 100k events: 100 refresh SELECTs in {:?}",
            start.elapsed()
        );
        drop(read);
        let fixture = Arc::new(Sample(ctx.clone()));
        let app = AppState::new(
            Default::default(),
            http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            fixture.clone(),
        )
        .with_service(fixture_sync(ctx.clone()));
        let sync = app.service::<Sync>().unwrap();
        let router = http::router(&[ROUTES], app);
        for (view, bot) in [
            ("workspace", "deleted"),
            ("workspace", "b"),
            ("summary", "b"),
            ("other", "b"),
        ] {
            let request = Request::get(format!("/api/state?view={view}&bot={bot}&page=chat"))
                .header("host", "fixture.test")
                .body(Body::empty())
                .unwrap();
            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), 200);
            let body: Value = serde_json::from_slice(
                &axum::body::to_bytes(response.into_body(), 10000)
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(body["address"], "https://fixture.test");
            assert!(body.get("config").is_none() && body.get("hostDeviceId").is_none());
            assert_eq!(body["sync"]["cursor"], 100000);
            assert_eq!(body["sync"]["workspaceCoreId"], "personal");
            assert_eq!(body.get("journal").is_some(), view == "other");
            assert_eq!(
                body["memories"][0].get("content").is_some(),
                view == "other"
            );
            assert_eq!(
                body.get("historySeq").is_some(),
                view == "workspace" && bot == "b"
            );
            assert_eq!(
                body["tasks"].as_array().unwrap().len(),
                if bot == "deleted" { 1 } else { 2 }
            );
        }
        for section in [
            Section::Roster,
            Section::Models,
            Section::Overview,
            Section::Conversations,
            Section::Tasks,
            Section::Approvals,
            Section::Chat,
            Section::Settings,
            Section::Work,
            Section::Journal,
            Section::Owner,
            Section::History,
        ] {
            let view = if section == Section::History {
                "workspace"
            } else {
                "full"
            };
            let req = Request::get(format!(
                "/api/state?view={view}&page=chat&bot=missing-{section:?}"
            ))
            .header("host", "fixture.test")
            .body(Body::empty())
            .unwrap();
            assert!(
                router
                    .clone()
                    .oneshot(req)
                    .await
                    .unwrap()
                    .status()
                    .is_server_error(),
                "{section:?}"
            );
        }
        for (page, settings, chat, tasks, approvals, work) in [
            ("settings", true, false, false, false, false),
            ("chat-settings", true, true, true, true, false),
            ("work", false, true, true, true, true),
            ("tasks", false, false, true, true, false),
            ("sessions", false, false, false, true, false),
            ("", false, false, false, false, false),
        ] {
            let req = Request::get(format!("/api/state?view=workspace&page={page}&bot=b"))
                .header("host", "fixture.test")
                .body(Body::empty())
                .unwrap();
            let res = router.clone().oneshot(req).await.unwrap();
            let body: Value = serde_json::from_slice(
                &axum::body::to_bytes(res.into_body(), 10000).await.unwrap(),
            )
            .unwrap();
            assert_eq!(body.get("directory").is_some(), settings);
            assert_eq!(body.get("historySeq").is_some(), chat);
            assert_eq!(!body["tasks"].as_array().unwrap().is_empty(), tasks);
            assert_eq!(!body["approvals"].as_array().unwrap().is_empty(), approvals);
            assert_eq!(!body["routines"].as_array().unwrap().is_empty(), work);
        }
        let req = || {
            Request::builder()
                .uri("/api/events?after=999999&bot=b&incremental=1")
                .header("last-event-id", "100000")
                .body(Body::empty())
                .unwrap()
        };
        let mut frames = router
            .clone()
            .oneshot(req())
            .await
            .unwrap()
            .into_body()
            .into_data_stream();
        macro_rules! frame {
            () => {
                String::from_utf8(
                    tokio::time::timeout(Duration::from_secs(2), frames.next())
                        .await
                        .unwrap()
                        .unwrap()
                        .unwrap()
                        .to_vec(),
                )
                .unwrap()
            };
        }
        assert!(frame!().contains(r#""reset":false"#));
        sync.streams.notify_change(Uuid::new_v4());
        sync.streams.notify_change(db.wid);
        let live = frame!();
        assert!(live.starts_with("id: 100000\n") && live.contains(r#""revision":1"#));
        let delta = Delta {
            task_id: "job".into(),
            offset: 0,
            text: "one".into(),
        };
        sync.streams.publish(db.wid, "b", "c", true, false, &delta);
        sync.streams.publish(db.wid, "b", "c", false, true, &delta);
        sync.streams
            .publish(Uuid::new_v4(), "b", "c", false, false, &delta);
        sync.streams.publish(db.wid, "b", "c", false, false, &delta);
        assert!(frame!().starts_with("event: delta\n"));
        let change = || async {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            tx.append_event(Change {
                kind: "state".into(),
                created_ms: now_ms(),
            })
            .await
            .unwrap();
            tx.commit().await.unwrap()
        };
        let (a, b) = tokio::join!(change(), change());
        assert_ne!(a.cursor, b.cursor);
        assert!(frame!().starts_with("id: 100002\n"));
        sync.streams.revoke(db.wid, "fixture");
        assert_eq!(frame!(), "event: revoked\ndata: {}\n\n");
        drop(frames);
        for (count, len) in [(65, 1), (1, 256001)] {
            let mut slow = router
                .clone()
                .oneshot(req())
                .await
                .unwrap()
                .into_body()
                .into_data_stream();
            slow.next().await.unwrap().unwrap();
            let large = Delta {
                task_id: "t".into(),
                offset: 0,
                text: "x".repeat(len),
            };
            for _ in 0..count {
                sync.streams.publish(db.wid, "b", "c", false, false, &large)
            }
            assert!(slow.next().await.is_none());
        }
        let mut delayed = router
            .clone()
            .oneshot(req())
            .await
            .unwrap()
            .into_body()
            .into_data_stream();
        delayed.next().await.unwrap().unwrap();
        sync.streams.publish(db.wid, "b", "c", false, false, &delta);
        sync.streams.elapse(Duration::from_secs(16));
        // Heartbeat has priority. The expired packet must never be sent.
        assert!(delayed.next().await.unwrap().unwrap().starts_with(b"id: "));
        assert!(delayed.next().await.is_none());
        // This identity fixture grants a client ID but no native capability.
        // Neither browser input nor a raw Authorization header can confer it.
        for path in ["register", "unregister"] {
            for header in [
                ("cookie", "nex=fixture"),
                ("authorization", "Bearer fixture"),
            ] {
                let request = Request::post(format!("/api/client/push/{path}"))
                    .header("content-type", "application/json")
                    .header("native-bearer", "true")
                    .header(header.0, header.1)
                    .body(Body::from("{}"))
                    .unwrap();
                assert_eq!(router.clone().oneshot(request).await.unwrap().status(), 403);
            }
        }
        let (native, _) = native_workspace(db.wid, 1);
        let app = AppState::new(
            Default::default(),
            http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            Arc::new(Sample(native.clone())),
        )
        .with_service(fixture_sync(native));
        let native_router = http::router(&[ROUTES], app);
        for (content, status) in [("text/plain", 403), ("application/json", 200)] {
            let request =
                Request::post("/api/client/push/register").header("content-type", content);
            let response = native_router
                .clone()
                .oneshot(request.body(Body::from("{}")).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), status);
            if status == 200 {
                assert_eq!(
                    &axum::body::to_bytes(response.into_body(), 1000)
                        .await
                        .unwrap()[..],
                    br#"{"enabled":false}"#
                )
            }
        }
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.removal VALUES(app.current_wid(),100002,'agent','gone',1);
 UPDATE app.sync_head SET privacy_epoch=1 WHERE wid=app.current_wid()",
        )
        .await;
        let mut batches = 0;
        loop {
            let mut tx = store.write(&ctx, &f).await.unwrap();
            let more = tx.prune_sync().await.unwrap();
            tx.commit().await.unwrap();
            batches += 1;
            if !more {
                break;
            }
            assert!(batches < 200);
        }
        assert!(batches > 1);
        let snapshot = store
            .read(&ctx)
            .await
            .unwrap()
            .sync_head("public", "personal", now_ms())
            .await
            .unwrap()
            .reconnect(Some(1));
        assert_eq!(snapshot.reset, Some(true));
        assert_eq!(snapshot.removed[0].ids, ["gone"]);
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.record_call_retention(&["task".into()]).await.unwrap();
        tx.commit().await.unwrap();
        let head = store
            .read(&ctx)
            .await
            .unwrap()
            .sync_head("public", "personal", now_ms())
            .await
            .unwrap();
        assert_eq!(head.snapshot.call_retention.unwrap().since, 1);
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE boot IS NOT NULL").execute(&db.admin).await.unwrap();
        let next = db.fresh_store().await;
        ctx.claim(&next, &call()).await.unwrap();
        let new = next
            .read(&ctx)
            .await
            .unwrap()
            .sync_head("public", "personal", now_ms())
            .await
            .unwrap()
            .snapshot;
        assert_ne!(head.snapshot.boot_id, new.boot_id);
        assert_eq!(head.snapshot.cursor, new.cursor);
        assert_eq!(new.removed[0].ids, ["gone"]);
    }
    isolated(run).await
}
#[tokio::test]
async fn registration_idempotent_dispatch_and_revoke() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let (ctx, _) = workspace(db.wid, 1);
        let store = db.store().await;
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let cipher = WorkspaceCipher::from_workspace_key(&[1; 32]).unwrap();
        let r=Registration::parse(&json!({"token":"ab".repeat(32),"platform":"ios","environment":"sandbox","bundleId":"example","cliEnabled":true,"replyBotIds":["b","b"]}),"example").unwrap();
        assert_eq!(r.reply, ["b"]);
        let now = now_ms();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.register_push("fixture", &client(), &r, &cipher, Uuid::new_v4())
            .await
            .unwrap();
        for _ in 0..2 {
            tx.queue_apple("example", "reply:one", Audience::Reply("b"), now)
                .await
                .unwrap();
        }
        assert_eq!(tx.commit().await.unwrap().effects.len(), 1);
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let attempt = tx.claim_due("push", 2).await.unwrap().pop().unwrap();
        let reference = serde_json::from_str(&attempt.payload_ref).unwrap();
        let address = tx.push_address(&reference).await.unwrap().unwrap();
        assert_eq!(*cipher.decrypt(&address.ciphertext).unwrap(), r.token);
        tx.unregister_push("fixture").await.unwrap();
        assert!(tx.push_address(&reference).await.unwrap().is_none());
        tx.commit().await.unwrap();
    }
    isolated(run).await
}
#[tokio::test]
async fn push_result_retries_only_the_database_and_never_reapplies_a_receipt() {
    use core_store::domains::sync_push::{PushBindingResult, PushResult};
    async fn run(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let settings=Registration::parse(&json!({"token":"ab".repeat(32),"platform":"ios","environment":"sandbox","bundleId":"example","cliEnabled":true,"replyBotIds":[]}),"example").unwrap();
        let client = client();
        let binding = PushBindingResult::prepare(
            &mut store.read(&ctx).await.unwrap(),
            "fixture",
            &client,
            &settings,
            &cipher,
            Uuid::new_v4(),
        )
        .await
        .unwrap();
        let pending = store.watch_sync_outbox();
        for _ in 0..2 {
            store.register_result(&ctx, &fence, &binding).await.unwrap();
            assert_eq!(
                *store.watch_sync().borrow(),
                Some(core_store::events::Cursor(1))
            );
            assert!(!pending.has_changed().unwrap());
        }
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.queue_apple("example", "notice", Audience::Cli, now_ms() - 1)
            .await
            .unwrap();
        let mut attempt = tx.claim_due("push", 1).await.unwrap().pop().unwrap();
        tx.sending(&attempt).await.unwrap();
        tx.commit().await.unwrap();

        // Exhaust the registration budget under a real row lock. The
        // original delivery must remain in flight for reconciliation.
        let mut held = db.admin.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM app.outbox WHERE effect_key=$1 FOR UPDATE")
            .bind(attempt.key.as_str())
            .fetch_one(&mut *held)
            .await
            .unwrap();
        let record = PushResult(&attempt, ProviderResult::Rejected(429));
        assert_eq!(
            store.register_result(&ctx, &fence, &record).await,
            Err(CoreError::UnknownEffect)
        );
        assert_eq!(
            store
                .read(&ctx)
                .await
                .unwrap()
                .effect_state(&attempt.key)
                .await
                .unwrap(),
            Some(EffectState::Sending)
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM app.inbound_receipt WHERE source='delivery.result'"
            )
            .fetch_one(&db.admin)
            .await
            .unwrap(),
            0
        );
        let release = async {
            tokio::time::sleep(Duration::from_millis(350)).await;
            held.rollback().await.unwrap();
        };
        let (registered, ()) = tokio::join!(store.register_result(&ctx, &fence, &record), release);
        registered.unwrap();
        let snapshot = async || {
            sqlx::query_as::<_,(String,i64,i64,i32)>("SELECT last_error,retry_after,cursor_value,attempts FROM app.apns_devices CROSS JOIN app.sync_head CROSS JOIN app.outbox").fetch_one(&db.admin).await.unwrap()
        };
        let once = snapshot().await;
        assert_eq!(once.0, "HTTP 429");
        assert_eq!(once.3, 1);
        store.register_result(&ctx, &fence, &record).await.unwrap();
        assert_eq!(
            store
                .register_result(&ctx, &fence, &PushResult(&attempt, ProviderResult::Gone))
                .await,
            Err(CoreError::InputMismatch)
        );
        attempt.attempt_id = Uuid::new_v4();
        assert_eq!(
            store
                .register_result(
                    &ctx,
                    &fence,
                    &PushResult(&attempt, ProviderResult::Accepted)
                )
                .await,
            Err(CoreError::StaleFence)
        );
        assert_eq!(snapshot().await, once);
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.unregister_push("fixture").await.unwrap();
        tx.commit().await.unwrap();
        store.register_result(&ctx, &fence, &binding).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.apns_devices")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            0
        );
    }
    isolated(run).await;
}
fn push_settings(token: &str, activity: Option<&str>) -> Registration {
    Registration::parse(
        &json!({
            "token":token.repeat(32), "activityToken":activity.map(|s| s.repeat(32)),
            "platform":"ios", "environment":"sandbox", "bundleId":"example",
            "cliEnabled":true, "replyBotIds":[]
        }),
        "example",
    )
    .unwrap()
}

#[tokio::test]
async fn empty_push_session_invalidation_survives_late_registration() {
    use core_store::domains::sync_push::PushBindingResult;
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = native_workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let settings = push_settings("ab", None);
        let client = client();
        let prepare = async || {
            PushBindingResult::prepare(
                &mut store.read(&ctx).await.unwrap(),
                "fixture",
                &client,
                &settings,
                &cipher,
                Uuid::new_v4(),
            )
            .await
        };

        // The first invalidation has no device to delete. A later, freshly
        // authorized registration is allowed only after explicit unregister.
        for revoked in [false, true] {
            let stale = prepare().await.unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            if revoked {
                tx.revoke_push("fixture").await.unwrap();
            } else {
                tx.unregister_push("fixture").await.unwrap();
            }
            tx.commit().await.unwrap();
            assert_eq!(
                store.register_result(&ctx, &fence, &stale).await,
                Err(CoreError::Conflict)
            );
        }
        // An explicit unregister delivered after logout cannot reset it.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.unregister_push("fixture").await.unwrap();
        tx.commit().await.unwrap();
        assert!(matches!(prepare().await, Err(CoreError::Unauthorized)));
        assert_eq!(
            sqlx::query_as::<_, (i64, i64)>(
                "SELECT (SELECT count(*) FROM app.apns_devices),
                    (SELECT count(*) FROM app.inbound_receipt WHERE source='push.binding')"
            )
            .fetch_one(&db.admin)
            .await
            .unwrap(),
            (0, 0)
        );
    })
    .await
}

#[tokio::test]
async fn delayed_binding_cannot_replace_a_newer_token_or_detach_its_activity() {
    use core_store::domains::sync_push::PushBindingResult;
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = native_workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let cipher = WorkspaceCipher::from_workspace_key(&[7; 32]).unwrap();
        let owner = client();
        let other = Client {
            device_id: Some("other".into()),
            ..client()
        };
        let settings = push_settings("ab", Some("ac"));
        let replacement = push_settings("ad", None);
        let activity = push_settings("ae", Some("ac"));
        // Separate sessions exercise token and device CAS independently
        // of the unregister generation. Start with no activity owner.
        let early = PushBindingResult::prepare(
            &mut store.read(&ctx).await.unwrap(),
            "other",
            &other,
            &activity,
            &cipher,
            Uuid::new_v4(),
        )
        .await
        .unwrap();
        let register = async |version: Uuid| {
            let record = PushBindingResult::prepare(
                &mut store.read(&ctx).await.unwrap(),
                "current",
                &owner,
                &settings,
                &cipher,
                version,
            )
            .await
            .unwrap();
            store.register_result(&ctx, &fence, &record).await.unwrap();
        };
        register(Uuid::new_v4()).await;
        assert_eq!(
            store.register_result(&ctx, &fence, &early).await,
            Err(CoreError::Conflict)
        );
        for (device, input) in [
            (&owner, push_settings("ab", None)),
            (&owner, replacement),
            (&other, activity),
        ] {
            let stale = PushBindingResult::prepare(
                &mut store.read(&ctx).await.unwrap(),
                "late",
                device,
                &input,
                &cipher,
                Uuid::new_v4(),
            )
            .await
            .unwrap();
            let winner = Uuid::new_v4();
            register(winner).await;
            assert_eq!(
                store.register_result(&ctx, &fence, &stale).await,
                Err(CoreError::Conflict)
            );
            assert_eq!(
                sqlx::query_as::<_, (Uuid, String, String)>(
                    "SELECT binding,session_id,activity_hash FROM app.apns_devices"
                )
                .fetch_all(&db.admin)
                .await
                .unwrap(),
                vec![(winner, "current".into(), hash(&"ac".repeat(32)))]
            );
        }

        // A missing expected token must fail its UPDATE, never INSERT.
        let missing = PushBindingResult::prepare(
            &mut store.read(&ctx).await.unwrap(),
            "late",
            &owner,
            &settings,
            &cipher,
            Uuid::new_v4(),
        )
        .await
        .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.unregister_push("current").await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            store.register_result(&ctx, &fence, &missing).await,
            Err(CoreError::Conflict)
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM app.apns_devices")
                .fetch_one(&db.admin)
                .await
                .unwrap(),
            0
        );
    })
    .await
}

#[tokio::test]
async fn transfer_invalidates_previous_workspace() {
    isolated(|db| async move {
        let store = db.edge_store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        let binding = Binding {
            target: Uuid::new_v4(),
            version: Uuid::new_v4(),
            hashes: vec!["b".repeat(64)],
        };
        let mut tx = store.write(&ctx, &f).await.unwrap();
        assert!(tx.push_binding(&binding, true).await.unwrap());
        let other = Binding {
            target: Uuid::new_v4(),
            version: Uuid::new_v4(),
            ..binding.clone()
        };
        assert!(tx.push_binding(&other, true).await.unwrap());
        assert!(!tx.push_binding(&binding, false).await.unwrap());
        tx.commit().await.unwrap();
        let mut read = store.read(&ctx).await.unwrap();
        assert!(read.current_push_binding(&other).await.unwrap());
        assert!(!read.current_push_binding(&binding).await.unwrap());
    })
    .await
}

use core_store::{ReadTx, events::EffectState};
use core_wire::domains::sync_push::{Channel, PushRef};
use std::sync::atomic::{AtomicUsize, Ordering};
struct TransferProbe(AtomicUsize);
impl Directory for TransferProbe {
    fn bind<'a>(&'a self, _: &'a Binding, _: &'a Call) -> Pending<'a, ()> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
    fn current<'a>(&'a self, _: &'a Binding, _: &'a Call) -> Pending<'a, bool> {
        Box::pin(async { Ok(false) })
    }
}

struct Mock(AtomicUsize);
impl Directory for Mock {
    fn bind<'a>(&'a self, b: &'a Binding, _: &'a Call) -> Pending<'a, ()> {
        Box::pin(async move {
            if b.target.is_nil() {
                Err(CoreError::Forbidden)
            } else {
                Ok(())
            }
        })
    }
    fn current<'a>(&'a self, b: &'a Binding, _: &'a Call) -> Pending<'a, bool> {
        Box::pin(async move {
            if b.version == Uuid::from_u128(1) {
                return Err(CoreError::Busy);
            }
            Ok(b.version != Uuid::nil())
        })
    }
}
impl Notifications for Mock {
    fn prepare<'a>(
        &'a self,
        _: Uuid,
        p: &'a PushRef,
        _: Option<&'a str>,
        _: &'a Call,
    ) -> Pending<'a, Option<Payload>> {
        Box::pin(async move {
            // Preparing an APNs payload consumes the sound window.
            assert_ne!(
                p.event, "directory-busy",
                "an unverified binding must not consume the sound window"
            );
            if p.event == "read" {
                return Ok(None);
            }
            if p.event == "temporary" {
                return Err(CoreError::Timeout);
            }
            Ok(Some(apns::activity(
                json!({"items":[]}),
                now_ms() / 1000,
                p.event.starts_with("live:end:"),
                &p.digest,
            )?))
        })
    }
    fn deliver<'a>(&'a self, d: Delivery, _: &'a Call) -> Pending<'a, ProviderResult> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(if d.reference.channel == Channel::Web {
                ProviderResult::Unknown
            } else {
                ProviderResult::Accepted
            })
        })
    }
}
#[tokio::test]
async fn dispatch_all_channels_once_without_network() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let cipher = WorkspaceCipher::from_workspace_key(&[1; 32]).unwrap();
        let r=Registration::parse(&json!({"token":"ab".repeat(32),"activityToken":"ac".repeat(32),"platform":"ios","environment":"production","bundleId":"example","cliEnabled":true,"replyBotIds":[]}),"example").unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let now = now_ms() - 3000;
        tx.register_push("fixture", &client(), &r, &cipher, Uuid::new_v4())
            .await
            .unwrap();
        tx.queue_apple("example", "approval:1", Audience::Approval, now)
            .await
            .unwrap();
        let device = tx.activity_devices("example").await.unwrap().pop().unwrap();
        for _ in 0..2 {
            tx.schedule_activity(&device, &json!({"working":1,"waiting":0,"unread":0}), now)
                .await
                .unwrap();
        }
        let mut keys = vec![];
        for channel in [Channel::Android, Channel::Web] {
            let p = PushRef {
                channel,
                version: Uuid::new_v4(),
                digest: hash("test"),
                event: "reply:1".into(),
                expires_ms: now + 60000,
            };
            keys.push(tx.queue_notification(p, now).await.unwrap())
        }
        assert_eq!(tx.commit().await.unwrap().effects.len(), 4);
        let mock = Arc::new(Mock(AtomicUsize::new(0)));
        let source = Arc::new(Sample(ctx.clone()));
        let app = AppState::new(
            Default::default(),
            http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            source.clone(),
        )
        .with_service(Sync {
            access: source.clone(),
            workspace_core_id: "personal".into(),
            streams: Streams::default(),
            projection: source,
            push: Some(Push {
                topic: Some("example".into()),
                cipher,
                directory: mock.clone(),
                provider: mock.clone(),
            }),
        });
        for phase in [jobs::Phase::Recover, jobs::Phase::Tick] {
            push::dispatch(jobs::Run {
                state: app.clone(),
                fence: f.clone(),
                context: ctx.clone(),
                stop: Default::default(),
                phase,
            })
            .await
            .unwrap();
        }
        assert_eq!(mock.0.load(Ordering::SeqCst), 4);
        let mut tx = store.read(&ctx).await.unwrap();
        assert!(matches!(
            tx.effect_state(&keys[0]).await.unwrap(),
            Some(EffectState::Sent)
        ));
        assert!(matches!(
            tx.effect_state(&keys[1]).await.unwrap(),
            Some(EffectState::Unknown)
        ));
        drop(tx);
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.retire_expired_pushes(now + 60001).await.unwrap();
        assert_eq!(
            tx.effect_state(&keys[1]).await.unwrap(),
            Some(EffectState::Cancelled)
        );
        tx.commit().await.unwrap();
        push::dispatch(jobs::Run {
            state: app.clone(),
            fence: f.clone(),
            context: ctx.clone(),
            stop: Default::default(),
            phase: jobs::Phase::Tick,
        })
        .await
        .unwrap();
        assert_eq!(mock.0.load(Ordering::SeqCst), 4);
    }
    isolated(run).await
}

#[tokio::test]
async fn resume_matches_complete_history() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        // 0 normal, 1..=60 withdrawals, -1 privacy change, -2 call cleanup.
        let mut events = vec![0, 1, -2, -2, 0, 3, 60, 0, 0, -1, 0, 1, 2, 0];
        let mut seed = 4711u32;
        for _ in 0..100 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            events.push([0, 0, 1, 5, 24, 51, 60, -1, -2, -2][(seed >> 16) as usize % 10]);
        }
        let mut epoch = 0;
        let mut history = vec![];
        let base = now_ms();
        for (i, n) in events.into_iter().enumerate() {
            let seq = i as i64 + 1;
            if n != 0 {
                epoch += 1
            }
            if n == -2 {
                let mut tx = store.write(&ctx, &f).await.unwrap();
                tx.record_call_retention(&[seq.to_string()]).await.unwrap();
                tx.commit().await.unwrap();
            } else {
                let privacy = if n == 0 {
                    ""
                } else {
                    ",privacy_epoch=privacy_epoch+1"
                };
                db.seed(&store,&ctx,&f,&format!("UPDATE app.sync_head SET cursor_value={seq}{privacy} WHERE wid=app.current_wid();
                INSERT INTO app.sync_event VALUES(app.current_wid(),{seq},'state',{base});
                INSERT INTO app.removal SELECT app.current_wid(),{seq},'agent','{seq}.'||id,{epoch} FROM generate_series(1,{n}) id")).await;
            }
            if n != 0 {
                history.push((seq, n, epoch))
            }
            for at in [base, base + 600000] {
                let h = store
                    .read(&ctx)
                    .await
                    .unwrap()
                    .sync_head("a", "a", at)
                    .await
                    .unwrap();
                assert_eq!(h.snapshot.cursor, seq);
                let mut retained = true;
                let mut ids = 0;
                let mut missing = vec![];
                for &(at_seq, count, e) in history.iter().rev() {
                    retained &= count == -2;
                    if count > 0 {
                        ids += count
                    }
                    if !retained && !(count > 0 && ids <= 50 && at == base) {
                        missing.push(at_seq);
                    } else if count > 0 {
                        let row = h.snapshot.removed.iter().find(|r| r.epoch == e).unwrap();
                        for id in 1..=count {
                            assert!(row.ids.contains(&format!("{at_seq}.{id}")))
                        }
                    } else {
                        assert!(h.snapshot.call_retention.as_ref().unwrap().since < e)
                    }
                }
                for after in 0..=seq {
                    let expected = missing.iter().any(|&s| s > after);
                    let copy = Head {
                        snapshot: h.snapshot.clone(),
                        minimum: h.minimum,
                        unsafe_before: h.unsafe_before,
                    };
                    assert_eq!(
                        copy.reconnect(Some(after)).reset,
                        Some(expected),
                        "seq={seq}, after={after}, n={n}, at={at}"
                    );
                }
            }
        }
    }
    isolated(run).await
}

#[test]
fn alert_masks_before_truncation_and_obeys_cooldown() {
    let sounds = apns::Sounds::default();
    let alert = |body: &str, at| {
        let p = sounds
            .payload(
                apns::Alert {
                    title: "password: abcdef",
                    subtitle: Some("~~~code~~~"),
                    body,
                    look: None,
                    stage: None,
                    request: None,
                    quiet: false,
                    target: apns::Target::Bot {
                        id: "bot",
                        approval: true,
                        urgent: true,
                        reminder: false,
                        report: false,
                    },
                },
                "device",
                "e",
                at,
            )
            .unwrap();
        serde_json::from_str::<Value>(&p.body).unwrap()["aps"].clone()
    };
    let first = alert("头 ```ts\n secret\n``` 中 ~~~code~~~ 尾 ```open", 0);
    assert_eq!(first["sound"], "default");
    assert_eq!(first["alert"], json!({"title":"NexBot","body":"头 中 尾"}));
    for text in [
        "-----BEGIN RSA PRIVATE KEY-----",
        "sk-0123456789abcdef",
        "API_kEy = 123456",
        "api-key：abcdef",
        "password:abcdef",
        "密钥：abc123",
        "密码=🟠🟡🟢",
        &format!("{} api key=x12345", "x".repeat(150)),
    ] {
        let masked = alert(text, 29999);
        assert_eq!(masked["alert"]["body"], "有新消息");
        assert!(masked.get("sound").is_none());
    }
    assert_eq!(alert("ok", 30000)["sound"], "default");
}
#[tokio::test]
async fn preflight_never_records_an_apns_failure() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let store = db.store().await;
        let (ctx, _) = native_workspace(db.wid, 1);
        let f = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let mock = Arc::new(Mock(AtomicUsize::new(0)));
        let source = Arc::new(Sample(ctx.clone()));
        let app = AppState::new(
            Default::default(),
            http::Config {
                core_id: "test".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            source.clone(),
        )
        .with_service(Sync {
            access: source.clone(),
            workspace_core_id: "w".into(),
            streams: Streams::default(),
            projection: source,
            push: Some(Push {
                topic: Some("example".into()),
                cipher: WorkspaceCipher::from_workspace_key(&[1; 32]).unwrap(),
                directory: mock.clone(),
                provider: mock.clone(),
            }),
        });
        let sync = app.service::<Sync>().unwrap();
        let cipher = &sync.push.as_ref().unwrap().cipher;
        let data = json!({"token":"ab".repeat(32),"activityToken":"ac".repeat(32),"platform":"ios","environment":"production","bundleId":"example","cliEnabled":true,"replyBotIds":[]});
        let r = Registration::parse(&data, "example").unwrap();
        for event in [
            "read",
            "expired",
            "temporary",
            "directory-busy",
            "activity-transferred",
            "transferred",
        ] {
            let version = if event == "directory-busy" {
                Uuid::from_u128(1)
            } else if event.ends_with("transferred") {
                Uuid::nil()
            } else {
                Uuid::new_v4()
            };
            let mut tx = store.write(&ctx, &f).await.unwrap();
            tx.register_push("fixture", &client(), &r, cipher, version)
                .await
                .unwrap();
            let activity = event == "activity-transferred";
            let p = PushRef {
                channel: if activity {
                    Channel::Activity
                } else {
                    Channel::Apns
                },
                version,
                digest: hash(if activity {
                    r.activity.as_ref().unwrap()
                } else {
                    &r.token
                }),
                event: event.into(),
                expires_ms: if event == "expired" {
                    0
                } else {
                    now_ms() + 60000
                },
            };
            let key = tx
                .queue_notification(p.clone(), now_ms() - 100)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            push::dispatch(jobs::Run {
                state: app.clone(),
                fence: f.clone(),
                context: ctx.clone(),
                stop: Default::default(),
                phase: jobs::Phase::Tick,
            })
            .await
            .unwrap();
            let mut tx = store.read(&ctx).await.unwrap();
            assert_eq!(
                tx.push_status("fixture", "example", now_ms())
                    .await
                    .unwrap(),
                (event != "transferred").then_some(false)
            );
            assert_eq!(
                tx.effect_state(&key).await.unwrap(),
                Some(if matches!(event, "temporary" | "directory-busy") {
                    EffectState::Ready
                } else {
                    EffectState::Cancelled
                })
            );
            assert_eq!(
                tx.push_address(&p).await.unwrap().is_none(),
                event.ends_with("transferred")
            );
        }
        assert_eq!(mock.0.load(Ordering::SeqCst), 0);
        for (owner, status) in [(true, 401), (false, 403)] {
            let mut instance = fixture_sync(ctx.clone());
            instance.access = Arc::new(ExpiringAccess {
                owner,
                checks: AtomicUsize::new(0),
            });
            instance.push = Some(Push {
                topic: Some("example".into()),
                cipher: WorkspaceCipher::from_workspace_key(&[1; 32]).unwrap(),
                directory: mock.clone(),
                provider: mock.clone(),
            });
            let router = http::router(&[ROUTES], app.clone().with_service(instance));
            let req = Request::post("/api/client/push/register")
                .header("content-type", "application/json")
                .body(Body::from(data.to_string()))
                .unwrap();
            assert_eq!(router.oneshot(req).await.unwrap().status(), status);
        }
        // Lose either the login or Edge ownership after the one transfer.
        // Neither outcome may install a local address or repeat the bind.
        for (after_bind, status) in [(Err(CoreError::Unauthorized), 401), (Ok(()), 409)] {
            let directory = Arc::new(TransferProbe(AtomicUsize::new(0)));
            let mut instance = fixture_sync(ctx.clone());
            instance.access = Arc::new(AccessProbe {
                responses: vec![Ok(()), after_bind],
                ..Default::default()
            });
            instance.push = Some(Push {
                topic: Some("example".into()),
                cipher: WorkspaceCipher::from_workspace_key(&[1; 32]).unwrap(),
                directory: directory.clone(),
                provider: mock.clone(),
            });
            let router = http::router(&[ROUTES], app.clone().with_service(instance));
            let req = Request::post("/api/client/push/register")
                .header("content-type", "application/json")
                .body(Body::from(data.to_string()))
                .unwrap();
            assert_eq!(router.oneshot(req).await.unwrap().status(), status);
            assert_eq!(directory.0.load(Ordering::SeqCst), 1);
            assert_eq!(
                store
                    .read(&ctx)
                    .await
                    .unwrap()
                    .push_status("fixture", "example", now_ms())
                    .await
                    .unwrap(),
                None
            );
        }
        let router = http::router(&[ROUTES], app);
        for (path, body) in [("register", data), ("unregister", json!({}))] {
            let req = Request::post(format!("/api/client/push/{path}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            assert_eq!(router.clone().oneshot(req).await.unwrap().status(), 200);
            assert_eq!(
                store
                    .read(&ctx)
                    .await
                    .unwrap()
                    .push_status("fixture", "example", now_ms())
                    .await
                    .unwrap()
                    .is_some(),
                path == "register"
            );
        }
    }
    isolated(run).await
}

async fn sse_app(
    db: &core_store::postgres::fixture::Database,
    access: Option<Arc<dyn Access>>,
) -> (core_store::postgres::PgStore, Arc<Sync>, AppState) {
    let (ctx, _) = workspace(db.wid, 1);
    let store = db.store().await;
    let fence = ctx.claim(&store, &call()).await.unwrap();
    db.seed(
        &store,
        &ctx,
        &fence,
        "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
    )
    .await;
    let (sync, app) = fixture_streams(store.clone(), ctx, access);
    (store, sync, app)
}

pub(crate) fn fixture_streams(
    store: core_store::postgres::PgStore,
    ctx: WorkspaceContext,
    access: Option<Arc<dyn Access>>,
) -> (Arc<Sync>, AppState) {
    let mut service = fixture_sync(ctx.clone());
    if let Some(access) = access {
        service.access = access;
    }
    let app = AppState::new(
        Default::default(),
        http::Config {
            core_id: "public".into(),
            now: std::time::SystemTime::now,
        },
        store.clone(),
        Arc::new(Sample(ctx)),
    )
    .with_service(service);
    let sync = app.service::<Sync>().unwrap();
    (sync, app)
}

pub(crate) async fn sse_frames(app: AppState) -> axum::body::BodyDataStream {
    let response = http::router(&[ROUTES], app)
        .oneshot(
            Request::get("/api/events?bot=b&incremental=1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    response.into_body().into_data_stream()
}

async fn open_sse(
    db: &core_store::postgres::fixture::Database,
    access: Option<Arc<dyn Access>>,
) -> (
    core_store::postgres::PgStore,
    Arc<Sync>,
    axum::body::BodyDataStream,
) {
    let (store, sync, app) = sse_app(db, access).await;
    let mut frames = sse_frames(app).await;
    assert!(frames.next().await.unwrap().unwrap().starts_with(b"id: "));
    (store, sync, frames)
}

#[tokio::test]
async fn sse_heartbeat_precedes_stale_delta_even_before_timer_driver_runs() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let (store, sync, mut frames) = open_sse(&db, None).await;
        tokio::task::yield_now().await;
        let delta = Delta {
            task_id: "t".into(),
            offset: 0,
            text: "stale".into(),
        };
        sync.streams.publish(db.wid, "b", "c", false, false, &delta);
        let real = std::time::Instant::now();
        // The real timer driver is not ready, but the stream clock is due.
        sync.streams.elapse(Duration::from_secs(16));
        let heartbeat = frames.next().await;
        let remaining:f64=sqlx::query_scalar("SELECT extract(epoch FROM lease_until-clock_timestamp())::float8 FROM control.lease WHERE wid=$1")
            .bind(db.wid).fetch_one(&db.admin).await.unwrap();
        eprintln!(
            "D03 after virtual jump: real={:?} lease={remaining:.3}s heartbeat={}",
            real.elapsed(),
            heartbeat.is_some()
        );
        assert!(remaining > 0. && !store.revoked().is_cancelled());
        assert!(
            heartbeat
                .expect("missed due heartbeat")
                .unwrap()
                .starts_with(b"id: ")
        );
        assert!(frames.next().await.is_none());
    }
    isolated(run).await
}

#[derive(Default)]
struct AccessProbe {
    checks: AtomicUsize,
    retry: tokio::sync::Notify,
    pause: Option<(usize, Arc<tokio::sync::Barrier>)>,
    responses: Vec<core_domain::Result<()>>,
}
impl Access for AccessProbe {
    fn verify<'a>(
        &'a self,
        _: &'a WorkspaceContext,
        _: &'a str,
        _: &'a str,
        _: &'a Call,
    ) -> Pending<'a, Client> {
        Box::pin(async move {
            let n = self.checks.fetch_add(1, Ordering::SeqCst);
            if n == 2 {
                self.retry.notify_one();
            }
            if n > 0
                && let Some(result) = self.responses.get(n - 1)
            {
                result.clone()?;
            }
            if let Some((at, barrier)) = &self.pause
                && n == *at
            {
                // The old version passed. Hold its reply until rotation and redelivery.
                barrier.wait().await;
                barrier.wait().await;
            }
            Ok(client())
        })
    }
}

async fn rotate_during_verification(db: core_store::postgres::fixture::Database, refresh: bool) {
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let mut responses = vec![Ok(()); usize::from(refresh)];
    responses.push(Err(CoreError::Unauthorized));
    let access = Arc::new(AccessProbe {
        pause: Some((usize::from(refresh), barrier.clone())),
        responses,
        ..Default::default()
    });
    let (_store, sync, app) = sse_app(&db, Some(access.clone())).await;
    let read = async {
        let mut frames = sse_frames(app).await;
        let mut change = frames.next().await.unwrap().unwrap();
        if refresh {
            sync.streams.notify_change(db.wid);
            change = frames.next().await.unwrap().unwrap();
        }
        let revoked = frames.next().await.unwrap().unwrap();
        assert_eq!(&revoked[..], b"event: revoked\ndata: {}\n\n");
        assert!(frames.next().await.is_none());
        let data = std::str::from_utf8(&change)
            .unwrap()
            .split_once("data: ")
            .unwrap()
            .1;
        let snapshot: Value = serde_json::from_str(data).unwrap();
        assert_eq!(snapshot["revision"], usize::from(refresh));
        assert_eq!(
            access.checks.load(Ordering::SeqCst),
            2 + usize::from(refresh)
        );
    };
    let rotate = async {
        barrier.wait().await;
        sync.streams.notify_change(db.wid);
        sync.streams.notify_change(db.wid);
        barrier.wait().await;
    };
    tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(read, rotate) })
        .await
        .expect("rotation did not wake the session before the heartbeat");
}

#[tokio::test]
async fn sse_rotation_during_open_rechecks_before_heartbeat() {
    isolated(|db| rotate_during_verification(db, false)).await;
}

#[tokio::test]
async fn sse_rotation_during_refresh_rechecks_before_heartbeat() {
    isolated(|db| rotate_during_verification(db, true)).await;
}

#[tokio::test]
async fn sse_temporary_pg_lock_rechecks_before_refresh() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let access = Arc::new(AccessProbe::default());
        let (store, sync, mut frames) = open_sse(&db, Some(access.clone())).await;
        let mut blocker = db.admin.begin().await.unwrap();
        sqlx::query("LOCK TABLE app.sync_head IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *blocker)
            .await
            .unwrap();
        let start = std::time::Instant::now();
        sync.streams.notify_change(db.wid);
        let read = async {
            tokio::select! {
                ()=access.retry.notified()=>{},
                early=frames.next()=>panic!("refresh ended before retry after {:?}, eof={}", start.elapsed(),early.is_none())
            }
            blocker.rollback().await.unwrap();
            frames.next().await.unwrap().unwrap()
        };
        let next = tokio::time::timeout(Duration::from_secs(3), read)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&next).contains(r#""revision":1"#));
        assert!(!store.revoked().is_cancelled());
        eprintln!(
            "D03 temporary PG lock cleared in {:?}, checks={}",
            start.elapsed(),
            access.checks.load(Ordering::SeqCst)
        );
    }
    isolated(run).await
}

#[tokio::test]
async fn sse_retries_same_packet_but_never_sends_after_denial() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let access = Arc::new(AccessProbe {
            responses: vec![
                Err(CoreError::Busy),
                Err(CoreError::Timeout),
                Ok(()),
                Err(CoreError::Internal),
                Err(CoreError::Forbidden),
            ],
            ..Default::default()
        });
        let (_, sync, mut frames) = open_sse(&db, Some(access.clone())).await;
        let delta = |offset| {
            sync.streams.publish(
                db.wid,
                "b",
                "c",
                false,
                false,
                &Delta {
                    task_id: "t".into(),
                    offset,
                    text: "data".into(),
                },
            )
        };
        delta(0);
        delta(4);
        let first = frames.next().await.unwrap().unwrap();
        assert!(first.starts_with(b"event: delta\n"));
        assert!(String::from_utf8_lossy(&first).contains(r#""offset":0"#));
        assert_eq!(access.checks.load(Ordering::SeqCst), 4);
        let last = frames.next().await.unwrap().unwrap();
        assert_eq!(&last[..], b"event: revoked\ndata: {}\n\n");
        assert!(frames.next().await.is_none());
        assert_eq!(access.checks.load(Ordering::SeqCst), 6);
    }
    isolated(run).await
}

#[tokio::test]
async fn sse_real_expiry_fences_the_stream_without_retry() {
    async fn run(db: core_store::postgres::fixture::Database) {
        let access = Arc::new(AccessProbe::default());
        let (store, sync, mut frames) = open_sse(&db, Some(access.clone())).await;
        sqlx::query("UPDATE control.lease SET lease_until=clock_timestamp()-interval '1 second' WHERE wid=$1")
            .bind(db.wid).execute(&db.admin).await.unwrap();
        sync.streams.notify_change(db.wid);
        assert!(frames.next().await.is_none());
        assert!(store.revoked().is_cancelled());
        assert_eq!(access.checks.load(Ordering::SeqCst), 2);
    }
    isolated(run).await
}

#[tokio::test]
async fn sse_retry_budget_is_bounded_and_revocation_interrupts_backoff() {
    async fn run(db: core_store::postgres::fixture::Database, revoke: bool) {
        let access = Arc::new(AccessProbe {
            responses: vec![Err(CoreError::Busy); 3],
            ..Default::default()
        });
        let (_, sync, mut frames) = open_sse(&db, Some(access.clone())).await;
        sync.streams.notify_change(db.wid);
        if revoke {
            tokio::select! {
                ()=access.retry.notified()=>sync.streams.revoke(db.wid,"fixture"),
                _=frames.next()=>panic!("unexpected delivery while verification is unavailable"),
            }
            assert_eq!(
                &frames.next().await.unwrap().unwrap()[..],
                b"event: revoked\ndata: {}\n\n"
            );
        }
        assert!(frames.next().await.is_none());
        assert_eq!(
            access.checks.load(Ordering::SeqCst),
            if revoke { 3 } else { 4 }
        );
    }
    isolated(|db| run(db, true)).await;
    isolated(|db| run(db, false)).await;
}

#[tokio::test]
async fn delivery_recovery_is_paged_and_does_not_claim_other_domains() {
    use core_store::domains::sync_push::DeliveryQueue;
    isolated(|db| async move {
        let store=db.store().await;
        let (ctx,_)=workspace(db.wid,1);
        let f=ctx.claim(&store,&call()).await.unwrap();
        db.seed(&store,&ctx,&f,"INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
            INSERT INTO app.outbox(wid,effect_key,kind,payload_ref,state,due_at,claim_epoch,attempt_id,claim_until,attempts)
            SELECT app.current_wid(),'fixture'||i,CASE WHEN i=66 THEN 'other' ELSE 'push' END,'local','sending',now(),1,gen_random_uuid(),now()-interval '1 second',1 FROM generate_series(1,66) i").await;
        for (full,count) in [(true,64i64),(false,65)] {
            let mut tx=store.write(&ctx,&f).await.unwrap();
            assert_eq!(tx.recover_delivery_page(DeliveryQueue::Push).await.unwrap(),full);
            tx.commit().await.unwrap();
            let counts=sqlx::query_as::<_,(i64,i64)>("SELECT count(*) FILTER(WHERE kind='push' AND state='unknown'),
                count(*) FILTER(WHERE kind='other' AND state='sending') FROM app.outbox WHERE wid=$1")
                .bind(db.wid).fetch_one(&db.admin).await.unwrap();
            assert_eq!(counts,(count,1));
        }
    }).await
}

#[tokio::test]
async fn state_stream_lists_first_then_watches_the_publisher_without_apns_dispatch() {
    isolated(|db| async move {
        let (ctx, _) = workspace(db.wid, 1);
        let store = db.store().await;
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let app = AppState::new(
            Default::default(),
            http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            Arc::new(Sample(ctx.clone())),
        )
        .with_service(fixture_sync(ctx.clone()));

        // Stage two ordinary trigger writes before the watch starts. This
        // deliberately bypasses register_result's immediate receipt path.
        let cipher = WorkspaceCipher::from_workspace_key(&[1; 32]).unwrap();
        let registration = Registration::parse(
            &json!({
                "token":"ab".repeat(32), "platform":"ios", "environment":"sandbox",
                "bundleId":"example", "cliEnabled":true,"replyBotIds":[]
            }),
            "example",
        )
        .unwrap();
        for _ in 0..2 {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.register_push("fixture", &client(), &registration, &cipher, Uuid::new_v4())
                .await
                .unwrap();
            assert_eq!(tx.commit().await.unwrap().cursor, None);
        }
        let mut frames = http::router(&[ROUTES], app.clone())
            .oneshot(
                Request::get("/api/events?after=0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .into_body()
            .into_data_stream();
        let first = frames.next().await.unwrap().unwrap();
        assert!(first.starts_with(b"id: 0\n"));
        let publisher = (publisher::JOB.run)(jobs::Run {
            state: app,
            fence: fence.clone(),
            context: ctx.clone(),
            stop: Default::default(),
            phase: jobs::Phase::Recover,
        });
        let consume = async {
            let recovered = frames.next().await.unwrap().unwrap();
            assert!(recovered.starts_with(b"id: 1\nevent: change\n"));
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.unregister_push("fixture").await.unwrap();
            assert_eq!(tx.commit().await.unwrap().cursor, None);
            let watched = frames.next().await.unwrap().unwrap();
            assert!(watched.starts_with(b"id: 2\nevent: change\n"));
        };
        tokio::select! {
            result = publisher => panic!("publisher stopped: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(3), consume) => result.unwrap(),
        }
    })
    .await;
}

#[tokio::test]
async fn withdraw_clears_unbatched_and_strips_post_batch_deliveries_with_timestamps() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let cipher = WorkspaceCipher::from_workspace_key(&[31; 32]).unwrap();
        let now = now_ms();
        let exp = now + 600_000;
        let tok = "a1".repeat(32);
        let ver = Uuid::new_v4();
        let reg = Registration::parse(
            &json!({
                "token": tok, "platform": "ios", "environment": "sandbox",
                "bundleId": "example", "cliEnabled": true, "replyMode": "all",
                "features": ["withdraw"]
            }),
            "example",
        )
        .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.register_push("sess-race", &client(), &reg, &cipher, ver)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        // Simulate a withdraw sent just now so the next withdraw waits 60s.
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "UPDATE app.apns_devices SET withdraw_last_sent_at={now} WHERE wid=app.current_wid()"
            ),
        )
        .await;

        let make_ref = |ev: String| PushRef {
            channel: Channel::Apns,
            version: ver,
            digest: hash(&tok),
            event: ev,
            expires_ms: exp,
        };

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        for s in ["dev1:pi:s1", "dev1:pi:s2", "dev1:pi:s3"] {
            tx.push_result(&make_ref(format!("{s}:done:{now}")), ProviderResult::Accepted)
                .await
                .unwrap();
        }

        // Seen s1 and s3 -> queued unbatched withdraws delayed by 60s rate limit.
        tx.queue_withdraw("session", "dev1:pi:s1", now + 1_000)
            .await
            .unwrap();
        tx.queue_withdraw("session", "dev1:pi:s3", now + 1_000)
            .await
            .unwrap();

        // 30s later, new results arrive for s1 (Accepted) and s3 (Unknown).
        tx.push_result(
            &make_ref(format!("dev1:pi:s1:done:{}", now + 30_000)),
            ProviderResult::Accepted,
        )
        .await
        .unwrap();
        tx.push_result(
            &make_ref(format!("dev1:pi:s3:done:{}", now + 30_000)),
            ProviderResult::Unknown,
        )
        .await
        .unwrap();

        // 60s later, neither s1 nor s3 may be withdrawn.
        tx.schedule_due_withdraws("example", now + 65_000)
            .await
            .unwrap();
        let attempts = tx.claim_due("push", 4).await.unwrap();
        assert!(
            attempts.is_empty(),
            "new deliveries must clear pending unbatched withdraws for s1/s3"
        );

        // Post-batch race: queue s2 + card-keep, batch at t_batch, then deliver new s2 before render.
        tx.push_result(&make_ref("card:card-keep".into()), ProviderResult::Accepted)
            .await
            .unwrap();
        tx.queue_withdraw("session", "dev1:pi:s2", now + 66_000)
            .await
            .unwrap();
        tx.queue_withdraw("request", "card-keep", now + 66_000)
            .await
            .unwrap();
        let t_batch = now + 75_000;
        tx.schedule_due_withdraws("example", t_batch).await.unwrap();
        let mut batched = tx.claim_due("push", 4).await.unwrap();
        assert_eq!(batched.len(), 1);
        let attempt = batched.pop().unwrap();
        let w_ref: PushRef = serde_json::from_str(&attempt.payload_ref).unwrap();
        let batch_id = Uuid::parse_str(w_ref.event.strip_prefix("withdraw:").unwrap()).unwrap();

        // New notification for s2 arrives AFTER batching, BEFORE payload build.
        tx.push_result(
            &make_ref(format!("dev1:pi:s2:done:{}", t_batch + 1_000)),
            ProviderResult::Accepted,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let mut read = store.read(&ctx).await.unwrap();
        let (batched_at, items) = read
            .push_withdraw_batch_items(&w_ref.digest, batch_id)
            .await
            .unwrap();
        drop(read);
        assert_eq!(batched_at, t_batch);
        let payload = apns::withdraw_payload(&items, batched_at).expect("card-keep remains");
        let body: Value = serde_json::from_str(&payload.body).unwrap();
        assert_eq!(body["withdraw"]["at"], t_batch);
        assert_eq!(body["withdraw"]["requests"], json!(["card-keep"]));
        assert_eq!(body["withdraw"]["sessions"], json!([]));

        // If the only remaining key in a batch is also superseded, cancelling via end_preflight
        // must remove its batch rows so subsequent withdraws for the device are not wedged.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.end_preflight(&attempt, false).await.unwrap();
        tx.commit().await.unwrap();
        let leftover: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.push_withdraw_queue WHERE wid=$1",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(leftover, 0, "cancelled withdraw batch must not leave wedged rows");
    })
    .await;
}

#[tokio::test]
async fn separate_start_and_withdraw_backoffs_never_block_alerts_or_lock_start_for_8h() {
    use core_domain::domains::sync_push::LIVE_START_COOLDOWN_MS;

    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let cipher = WorkspaceCipher::from_workspace_key(&[32; 32]).unwrap();
        let now = now_ms();
        let exp = now + 3_600_000;
        let tok = "b1".repeat(32);
        let start_tok = "b2".repeat(32);

        for code in [400_u16, 429, 503] {
            let sess = format!("sess-iso-{code}");
            let ver = Uuid::new_v4();
            let reg = Registration::parse(
                &json!({
                    "token": tok, "startToken": start_tok, "platform": "ios",
                    "environment": "sandbox", "bundleId": "example",
                    "cliEnabled": true, "activityCliEnabled": true, "replyMode": "all",
                    "features": ["withdraw"]
                }),
                "example",
            )
            .unwrap();
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.register_push(&sess, &client(), &reg, &cipher, ver)
                .await
                .unwrap();

            // 1. live:start Rejected(code) must NOT block card: alerts or set retry_after/last_error.
            let start_ref = PushRef {
                channel: Channel::Activity,
                version: ver,
                digest: hash(&start_tok),
                event: "live:start:0".into(),
                expires_ms: exp,
            };
            tx.push_result(&start_ref, ProviderResult::Rejected(code))
                .await
                .unwrap();
            let card_ref = PushRef {
                channel: Channel::Apns,
                version: ver,
                digest: hash(&tok),
                event: format!("card:after-start-{code}"),
                expires_ms: exp,
            };
            assert!(
                tx.push_address(&card_ref).await.unwrap().is_some(),
                "live:start Rejected({code}) must not block card: push_address"
            );
            assert!(
                tx.push_alert_device(ver, &hash(&tok), &sess, now_ms())
                    .await
                    .unwrap()
                    .is_some(),
                "live:start Rejected({code}) must not block push_alert_device"
            );
            assert_eq!(
                tx.push_status(&sess, "example", now_ms()).await.unwrap(),
                Some(false),
                "live:start Rejected({code}) must not touch retry_after/last_error"
            );
            assert!(
                tx.push_address(&start_ref).await.unwrap().is_none(),
                "live:start Rejected({code}) must still back off live:start itself"
            );

            // Rejected start must NOT trigger 8h no-token lockout: after backoff+10m (16 min),
            // a new remote start must be allowed again!
            let active_state = json!({"working":1,"waiting":0,"unread":0,"phase":"working","key":"dev1:pi:s1","items":[]});
            let dev = tx.activity_devices("example").await.unwrap().pop().unwrap();
            tx.schedule_activity(&dev, &active_state, now_ms() + 16 * 60_000)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            let start_seq_after: i64 = sqlx::query_scalar(
                "SELECT activity_seq FROM app.apns_devices WHERE wid=$1 AND token_hash=$2",
            )
            .bind(db.wid)
            .bind(hash(&tok))
            .fetch_one(&db.admin)
            .await
            .unwrap();
            assert!(
                start_seq_after >= 1,
                "live:start Rejected({code}) must NOT lock out remote start for 8h"
            );

            // 2. withdraw Rejected(code) must NOT block card: alerts or set retry_after/last_error.
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let w_ref = PushRef {
                channel: Channel::Apns,
                version: ver,
                digest: hash(&tok),
                event: format!("withdraw:{}", Uuid::new_v4()),
                expires_ms: exp,
            };
            tx.push_result(&w_ref, ProviderResult::Rejected(code))
                .await
                .unwrap();
            assert!(
                tx.push_address(&card_ref).await.unwrap().is_some(),
                "withdraw Rejected({code}) must not block card: push_address"
            );
            assert!(
                tx.push_alert_device(ver, &hash(&tok), &sess, now_ms())
                    .await
                    .unwrap()
                    .is_some(),
                "withdraw Rejected({code}) must not block push_alert_device"
            );
            assert_eq!(
                tx.push_status(&sess, "example", now_ms()).await.unwrap(),
                Some(false),
                "withdraw Rejected({code}) must not touch retry_after/last_error"
            );
            assert!(
                tx.push_address(&w_ref).await.unwrap().is_none(),
                "withdraw Rejected({code}) must still back off withdraw itself"
            );
            tx.commit().await.unwrap();
        }

        // 3. Reverse direction: ordinary alert Rejected(503) sets retry_after,
        // which must NOT block live:start or withdraw!
        let ver_rev = Uuid::new_v4();
        let reg = Registration::parse(
            &json!({
                "token": tok, "startToken": start_tok, "platform": "ios",
                "environment": "sandbox", "bundleId": "example",
                "cliEnabled": true, "activityCliEnabled": true, "replyMode": "all",
                "features": ["withdraw"]
            }),
            "example",
        )
        .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.register_push("sess-rev", &client(), &reg, &cipher, ver_rev)
            .await
            .unwrap();
        let alert_ref = PushRef {
            channel: Channel::Apns,
            version: ver_rev,
            digest: hash(&tok),
            event: "card:fail-503".into(),
            expires_ms: exp,
        };
        tx.push_result(&alert_ref, ProviderResult::Rejected(503))
            .await
            .unwrap();
        assert!(
            tx.push_address(&alert_ref).await.unwrap().is_none(),
            "ordinary alert itself is backed off after 503"
        );
        let start_ref = PushRef {
            channel: Channel::Activity,
            version: ver_rev,
            digest: hash(&start_tok),
            event: "live:start:0".into(),
            expires_ms: exp,
        };
        let w_ref = PushRef {
            channel: Channel::Apns,
            version: ver_rev,
            digest: hash(&tok),
            event: format!("withdraw:{}", Uuid::new_v4()),
            expires_ms: exp,
        };
        assert!(
            tx.push_address(&start_ref).await.unwrap().is_some(),
            "ordinary alert retry_after must NOT block live:start"
        );
        assert!(
            tx.push_address(&w_ref).await.unwrap().is_some(),
            "ordinary alert retry_after must NOT block withdraw"
        );

        // 4. Unknown on live:start STILL counts as sent and locks out for 8h when no token returns.
        tx.push_result(&start_ref, ProviderResult::Unknown)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "UPDATE app.apns_devices SET activity_had_active=false, activity_start_round=false WHERE wid=app.current_wid()",
        )
        .await;
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let dev = tx.activity_devices("example").await.unwrap().pop().unwrap();
        let active_state = json!({"working":1,"waiting":0,"unread":0,"phase":"working","key":"dev1:pi:s1","items":[]});
        tx.schedule_activity(
            &dev,
            &active_state,
            now_ms() + LIVE_START_COOLDOWN_MS + 300_000,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let seq_after_unknown: i64 = sqlx::query_scalar(
            "SELECT activity_seq FROM app.apns_devices WHERE wid=$1 AND token_hash=$2",
        )
        .bind(db.wid)
        .bind(hash(&tok))
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            seq_after_unknown, 0,
            "Unknown on live:start must still enforce 8h no-token lockout"
        );
    })
    .await;
}

#[tokio::test]
async fn live_activity_ignores_sse_stream_and_delays_remote_start_by_5s() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let cipher = WorkspaceCipher::from_workspace_key(&[33; 32]).unwrap();
        let now = now_ms();
        let tok = "c1".repeat(32);
        let act_tok = "c2".repeat(32);
        let start_tok = "c3".repeat(32);

        // 1. Live SSE stream on "fixture" must NOT suppress Live Activity push delivery.
        let reg_live = Registration::parse(
            &json!({
                "token": tok, "activityToken": act_tok, "platform": "ios",
                "environment": "sandbox", "bundleId": "example",
                "cliEnabled": true, "activityCliEnabled": true, "replyMode": "all"
            }),
            "example",
        )
        .unwrap();
        let ver1 = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.register_push("fixture", &client(), &reg_live, &cipher, ver1)
            .await
            .unwrap();
        let dev = tx.activity_devices("example").await.unwrap().pop().unwrap();
        tx.schedule_activity(
            &dev,
            &json!({"working":0,"waiting":1,"unread":0,"phase":"needs_you","key":"dev1:pi:s1","items":[{"key":"dev1:pi:s1","phase":"needs_you","request":{"id":"c1"}}]}),
            now,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let mock = Arc::new(Mock(AtomicUsize::new(0)));
        let source = Arc::new(Sample(ctx.clone()));
        let app = AppState::new(
            Default::default(),
            http::Config {
                core_id: "public".into(),
                now: std::time::SystemTime::now,
            },
            store.clone(),
            source.clone(),
        )
        .with_service(Sync {
            access: source.clone(),
            workspace_core_id: "personal".into(),
            streams: Streams::default(),
            projection: source,
            push: Some(Push {
                topic: Some("example".into()),
                cipher: WorkspaceCipher::from_workspace_key(&[33; 32]).unwrap(),
                directory: mock.clone(),
                provider: mock.clone(),
            }),
        });

        // Open a real active /api/events SSE stream for "fixture" and hold it open.
        let mut stream = http::router(&[ROUTES], app.clone())
            .oneshot(
                Request::get("/api/events?after=0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .into_body()
            .into_data_stream();
        let first = stream.next().await.unwrap().unwrap();
        assert!(first.starts_with(b"id: 0\n"));

        push::dispatch(jobs::Run {
            state: app.clone(),
            fence: fence.clone(),
            context: ctx.clone(),
            stop: Default::default(),
            phase: jobs::Phase::Tick,
        })
        .await
        .unwrap();
        assert_eq!(
            mock.0.load(Ordering::SeqCst),
            1,
            "active SSE connection must NOT suppress Live Activity updates"
        );
        drop(stream);

        // 2. Running task with startToken and no card token queues live:start with +5s due,
        // and state changes during the 5s window keep the start valid.
        let tok_start = "c4".repeat(32);
        let mut client_start = client();
        client_start.device_id = Some("phone-start".into());
        let reg_start = Registration::parse(
            &json!({
                "token": tok_start, "startToken": start_tok, "platform": "ios",
                "environment": "sandbox", "bundleId": "example",
                "cliEnabled": true, "activityCliEnabled": true, "replyMode": "all"
            }),
            "example",
        )
        .unwrap();
        let ver2 = Uuid::new_v4();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.register_push("sess-start", &client_start, &reg_start, &cipher, ver2)
            .await
            .unwrap();
        let dev = tx
            .activity_devices("example")
            .await
            .unwrap()
            .into_iter()
            .find(|d| d.token_hash == hash(&tok_start))
            .unwrap();
        let t0 = now_ms();
        tx.schedule_activity(
            &dev,
            &json!({"working":1,"waiting":0,"unread":0,"phase":"working","key":"dev1:pi:s1","items":[]}),
            t0,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let (start_payload, due_ms): (String, i64) = sqlx::query_as(
            "SELECT payload_ref, (extract(epoch FROM due_at)*1000)::bigint
             FROM app.outbox WHERE wid=$1 AND kind='push' AND state='ready'
             ORDER BY due_at DESC LIMIT 1",
        )
        .bind(db.wid)
        .fetch_one(&db.admin)
        .await
        .unwrap();
        let start_ref: PushRef = serde_json::from_str(&start_payload).unwrap();
        assert!(start_ref.event.starts_with("live:start:"));
        assert!(
            due_ms >= t0 + 4_500,
            "remote start due must be delayed by 5s (got delta {}ms)",
            due_ms - t0
        );

        // State changes 2s later while still waiting to send -> start remains valid at same seq.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let dev2 = tx
            .activity_devices("example")
            .await
            .unwrap()
            .into_iter()
            .find(|d| d.token_hash == hash(&tok_start))
            .unwrap();
        tx.schedule_activity(
            &dev2,
            &json!({"working":0,"waiting":1,"unread":0,"phase":"needs_you","key":"dev1:pi:s1","items":[]}),
            t0 + 2_000,
        )
        .await
        .unwrap();
        assert!(
            tx.push_address(&start_ref).await.unwrap().is_some(),
            "state change within 5s window must keep queued live:start valid"
        );
        tx.commit().await.unwrap();

        // 3. If app uploads activityToken within the 5s window -> start MUST NOT fire.
        let ver3 = Uuid::new_v4();
        let act_tok2 = "c5".repeat(32);
        let reg_both = Registration::parse(
            &json!({
                "token": tok_start, "activityToken": act_tok2, "startToken": start_tok, "platform": "ios",
                "environment": "sandbox", "bundleId": "example",
                "cliEnabled": true, "activityCliEnabled": true, "replyMode": "all"
            }),
            "example",
        )
        .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.register_push("sess-start", &client_start, &reg_both, &cipher, ver3)
            .await
            .unwrap();
        assert!(
            tx.push_address(&start_ref).await.unwrap().is_none(),
            "uploading activityToken during 5s delay must prevent remote start"
        );
        let same_ver_ref = PushRef {
            version: ver3,
            event: "live:start:0".into(),
            ..start_ref
        };
        assert!(
            tx.push_address(&same_ver_ref).await.unwrap().is_none(),
            "presence of fresh activityToken must block live:start even at matching binding"
        );
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn quiet_hours_suppresses_remote_start_until_quiet_ends_while_existing_card_updates() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let cipher = WorkspaceCipher::from_workspace_key(&[35; 32]).unwrap();
        // 2026-12-31 15:00:00Z = 23:00 Asia/Shanghai (inside 22:00-08:00 quiet window).
        let quiet_ms = 1_798_729_200_000_i64;
        // 2027-01-01 01:00:00Z = 09:00 Asia/Shanghai (after quiet window ends).
        let day_ms = 1_798_765_200_000_i64;
        let quiet_rules = json!({
            "attention": true,
            "completion": "always",
            "replies": true,
            "quiet": true,
            "quietStart": 22 * 60,
            "quietEnd": 8 * 60,
            "timeZone": "Asia/Shanghai"
        });

        let tok_a = "d1".repeat(32);
        let start_a = "d2".repeat(32);
        let reg_a = Registration::parse(
            &json!({
                "token": tok_a, "startToken": start_a, "platform": "ios",
                "environment": "sandbox", "bundleId": "example",
                "cliEnabled": true, "activityCliEnabled": true, "replyMode": "all",
                "rules": quiet_rules
            }),
            "example",
        )
        .unwrap();

        let tok_b = "d3".repeat(32);
        let act_b = "d4".repeat(32);
        let reg_b = Registration::parse(
            &json!({
                "token": tok_b, "activityToken": act_b, "platform": "ios",
                "environment": "sandbox", "bundleId": "example",
                "cliEnabled": true, "activityCliEnabled": true, "replyMode": "all",
                "rules": quiet_rules
            }),
            "example",
        )
        .unwrap();
        let mut client_b = client();
        client_b.device_id = Some("phone-b".into());

        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.register_push("sess-a", &client(), &reg_a, &cipher, Uuid::new_v4())
            .await
            .unwrap();
        tx.register_push("sess-b", &client_b, &reg_b, &cipher, Uuid::new_v4())
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let active_state = json!({"working":1,"waiting":0,"unread":0,"phase":"working","key":"dev1:pi:s1","items":[]});

        // 1. During quiet hours: Device A (no card) must NOT remote-start and must NOT mark started/active.
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let dev_a = tx
            .activity_devices("example")
            .await
            .unwrap()
            .into_iter()
            .find(|d| d.token_hash == hash(&tok_a))
            .unwrap();
        tx.schedule_activity(&dev_a, &active_state, quiet_ms)
            .await
            .unwrap();
        // Device B (already has active card) MUST still update during quiet hours!
        let dev_b = tx
            .activity_devices("example")
            .await
            .unwrap()
            .into_iter()
            .find(|d| d.token_hash == hash(&tok_b))
            .unwrap();
        tx.schedule_activity(&dev_b, &active_state, quiet_ms)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let (a_seq, a_started, a_had): (i64, bool, bool) = sqlx::query_as(
            "SELECT activity_seq, activity_start_round, activity_had_active
             FROM app.apns_devices WHERE wid=$1 AND token_hash=$2",
        )
        .bind(db.wid)
        .bind(hash(&tok_a))
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(a_seq, 0, "quiet hours must not schedule live:start");
        assert!(!a_started, "quiet hours must not mark activity_start_round");
        assert!(!a_had, "quiet hours must not mark activity_had_active");

        let b_seq: i64 = sqlx::query_scalar(
            "SELECT activity_seq FROM app.apns_devices WHERE wid=$1 AND token_hash=$2",
        )
        .bind(db.wid)
        .bind(hash(&tok_b))
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(b_seq, 1, "existing card must still update during quiet hours");

        // 2. Once quiet hours end while task is STILL running: Device A starts normally!
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        let dev_a2 = tx
            .activity_devices("example")
            .await
            .unwrap()
            .into_iter()
            .find(|d| d.token_hash == hash(&tok_a))
            .unwrap();
        tx.schedule_activity(&dev_a2, &active_state, day_ms)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let a_seq_after: i64 = sqlx::query_scalar(
            "SELECT activity_seq FROM app.apns_devices WHERE wid=$1 AND token_hash=$2",
        )
        .bind(db.wid)
        .bind(hash(&tok_a))
        .fetch_one(&db.admin)
        .await
        .unwrap();
        assert_eq!(
            a_seq_after, 1,
            "when quiet hours end while task is still running, remote start must trigger"
        );
    })
    .await;
}

/// Core refreshes activity every few seconds, so a start blocked only by time must
/// survive the refreshes in between and still happen once the wait is over.
#[tokio::test]
async fn blocked_remote_start_survives_refreshes_and_rebinding() {
    use core_domain::domains::sync_push::LIVE_START_COOLDOWN_MS;

    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let cipher = WorkspaceCipher::from_workspace_key(&[37; 32]).unwrap();
        let tok = "f1".repeat(32);
        let start_tok = "f2".repeat(32);
        let reg = Registration::parse(
            &json!({
                "token": tok, "startToken": start_tok, "platform": "ios",
                "environment": "sandbox", "bundleId": "example",
                "cliEnabled": true, "activityCliEnabled": true, "replyMode": "all"
            }),
            "example",
        )
        .unwrap();
        let active = json!({"working":1,"waiting":0,"unread":0,"phase":"working","key":"dev1:pi:s1","items":[]});
        let idle = json!({"working":0,"waiting":0,"unread":0,"phase":"idle","key":"","items":[]});
        let refresh = async |state: &Value, at: i64| -> i64 {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            let dev = tx.activity_devices("example").await.unwrap().pop().unwrap();
            tx.schedule_activity(&dev, state, at).await.unwrap();
            tx.commit().await.unwrap();
            sqlx::query_scalar("SELECT activity_seq FROM app.apns_devices WHERE wid=$1")
                .bind(db.wid)
                .fetch_one(&db.admin)
                .await
                .unwrap()
        };
        let register = async |version: Uuid| {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.register_push("sess-retry", &client(), &reg, &cipher, version)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        };
        let result = async |version: Uuid, seq: i64, result: ProviderResult| {
            let mut tx = store.write(&ctx, &fence).await.unwrap();
            tx.push_result(
                &PushRef {
                    channel: Channel::Activity,
                    version,
                    digest: hash(&start_tok),
                    event: format!("live:start:{seq}"),
                    expires_ms: now_ms() + 120_000,
                },
                result,
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        };

        // A binding change while the start still waits its 5s must not use up the round.
        let t0 = now_ms();
        register(Uuid::new_v4()).await;
        assert_eq!(refresh(&active, t0).await, 1);
        let version = Uuid::new_v4();
        register(version).await;
        assert_eq!(
            refresh(&active, t0 + 1_000).await,
            1,
            "a start voided by re-registration must be queued again"
        );

        // Apple rejects it: refreshes during the backoff must not give the round up.
        result(version, 1, ProviderResult::Rejected(503)).await;
        for delta in [15_000, 60_000, 300_000] {
            assert_eq!(refresh(&active, t0 + delta).await, 1, "still backing off");
        }
        let t1 = t0 + 20 * 60_000;
        assert_eq!(
            refresh(&active, t1).await,
            2,
            "a rejected start must be retried once the backoff is over"
        );

        // Started, finished, then a new round inside the 10-minute cooldown.
        result(version, 2, ProviderResult::Accepted).await;
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "UPDATE app.apns_devices SET activity_start_at={t1},activity_token_at={t1} WHERE wid=app.current_wid()"
            ),
        )
        .await;
        assert_eq!(refresh(&idle, t1 + 60_000).await, 2);
        for delta in [120_000, 135_000] {
            assert_eq!(refresh(&active, t1 + delta).await, 2, "still cooling down");
        }
        assert_eq!(
            refresh(&active, t1 + LIVE_START_COOLDOWN_MS).await,
            3,
            "a task still running after the cooldown must get its card"
        );
        assert_eq!(
            refresh(&active, t1 + 3 * LIVE_START_COOLDOWN_MS).await,
            3,
            "one start per round"
        );
    })
    .await;
}

#[tokio::test]
async fn in_flight_or_lost_withdraw_batch_neither_spins_nor_blocks_the_device() {
    use core_domain::domains::sync_push::WITHDRAW_SEND_WINDOW_MS;

    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            "INSERT INTO app.sync_head(wid) VALUES(app.current_wid())",
        )
        .await;
        let cipher = WorkspaceCipher::from_workspace_key(&[38; 32]).unwrap();
        let tok = "a7".repeat(32);
        let ver = Uuid::new_v4();
        let reg = Registration::parse(
            &json!({
                "token": tok, "platform": "ios", "environment": "sandbox",
                "bundleId": "example", "cliEnabled": true, "replyMode": "all",
                "features": ["withdraw"]
            }),
            "example",
        )
        .unwrap();
        let now = now_ms();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.register_push("sess-lost", &client(), &reg, &cipher, ver)
            .await
            .unwrap();
        for id in ["one", "two"] {
            tx.push_result(
                &PushRef {
                    channel: Channel::Apns,
                    version: ver,
                    digest: hash(&tok),
                    event: format!("dev1:pi:{id}:done:{now}"),
                    expires_ms: now + 600_000,
                },
                ProviderResult::Accepted,
            )
            .await
            .unwrap();
        }

        // The first batch is mid-send when Core restarts, so no result is ever recorded.
        tx.queue_withdraw("session", "dev1:pi:one", now - 70_000)
            .await
            .unwrap();
        assert_eq!(
            tx.push_delay(Some("example")).await.unwrap(),
            1,
            "an overdue withdraw is due at once"
        );
        for topic in [Some("other"), None] {
            assert!(
                tx.push_delay(topic).await.unwrap() > 1_000,
                "a withdraw this Core cannot send must not spin the dispatcher"
            );
        }
        tx.schedule_due_withdraws("example", now).await.unwrap();
        let attempt = tx.claim_due("push", 1).await.unwrap().pop().unwrap();
        tx.sending_for(&attempt, Duration::from_secs(30)).await.unwrap();

        // Another withdraw falls due meanwhile.
        tx.queue_withdraw("session", "dev1:pi:two", now - 70_000)
            .await
            .unwrap();
        assert!(
            tx.push_delay(Some("example")).await.unwrap() > 1_000,
            "waiting for a batch in flight must not spin the dispatcher"
        );
        tx.schedule_due_withdraws("example", now + 60_000)
            .await
            .unwrap();
        assert!(tx.claim_due("push", 1).await.unwrap().is_empty());

        // Once it can no longer be sent, the device withdraws again.
        tx.schedule_due_withdraws("example", now + WITHDRAW_SEND_WINDOW_MS)
            .await
            .unwrap();
        let attempt = tx.claim_due("push", 1).await.unwrap().pop().unwrap();
        let next: PushRef = serde_json::from_str(&attempt.payload_ref).unwrap();
        let batch = Uuid::parse_str(next.event.strip_prefix("withdraw:").unwrap()).unwrap();
        let (_, items) = tx
            .push_withdraw_batch_items(&next.digest, batch)
            .await
            .unwrap();
        assert_eq!(items, vec![("session".to_owned(), "dev1:pi:two".to_owned())]);
        tx.commit().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn card_resolved_in_flight_immediately_queues_withdraw_on_result() {
    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let cipher = WorkspaceCipher::from_workspace_key(&[36; 32]).unwrap();
        let now = now_ms();
        let exp = now + 600_000;
        let h64 = "a".repeat(64);
        let req_sum = cipher.encrypt_json(&json!({"summary": "npm test"})).unwrap();
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                 INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,created_at)
                   VALUES(app.current_wid(),'b1','personal','local-owner','active','助手',1);
                 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title)
                   VALUES(app.current_wid(),'c1','b1','local-owner','open','对话');
                 INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
                   VALUES(app.current_wid(),'t1','b1','local-owner','c1','running',{now},{exp});
                 INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
                   VALUES(app.current_wid(),'rs1','personal','local-owner','c1','b1','k','1','1','active',1);
                 INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
                   VALUES(app.current_wid(),'run1','t1','personal','local-owner','c1','b1','rs1',1,'w','m',1,'m','active',1);
                 INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at) VALUES
                   (app.current_wid(),'tc1','t1','run1','personal','local-owner','c1','b1','rs1','e1','p1','device.exec','1','device','dev1','{{}}','{{}}','{h64}','awaiting_approval',{now}),
                   (app.current_wid(),'tc2','t1','run1','personal','local-owner','c1','b1','rs1','e2','p2','device.exec','1','device','dev1','{{}}','{{}}','{h64}','executing',{now});
                 INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,decided_by_session_id,decided_at,created_at,expires_at,version) VALUES
                   (app.current_wid(),'apr-pending','tc1','personal','local-owner','{h64}',1,'pending',NULL,NULL,{now},{exp},1),
                   (app.current_wid(),'apr-done','tc2','personal','local-owner','{h64}',1,'approved','sess-web',{now},{now},{exp},1);
                 INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,version,connection)
                   VALUES(app.current_wid(),'dev1','personal','local-owner','开发机','macos','1','bound','[]',1,1,'11111111-1111-1111-1111-111111111111');
                 INSERT INTO app.cli_agent_sessions(wid,key,device_id,engine,native_id,config_dir,cwd,title,state,last_activity_at,first_seen_at,updated_at)
                   VALUES(app.current_wid(),'dev1:pi:s1','dev1','pi','s1','','/src','会话','waiting',{now},1,{now});
                 INSERT INTO app.cli_agent_requests(wid,id,session_key,kind,tool,summary_json,status,created_at,expires_at) VALUES
                   (app.current_wid(),'cli-pending','dev1:pi:s1','permission','bash','{req_sum}','pending',{now},{exp}),
                   (app.current_wid(),'cli-done','dev1:pi:s1','permission','bash','{req_sum}','resolved',{now},{exp});
                 INSERT INTO app.vault_requests(wid,id,kind,requester,cli_request_id,status,created_at,expires_at) VALUES
                   (app.current_wid(),'vr-1','fill','cli:dev1:pi:s1','v-pending','pending',{now},{exp}),
                   (app.current_wid(),'vr-2','fill','cli:dev1:pi:s1','v-done','provided',{now},{exp});"
            ),
        )
        .await;

        let tok = "e1".repeat(32);
        let ver = Uuid::new_v4();
        let reg = Registration::parse(
            &json!({
                "token": tok, "platform": "ios", "environment": "sandbox",
                "bundleId": "example", "cliEnabled": true, "replyMode": "all",
                "features": ["withdraw"]
            }),
            "example",
        )
        .unwrap();
        let mut tx = store.write(&ctx, &fence).await.unwrap();
        tx.register_push("sess-inflight", &client(), &reg, &cipher, ver)
            .await
            .unwrap();

        let make_ref = |ev: &str| PushRef {
            channel: Channel::Apns,
            version: ver,
            digest: hash(&tok),
            event: ev.into(),
            expires_ms: exp,
        };
        for (ev, res) in [
            ("approval:apr-done", ProviderResult::Accepted),
            ("approval:apr-pending", ProviderResult::Accepted),
            ("card:cli-done", ProviderResult::Unknown),
            ("card:cli-pending", ProviderResult::Accepted),
            ("card:v-done", ProviderResult::Accepted),
            ("card:v-pending", ProviderResult::Accepted),
        ] {
            tx.push_result(&make_ref(ev), res).await.unwrap();
        }
        tx.commit().await.unwrap();

        let mut queued: Vec<String> = sqlx::query_scalar(
            "SELECT target_id FROM app.push_withdraw_queue WHERE wid=$1 AND kind='request' ORDER BY target_id",
        )
        .bind(db.wid)
        .fetch_all(&db.admin)
        .await
        .unwrap();
        queued.sort();
        assert_eq!(
            queued,
            vec!["apr-done", "cli-done", "v-done"],
            "cards resolved in flight (approvals/cli_agent_requests/vault_requests) must queue immediate withdraw"
        );
    })
    .await;
}

#[tokio::test]
async fn bot_device_approval_db_lookup_and_subtitle() {
    use core_domain::domains::{sync_push::preview::assess_bot_approval, vault::Masks};

    isolated(|db| async move {
        let store = db.store().await;
        let (ctx, _) = workspace(db.wid, 1);
        let fence = ctx.claim(&store, &call()).await.unwrap();
        let now = now_ms();
        let exp = now + 600_000;
        let h64 = "c".repeat(64);
        db.seed(
            &store,
            &ctx,
            &fence,
            &format!(
                "INSERT INTO app.sync_head(wid) VALUES(app.current_wid());
                 INSERT INTO app.users(wid,id,status) VALUES(app.current_wid(),'local-owner','active');
                 INSERT INTO app.bots(wid,id,workspace_id,owner_user_id,status,name,created_at)
                   VALUES(app.current_wid(),'b1','personal','local-owner','active','运维助手',1);
                 INSERT INTO app.conversations(wid,id,bot_id,owner_user_id,status,title)
                   VALUES(app.current_wid(),'c1','b1','local-owner','open','对话');
                 INSERT INTO app.tasks(wid,id,bot_id,owner_user_id,conversation_id,status,created_at,deadline_at)
                   VALUES(app.current_wid(),'t1','b1','local-owner','c1','running',{now},{exp});
                 INSERT INTO app.runtime_sessions(wid,id,workspace_id,owner_user_id,conversation_id,bot_id,storage_key,sdk_version,format_version,status,created_at)
                   VALUES(app.current_wid(),'rs1','personal','local-owner','c1','b1','k','1','1','active',1);
                 INSERT INTO app.task_runs(wid,id,task_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,run_no,worker_instance_id,model_connection_id,model_connection_version,model_id,status,started_at)
                   VALUES(app.current_wid(),'run1','t1','personal','local-owner','c1','b1','rs1',1,'w','m',1,'m','active',1);
                 INSERT INTO app.devices(wid,id,workspace_id,owner_user_id,name,platform,protocol_version,status,capabilities_json,created_at,revoked_at,version,connection) VALUES
                   (app.current_wid(),'dev-ok','personal','local-owner','开发机.local','macos','1','bound','[]',1,NULL,1,'11111111-1111-1111-1111-111111111111'),
                   (app.current_wid(),'dev-ip','personal','local-owner','10.0.0.5','linux','1','bound','[]',1,NULL,1,'22222222-2222-2222-2222-222222222222'),
                   (app.current_wid(),'dev-rev','personal','local-owner','旧电脑','macos','1','revoked','[]',1,{now},1,NULL);
                 INSERT INTO app.tool_calls(wid,id,task_id,run_id,workspace_id,owner_user_id,conversation_id,bot_id,runtime_session_id,assistant_entry_id,provider_tool_call_id,tool_name,tool_version,target_kind,target_id,arguments_json,canonical_envelope,argument_hash,status,created_at) VALUES
                   (app.current_wid(),'tc-ok','t1','run1','personal','local-owner','c1','b1','rs1','e1','p1','device.exec','1','device','dev-ok','{{\"action\":\"device.exec\",\"deviceId\":\"dev-ok\",\"command\":\"cargo test --lib\"}}','{{}}','{h64}','awaiting_approval',{now}),
                   (app.current_wid(),'tc-ip','t1','run1','personal','local-owner','c1','b1','rs1','e2','p2','device.exec','1','device','dev-ip','{{\"action\":\"device.exec\",\"deviceId\":\"dev-ip\",\"command\":\"cargo test --lib\"}}','{{}}','{h64}','awaiting_approval',{now}),
                   (app.current_wid(),'tc-rev','t1','run1','personal','local-owner','c1','b1','rs1','e3','p3','device.exec','1','device','dev-rev','{{\"action\":\"device.exec\",\"deviceId\":\"dev-rev\",\"command\":\"cargo test --lib\"}}','{{}}','{h64}','awaiting_approval',{now}),
                   (app.current_wid(),'tc-miss','t1','run1','personal','local-owner','c1','b1','rs1','e4','p4','device.exec','1','device','dev-none','{{\"action\":\"device.exec\",\"deviceId\":\"dev-none\",\"command\":\"cargo test --lib\"}}','{{}}','{h64}','awaiting_approval',{now});
                 INSERT INTO app.approvals(wid,id,tool_call_id,workspace_id,owner_user_id,argument_hash,bot_policy_version,status,created_at,expires_at,version) VALUES
                   (app.current_wid(),'apr-ok','tc-ok','personal','local-owner','{h64}',1,'pending',{now},{exp},1),
                   (app.current_wid(),'apr-ip','tc-ip','personal','local-owner','{h64}',1,'pending',{now},{exp},1),
                   (app.current_wid(),'apr-rev','tc-rev','personal','local-owner','{h64}',1,'pending',{now},{exp},1),
                   (app.current_wid(),'apr-miss','tc-miss','personal','local-owner','{h64}',1,'pending',{now},{exp},1);"
            ),
        )
        .await;

        let masks = Masks::default();
        let sounds = apns::Sounds::default();
        let mut read = store.read(&ctx).await.unwrap();

        // 1. Known bound device -> subtitle "等你批准 · 开发机", quick=true, category=nexbot.approval.
        let ok_row = read.push_approval_alert("apr-ok", now).await.unwrap().unwrap();
        let ok_assessed = assess_bot_approval(
            &masks,
            &ok_row.tool_name,
            &ok_row.arguments_json,
            &ok_row.authorization_snapshot_json,
            ok_row.device_name.as_deref(),
        );
        assert!(ok_assessed.quick);
        assert_eq!(ok_assessed.device_subtitle.as_deref(), Some("开发机"));
        let ok_payload = sounds
            .payload(
                apns::Alert {
                    title: &ok_row.bot_name,
                    subtitle: ok_assessed.device_subtitle.as_deref(),
                    body: &ok_assessed.preview,
                    look: None,
                    stage: Some("needs_you"),
                    request: Some(apns::AlertRequest {
                        id: &ok_row.id,
                        kind: ok_assessed.kind,
                        quick: ok_assessed.quick,
                        command: ok_assessed.command,
                        hash: Some(&ok_row.argument_hash),
                    }),
                    quiet: false,
                    target: apns::Target::Bot {
                        id: &ok_row.bot_id,
                        approval: true,
                        urgent: false,
                        reminder: false,
                        report: false,
                    },
                },
                "sess-1",
                "approval:apr-ok",
                now,
            )
            .unwrap();
        let ok_json: Value = serde_json::from_str(&ok_payload.body).unwrap();
        assert_eq!(ok_json["aps"]["alert"]["subtitle"], "等你批准 · 开发机");
        assert_eq!(ok_json["aps"]["category"], "nexbot.approval");
        assert_eq!(ok_json["request"]["quick"], true);

        // 2. IP-only name, revoked device, and unknown deviceId -> subtitle "等你批准", quick=false, category=nexbot.message.
        for apr_id in ["apr-ip", "apr-rev", "apr-miss"] {
            let row = read.push_approval_alert(apr_id, now).await.unwrap().unwrap();
            let assessed = assess_bot_approval(
                &masks,
                &row.tool_name,
                &row.arguments_json,
                &row.authorization_snapshot_json,
                row.device_name.as_deref(),
            );
            assert!(!assessed.quick, "{apr_id} without clean device name must NOT be quick");
            assert_eq!(assessed.device_subtitle, None, "{apr_id}");
            let payload = sounds
                .payload(
                    apns::Alert {
                        title: &row.bot_name,
                        subtitle: assessed.device_subtitle.as_deref(),
                        body: &assessed.preview,
                        look: None,
                        stage: Some("needs_you"),
                        request: Some(apns::AlertRequest {
                            id: &row.id,
                            kind: assessed.kind,
                            quick: assessed.quick,
                            command: assessed.command,
                            hash: Some(&row.argument_hash),
                        }),
                        quiet: false,
                        target: apns::Target::Bot {
                            id: &row.bot_id,
                            approval: true,
                            urgent: false,
                            reminder: false,
                            report: false,
                        },
                    },
                    "sess-1",
                    &format!("approval:{apr_id}"),
                    now,
                )
                .unwrap();
            let body: Value = serde_json::from_str(&payload.body).unwrap();
            assert_eq!(body["aps"]["alert"]["subtitle"], "等你批准", "{apr_id}");
            assert_eq!(body["aps"]["category"], "nexbot.message", "{apr_id}");
            assert_eq!(body["request"]["quick"], false, "{apr_id}");
        }
    })
    .await;
}

#[test]
fn push_v3_tables_are_registered_in_d27_erasure_inventory() {
    use std::collections::BTreeMap;
    let mut registry = BTreeMap::new();
    for line in include_str!("../../../../../fixtures/D27/erasure.tsv")
        .lines()
        .filter(|s| !s.starts_with('#') && !s.trim().is_empty())
    {
        let mut fields = line.split('\t');
        let disposition = fields.next().expect("disposition");
        assert!(matches!(disposition, "清理" | "保留" | "不适用"));
        let why = fields.next().expect("why");
        assert!(!why.is_empty());
        for name in fields.next().expect("tables").split_whitespace() {
            assert!(
                registry.insert(name, (disposition, why)).is_none(),
                "duplicate table in erasure.tsv: {name}"
            );
        }
    }
    let apns_disp = registry.get("apns_devices").expect("apns_devices").0;
    for table in ["push_deliveries", "push_withdraw_queue"] {
        let (disp, why) = registry
            .get(table)
            .unwrap_or_else(|| panic!("{table} must be registered in fixtures/D27/erasure.tsv"));
        assert_eq!(*disp, apns_disp, "{table} should match apns_devices disposition");
        assert!(!why.trim().is_empty(), "{table} must have a clear explanation");
    }
}

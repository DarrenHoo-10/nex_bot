use super::*;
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
            Ok(match section {
                Section::Chat => json!({"memories":[{"title":"fixture","content":"hidden"}]}),
                Section::History => json!({"historySeq":99}),
                Section::Journal => json!({"journal":[1]}),
                Section::Tasks => {
                    json!({"tasks":[{"ended_at":null},{"ended_at":1,"origin":"owner","bot_id":"b"}]})
                }
                Section::Roster => json!({"selected":selection.bot}),
                _ => json!({}),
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
        .with_service(Sync {
            access: fixture.clone(),
            workspace_core_id: "personal".into(),
            streams: Streams::default(),
            projection: fixture,
            push: None,
        });
        let sync = app.service::<Sync>().unwrap();
        let router = http::router(&[ROUTES], app);
        for (view, bot) in [
            ("workspace", "deleted"),
            ("workspace", "b"),
            ("summary", "b"),
            ("other", "b"),
        ] {
            let request = Request::get(format!("/api/state?view={view}&bot={bot}&page=chat"))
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
        db.seed(
            &store,
            &ctx,
            &f,
            "INSERT INTO app.removal VALUES(app.current_wid(),100002,'agent','gone',1);
 UPDATE app.sync_head SET privacy_epoch=1 WHERE wid=app.current_wid()",
        )
        .await;
        let mut tx = store.write(&ctx, &f).await.unwrap();
        tx.prune_sync().await.unwrap();
        tx.commit().await.unwrap();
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
        let cipher = crypto::Cipher::new(&[1; 32]).unwrap();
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
        assert_eq!(*cipher.open(&address.ciphertext).unwrap(), r.token);
        tx.unregister_push("fixture").await.unwrap();
        assert!(tx.push_address(&reference).await.unwrap().is_none());
        tx.commit().await.unwrap();
    }
    isolated(run).await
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
    })
    .await
}

use core_store::{ReadTx, events::EffectState};
use core_wire::domains::sync_push::{Channel, PushRef};
use std::sync::atomic::{AtomicUsize, Ordering};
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
        Box::pin(async move { Ok(b.version != Uuid::nil()) })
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
        let cipher = crypto::Cipher::new(&[1; 32]).unwrap();
        let r=Registration::parse(&json!({"token":"ab".repeat(32),"activityToken":"ac".repeat(32),"platform":"ios","environment":"production","bundleId":"example","cliEnabled":true,"replyBotIds":[]}),"example").unwrap();
        let mut tx = store.write(&ctx, &f).await.unwrap();
        let now = now_ms() - 2000;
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
                digest: crypto::hash("test"),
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
    }
    isolated(run).await
}
